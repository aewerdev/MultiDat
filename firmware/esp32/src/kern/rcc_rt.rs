//! Среда выполнения программ RCC в ядре: связка `rcc::rt` с процессами,
//! кучей (`subr_heap`) и терминалом.
//!
//! Код, порождённый RCC, вызывает функции среды через `callx8` по адресам из
//! таблицы [`rt_table`]. Все они — экземпляры одной обобщённой прослойки
//! `shim::<N>`, которая передаёт слова-аргументы в `rcc::rt::call`.

use mdat_lang::tr;
use super::param::*;
use super::{kern_exit, kern_synch, subr_heap, tty, with_kernel};
use rcc::abi::RT_COUNT;
use rcc::rt::{self, Env};

/// Построчный буфер ввода (`stdin` в libc) и состояние rand() — на процесс.
struct Io {
    buf: [u8; 160],
    len: u16,
    pos: u16,
    unget: i16,
    eof: bool,
    rng: u32,
}

const IO0: Io = Io { buf: [0; 160], len: 0, pos: 0, unget: -1, eof: false, rng: 0 };
static mut IO: [Io; MAXPROC] = [IO0; MAXPROC];

fn io_cur() -> &'static mut Io {
    let i = with_kernel(|k| k.curproc);
    // SAFETY: запись i принадлежит текущему процессу; другие процессы её не трогают.
    unsafe { &mut (*(&raw mut IO))[i] }
}

/// Сброс состояния при запуске программы в процессе `idx`.
pub fn io_reset(idx: usize) {
    // SAFETY: процесс ещё не запущен.
    unsafe { (*(&raw mut IO))[idx] = IO0 };
}

pub struct FwEnv;

impl Env for FwEnv {
    #[inline]
    fn r32(&mut self, a: u32) -> u32 {
        // SAFETY: адреса порождает компилятор RCC (проверенные индексы, свои объекты).
        unsafe { (a as *const u32).read_volatile() }
    }
    #[inline]
    fn w32(&mut self, a: u32, v: u32) {
        unsafe { (a as *mut u32).write_volatile(v) }
    }
    #[inline]
    fn r8(&mut self, a: u32) -> u8 {
        unsafe { (a as *const u8).read_volatile() }
    }
    #[inline]
    fn w8(&mut self, a: u32, v: u8) {
        unsafe { (a as *mut u8).write_volatile(v) }
    }
    fn copy(&mut self, dst: u32, src: u32, n: u32) {
        // SAFETY: см. r32; области могут перекрываться.
        unsafe { core::ptr::copy(src as *const u8, dst as *mut u8, n as usize) }
    }
    fn out_mem(&mut self, a: u32, n: u32) {
        // SAFETY: строка программы в DRAM.
        tty::tty_write(unsafe { core::slice::from_raw_parts(a as *const u8, n as usize) })
    }
    fn alloc(&mut self, n: u32) -> u32 {
        let (pid, lim) = with_kernel(|k| (k.cur().pid, k.rctl.memoryuse));
        subr_heap::alloc(n, pid, lim).unwrap_or(0)
    }
    fn free(&mut self, a: u32) {
        let pid = with_kernel(|k| k.cur().pid);
        subr_heap::free(a, pid);
    }
    fn out(&mut self, b: &[u8]) {
        tty::tty_write(b)
    }
    fn getc(&mut self) -> Option<u8> {
        let io = io_cur();
        if io.unget >= 0 {
            let c = io.unget as u8;
            io.unget = -1;
            return Some(c);
        }
        loop {
            if io.pos < io.len {
                let c = io.buf[io.pos as usize];
                io.pos += 1;
                return Some(c);
            }
            if io.eof {
                return None;
            }
            let cap = io.buf.len() - 1;
            match tty::ttread(&mut io.buf[..cap], 0) {
                Ok(Some(n)) => {
                    io.buf[n] = b'\n';
                    io.len = n as u16 + 1;
                    io.pos = 0;
                }
                Ok(None) => io.eof = true,
                // Сигнал: процесс будет снят при ближайшем переключении.
                Err(_) => return None,
            }
        }
    }
    fn ungetc(&mut self, c: u8) {
        io_cur().unget = c as i16;
    }
    fn fail(&mut self, code: i32, line: i32, a: i32, b: i32) -> ! {
        let mut comm = [0u8; MAXCOMLEN + 1];
        let n = with_kernel(|k| {
            let c = k.cur().comm.as_bytes();
            comm[..c.len()].copy_from_slice(c);
            c.len()
        });
        let name = core::str::from_utf8(&comm[..n]).unwrap_or("?");
        if code == rcc::abi::err::INDEX {
            tr!(crate::printf, "\n{}: line {}: {} (index {}, size {})\n", "\n{}: строка {}: {} (индекс {}, размер {})\n", name, line, rt::err_text(code), a, b);
        } else if line > 0 {
            tr!(crate::printf, "\n{}: line {}: {}\n", "\n{}: строка {}: {}\n", name, line, rt::err_text(code));
        } else {
            crate::printf!("\n{}: {}\n", name, rt::err_text(code));
        }
        kern_exit::exit(134)
    }
    fn exit(&mut self, code: i32) -> ! {
        kern_exit::exit(code)
    }
    fn millis(&mut self) -> u32 {
        with_kernel(|k| k.uptime_ms()) as u32
    }
    fn delay(&mut self, ms: u32) {
        kern_synch::pause_ms(ms, true);
    }
    fn getpid(&mut self) -> u32 {
        with_kernel(|k| k.cur().pid as u32)
    }
    fn rng(&mut self) -> &mut u32 {
        &mut io_cur().rng
    }
    fn args(&mut self, buf: &mut [u8]) -> usize {
        with_kernel(|k| {
            let p = k.cur();
            let n = p.args_len.min(buf.len());
            buf[..n].copy_from_slice(&p.args[..n]);
            n
        })
    }
    fn hw(&mut self, op: i32, a: i32, b: i32, s: &[u8], out: &mut [u8]) -> i32 {
        hw_dispatch(op, a, b, s, out)
    }
}

