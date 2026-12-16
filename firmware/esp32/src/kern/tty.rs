//! Терминал консоли (`kern/tty.c`): UART0 через мост USB-Serial.
//!
//! Канонический режим (ICANON): строка редактируется до Enter, ECHO, ^H/DEL —
//! стереть символ, ^U — стереть строку, ^C — SIGINT процессу переднего плана,
//! ^D в пустой строке — EOF. Вывод — с ONLCR (\n → \r\n).
//! Приём опрашивается из hardclock каждый тик (FIFO UART — 128 байт, при
//! 115200 бод заполняется за ~11 мс, тик — 5 мс).

use core::cell::RefCell;
use critical_section::Mutex;
use esp_hal::Blocking;
use esp_hal::uart::{UartRx, UartTx};

const LINE_MAX: usize = 256;
const INQ_SIZE: usize = 1024;
pub const EOF_MARK: u8 = 0x04;

pub struct Tty {
    tx: Option<UartTx<'static, Blocking>>,
    rx: Option<UartRx<'static, Blocking>>,
    pub echo: bool,
    /// Неканонический режим (`-icanon -isig -echo`, как `cfmakeraw`): байты
    /// идут программе сразу, ^C не превращается в сигнал. Для vi и паролей.
    pub raw: bool,
    line: [u8; LINE_MAX],
    linelen: usize,
    last_cr: bool,
    /// Готовые строки (с '\n' на конце), кольцо.
    inq: [u8; INQ_SIZE],
    head: usize,
    tail: usize,
    nlines: usize,
    /// PID процесса переднего плана (получает ^C). 0 — нет.
    pub fg_pid: u16,
    pub rx_bytes: u32,
    pub rx_dropped: u32,
}

const EMPTY: Tty = Tty {
    tx: None,
    rx: None,
    echo: true,
    raw: false,
    line: [0; LINE_MAX],
    linelen: 0,
    last_cr: false,
    inq: [0; INQ_SIZE],
    head: 0,
    tail: 0,
    nlines: 0,
    fg_pid: 0,
    rx_bytes: 0,
    rx_dropped: 0,
};

static TTY: Mutex<RefCell<Tty>> = Mutex::new(RefCell::new(EMPTY));
static PTY: Mutex<RefCell<Tty>> = Mutex::new(RefCell::new(EMPTY));
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
static REMOTE: AtomicBool = AtomicBool::new(false);

pub fn select_remote(on: bool) { REMOTE.store(on, Relaxed); }
pub fn remote() -> bool { REMOTE.load(Relaxed) }

pub fn with_device<R>(ssh: bool, f: impl FnOnce(&mut Tty) -> R) -> R {
    let device = if ssh { &PTY } else { &TTY };
    critical_section::with(|cs| f(&mut device.borrow_ref_mut(cs)))
}

pub fn pty_reset(echo: bool) {
    with_device(true, |t| {
        *t = EMPTY;
        t.echo = echo;
    });
}

pub fn pty_input(bytes: &[u8], shell: u16) {
    let mut ev = TtyEvents::default();
    let target = with_device(true, |t| {
        for &b in bytes { t.input(b, &mut ev); }
        if t.fg_pid == 0 { shell } else { t.fg_pid }
    });
    super::with_kernel(|k| {
        if ev.lines { k.wakeup(super::proc::CHAN_TTYIN); }
        if ev.intr {
            if let Some(i) = k.pfind(target) {
                if k.procs[i].remote { k.psignal(i, mdat_abi::sig::SIGINT); }
            }
        }
    });
}

pub fn tty_attach(rx: UartRx<'static, Blocking>, tx: UartTx<'static, Blocking>) {
    critical_section::with(|cs| {
        let mut t = TTY.borrow_ref_mut(cs);
        t.rx = Some(rx);
        t.tx = Some(tx);
    });
}

pub fn with_tty<R>(f: impl FnOnce(&mut Tty) -> R) -> R {
    with_device(remote(), f)
}

fn putc_raw(b: u8) {
    loop {
        let done = critical_section::with(|cs| {
            let mut t = TTY.borrow_ref_mut(cs);
            match t.tx.as_mut() {
                None => true,
                Some(tx) if tx.write_ready() => {
                    let _ = tx.write(&[b]);
                    true
                }
                Some(_) => false,
            }
        });
        if done {
            return;
        }
        // FIFO полон: ждём с разрешёнными прерываниями.
        core::hint::spin_loop();
    }
}

/// Вывод на консоль с ONLCR.
pub fn tty_write(bytes: &[u8]) {
    if remote() {
        return super::sshd::write(bytes);
    }
    uart_write(bytes);
}

pub fn uart_write(bytes: &[u8]) {
    for &b in bytes {
        if b == b'\n' {
            putc_raw(b'\r');
        }
        putc_raw(b);
    }
}

impl Tty {
    fn echo_bytes(&mut self, s: &[u8]) {
        if !self.echo {
            return;
        }
        if self.tx.is_none() {
            super::sshd::echo(s);
        }
        if let Some(tx) = self.tx.as_mut() {
            for &b in s {
                // Эхо из прерывания не ждёт: при полном FIFO символ теряется.
                if tx.write_ready() {
                    let _ = tx.write(&[b]);
                }
            }
        }
    }

    fn inq_free(&self) -> usize {
        INQ_SIZE - (self.tail - self.head)
    }

    fn inq_push(&mut self, b: u8) {
        let i = self.tail % INQ_SIZE;
        self.inq[i] = b;
        self.tail += 1;
    }

