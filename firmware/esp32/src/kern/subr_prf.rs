//! Вывод ядра (`kern/subr_prf.c`): printf в консоль, kprintf с копией в msgbuf
//! (кольцевой журнал ядра, читается `dmesg`), и маленький буфер строк без кучи.

use core::cell::RefCell;
use core::fmt;
use critical_section::Mutex;

/// Консоль: пишет через tty (с преобразованием \n → \r\n).
pub struct Console;

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        super::tty::tty_write(s.as_bytes());
        Ok(())
    }
}

/// `printf` — только в консоль.
#[macro_export]
macro_rules! printf {
    ($($a:tt)*) => {{
        let _ = core::fmt::Write::write_fmt(&mut $crate::kern::subr_prf::Console, format_args!($($a)*));
    }};
}

/// Сообщения ядра всегда идут на UART, в том числе из прерываний.
pub struct Uart;
impl fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        super::tty::uart_write(s.as_bytes());
        Ok(())
    }
}

/// `kprintf`/`log(9)` — в консоль и в msgbuf.
#[macro_export]
macro_rules! kprintf {
    ($($a:tt)*) => {{
        let _ = core::fmt::Write::write_fmt(&mut $crate::kern::subr_prf::MsgBufWriter, format_args!($($a)*));
        let _ = core::fmt::Write::write_fmt(&mut $crate::kern::subr_prf::Uart, format_args!($($a)*));
    }};
}

pub const MSGBUF_SIZE: usize = 2048;

pub struct MsgBuf {
    buf: [u8; MSGBUF_SIZE],
    /// Общее число записанных байт (позиция записи = wptr % SIZE).
    wptr: usize,
}

static MSGBUF: Mutex<RefCell<MsgBuf>> = Mutex::new(RefCell::new(MsgBuf { buf: [0; MSGBUF_SIZE], wptr: 0 }));

pub struct MsgBufWriter;

impl fmt::Write for MsgBufWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        critical_section::with(|cs| {
            let mut m = MSGBUF.borrow_ref_mut(cs);
            for &b in s.as_bytes() {
                let i = m.wptr % MSGBUF_SIZE;
                m.buf[i] = b;
                m.wptr += 1;
            }
        });
        Ok(())
    }
}

/// Отдаёт содержимое msgbuf кусками (в хронологическом порядке).
pub fn msgbuf_read(mut f: impl FnMut(&[u8])) {
    let mut chunk = [0u8; 64];
    let total = critical_section::with(|cs| MSGBUF.borrow_ref(cs).wptr);
    let start = total.saturating_sub(MSGBUF_SIZE);
    let mut pos = start;
    while pos < total {
        let n = critical_section::with(|cs| {
            let m = MSGBUF.borrow_ref(cs);
            // Если за время чтения журнал провернулся — пропускаем перезаписанное.
            let mut n = 0;
            while n < chunk.len() && pos + n < total {
                chunk[n] = m.buf[(pos + n) % MSGBUF_SIZE];
                n += 1;
            }
            n
        });
        f(&chunk[..n]);
        pos += n;
    }
}

/// Строка фиксированной ёмкости (усечение при переполнении).
pub struct StrBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StrBuf<N> {
    pub const fn new() -> Self {
        Self { buf: [0; N], len: 0 }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> fmt::Write for StrBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len == N {
                break;
            }
            self.buf[self.len] = b;
            self.len += 1;
        }
        Ok(())
    }
}

impl<const N: usize> Default for StrBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}