/// Строку — в буфер результата; результат — её длина.
fn put(out: &mut [u8], s: &[u8]) -> i32 {
    let n = s.len().min(out.len());
    out[..n].copy_from_slice(&s[..n]);
    n as i32
}

/// Форматированную строку — в буфер результата.
fn putf(out: &mut [u8], args: core::fmt::Arguments) -> i32 {
    let mut b = super::subr_prf::StrBuf::<64>::new();
    let _ = core::fmt::Write::write_fmt(&mut b, args);
    put(out, b.as_str().as_bytes())
}

/// Сколько ждать данных от собеседника, прежде чем считать соединение мёртвым.
const RECV_TIMEOUT_MS: u32 = 20_000;
const SEND_TIMEOUT_MS: u32 = 20_000;
const CONNECT_TIMEOUT_MS: u32 = 10_000;

/// Функции `<mtools.h>` (см. `rcc::abi::hw`). Ошибки — `-errno`.
fn hw_dispatch(op: i32, a: i32, b: i32, s: &[u8], out: &mut [u8]) -> i32 {
    use super::{gpio, net};
    use rcc::abi::hw::*;
    let neg = |e: i32| -e;
    match op {
        PIN_MODE => gpio::pin_mode(a, b),
        DWRITE => gpio::digital_write(a, b),
        DREAD => gpio::digital_read(a),
        WIFI_CONNECTED => {
            let st = net::status();
            (st.connected && st.ip.is_some()) as i32
        }
        WIFI_SSID => put(out, net::status().ssid.as_bytes()),
        WIFI_IP => match net::status().ip {
            Some((ip, _)) => putf(out, format_args!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])),
            None => 0,
        },
        WIFI_RSSI => net::status().rssi,
        WIFI_MAC => {
            let m = net::status().mac;
            putf(out, format_args!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5]))
        }
        TCP_LISTEN => {
            if !(1..=65535).contains(&a) {
                return -mdat_abi::errno::EINVAL;
            }
            net::so_listen(a as u16).unwrap_or_else(neg)
        }
        TCP_ACCEPT => net::so_accept(a, 0).unwrap_or_else(neg),
        TCP_CONNECT => {
            let Ok(host) = core::str::from_utf8(s) else { return -mdat_abi::errno::EINVAL };
            if !(1..=65535).contains(&b) {
                return -mdat_abi::errno::EINVAL;
            }
            match net::resolve(host) {
                Ok(ip) => net::so_connect(ip, b as u16, CONNECT_TIMEOUT_MS).unwrap_or_else(neg),
                Err(e) => -e,
            }
        }
        TCP_SEND => net::so_send(a, s, SEND_TIMEOUT_MS).map(|n| n as i32).unwrap_or_else(neg),
        TCP_RECV => net::so_recv(a, out, RECV_TIMEOUT_MS).map(|n| n as i32).unwrap_or(0),
        TCP_PEER => match net::so_peer(a) {
            Some((ip, port)) => putf(out, format_args!("{}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port)),
            None => 0,
        },
        TCP_CLOSE => {
            net::so_close(a);
            0
        }
        HOSTNAME => with_kernel(|k| put(out, k.hostname.as_str().as_bytes())),
        UPTIME => with_kernel(|k| (k.uptime_ms() / 1000) as i32),
        _ => -mdat_abi::errno::EINVAL,
    }
}