    fn input(&mut self, c: u8, ev: &mut TtyEvents) {
        self.rx_bytes = self.rx_bytes.wrapping_add(1);
        if self.raw {
            if self.inq_free() > 0 {
                self.inq_push(c);
                ev.lines = true;
            } else {
                self.rx_dropped += 1;
            }
            return;
        }
        let was_cr = core::mem::replace(&mut self.last_cr, c == b'\r');
        match c {
            0x03 => {
                self.echo_bytes(b"^C\r\n");
                self.linelen = 0;
                ev.intr = true;
            }
            0x15 => {
                for _ in 0..self.linelen {
                    self.echo_bytes(b"\x08 \x08");
                }
                self.linelen = 0;
            }
            0x08 | 0x7f => {
                if self.linelen > 0 {
                    self.linelen -= 1;
                    self.echo_bytes(b"\x08 \x08");
                }
            }
            b'\n' if was_cr => {}
            b'\r' | b'\n' => {
                self.echo_bytes(b"\r\n");
                self.commit_line(false, ev);
            }
            EOF_MARK if self.linelen == 0 => self.commit_line(true, ev),
            _ => {
                if self.linelen < LINE_MAX - 1 {
                    self.line[self.linelen] = c;
                    self.linelen += 1;
                    self.echo_bytes(&[c]);
                } else {
                    self.rx_dropped += 1;
                }
            }
        }
    }

    fn commit_line(&mut self, eof: bool, ev: &mut TtyEvents) {
        let need = if eof { 2 } else { self.linelen + 1 };
        if self.inq_free() < need {
            self.rx_dropped += need as u32;
            self.linelen = 0;
            return;
        }
        if eof {
            self.inq_push(EOF_MARK);
        } else {
            for i in 0..self.linelen {
                let b = self.line[i];
                self.inq_push(b);
            }
        }
        self.inq_push(b'\n');
        self.linelen = 0;
        self.nlines += 1;
        ev.lines = true;
    }

    /// Забирает одну строку (без '\n'). None — строк нет. Some(None) — EOF.
    pub fn take_line(&mut self, out: &mut [u8]) -> Option<Option<usize>> {
        if self.nlines == 0 {
            return None;
        }
        let mut n = 0;
        let mut eof = false;
        let mut first = true;
        while self.head < self.tail {
            let b = self.inq[self.head % INQ_SIZE];
            self.head += 1;
            if b == b'\n' {
                break;
            }
            if first && b == EOF_MARK {
                eof = true;
            }
            first = false;
            if n < out.len() {
                out[n] = b;
                n += 1;
            }
        }
        self.nlines -= 1;
        Some(if eof { None } else { Some(n) })
    }

    pub fn flush_input(&mut self) {
        self.head = self.tail;
        self.nlines = 0;
        self.linelen = 0;
    }
}

#[derive(Default)]
pub struct TtyEvents {
    pub lines: bool,
    pub intr: bool,
    pub fg_pid: u16,
}

/// Опрос приёмника (из hardclock).
pub fn tty_poll() -> TtyEvents {
    let mut ev = TtyEvents::default();
    critical_section::with(|cs| {
        let mut t = TTY.borrow_ref_mut(cs);
        let mut buf = [0u8; 32];
        loop {
            let n = match t.rx.as_mut() {
                Some(rx) => rx.read_buffered(&mut buf).unwrap_or(0),
                None => 0,
            };
            if n == 0 {
                break;
            }
            for &c in &buf[..n] {
                t.input(c, &mut ev);
            }
        }
        ev.fg_pid = t.fg_pid;
    });
    ev
}

impl Tty {
    pub fn has_line(&self) -> bool {
        if self.raw {
            self.head < self.tail
        } else {
            self.nlines > 0
        }
    }

    pub fn take_byte(&mut self) -> Option<u8> {
        if self.head < self.tail {
            let b = self.inq[self.head % INQ_SIZE];
            self.head += 1;
            Some(b)
        } else {
            None
        }
    }

    /// Включить/выключить сырой режим (очередь ввода сбрасывается).
    pub fn set_raw(&mut self, on: bool) {
        self.raw = on;
        self.flush_input();
    }
}

/// Прочитать один байт в сыром режиме. Ok(None) — таймаут (`timo` тиков, 0 — ждать).
pub fn ttgetc(timo: u32) -> Result<Option<u8>, i32> {
    use super::kern_synch::tsleep_unless;
    use super::proc::CHAN_TTYIN;
    loop {
        if remote() && super::sshd::hung_up() { return Ok(None); }
        if let Some(b) = with_tty(|t| t.take_byte()) {
            return Ok(Some(b));
        }
        let e = tsleep_unless(CHAN_TTYIN, "ttyin", true, timo, |_| with_tty(|t| t.has_line()));
        if e == mdat_abi::errno::EWOULDBLOCK {
            return Ok(None);
        }
        if e != 0 {
            return Err(e);
        }
    }
}

/// Чтение строки (`ttread`): спит, пока строки нет. `timo` — таймаут в тиках
/// (0 — без него). Ok(None) — EOF (^D).
pub fn ttread(out: &mut [u8], timo: u32) -> Result<Option<usize>, i32> {
    use super::kern_synch::tsleep_unless;
    use super::proc::CHAN_TTYIN;
    loop {
        if remote() && super::sshd::hung_up() { return Ok(None); }
        if let Some(r) = with_tty(|t| t.take_line(out)) {
            return Ok(r);
        }
        let e = tsleep_unless(CHAN_TTYIN, "ttyin", true, timo, |_| with_tty(|t| t.has_line()));
        if e != 0 {
            return Err(e);
        }
    }
}