/// Точка входа функции среды номер N (аргументы — a10..a15 вызывающего).
extern "C" fn shim<const N: u8>(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) -> u32 {
    rt::call(&mut FwEnv, N, [a, b, c, d, e, f])
}

/// Адреса функций среды для `rcc::Target`.
pub fn rt_table() -> [u32; RT_COUNT] {
    [
        shim::<0> as usize as u32,
        shim::<1> as usize as u32,
        shim::<2> as usize as u32,
        shim::<3> as usize as u32,
        shim::<4> as usize as u32,
        shim::<5> as usize as u32,
        shim::<6> as usize as u32,
        shim::<7> as usize as u32,
        shim::<8> as usize as u32,
        shim::<9> as usize as u32,
        shim::<10> as usize as u32,
        shim::<11> as usize as u32,
        shim::<12> as usize as u32,
        shim::<13> as usize as u32,
        shim::<14> as usize as u32,
        shim::<15> as usize as u32,
        shim::<16> as usize as u32,
        shim::<17> as usize as u32,
        shim::<18> as usize as u32,
        shim::<19> as usize as u32,
        shim::<20> as usize as u32,
        shim::<21> as usize as u32,
        shim::<22> as usize as u32,
        shim::<23> as usize as u32,
        shim::<24> as usize as u32,
        shim::<25> as usize as u32,
        shim::<26> as usize as u32,
        shim::<27> as usize as u32,
        shim::<28> as usize as u32,
        shim::<29> as usize as u32,
        shim::<30> as usize as u32,
        shim::<31> as usize as u32,
        shim::<32> as usize as u32,
        shim::<33> as usize as u32,
        shim::<34> as usize as u32,
        shim::<35> as usize as u32,
        shim::<36> as usize as u32,
        shim::<37> as usize as u32,
        shim::<38> as usize as u32,
        shim::<39> as usize as u32,
        shim::<40> as usize as u32,
        shim::<41> as usize as u32,
        shim::<42> as usize as u32,
        shim::<43> as usize as u32,
        shim::<44> as usize as u32,
        shim::<45> as usize as u32,
        shim::<46> as usize as u32,
        shim::<47> as usize as u32,
        shim::<48> as usize as u32,
        shim::<49> as usize as u32,
        shim::<50> as usize as u32,
        shim::<51> as usize as u32,
        shim::<52> as usize as u32,
        shim::<53> as usize as u32,
        shim::<54> as usize as u32,
        shim::<55> as usize as u32,
        shim::<56> as usize as u32,
    ]
}
