//! Эмулятор Xtensa для программ RCC (только с `std`).
//!
//! Понимает ровно то подмножество Xtensa LX6, которое порождает RCC, и
//! вызывает ту же среду выполнения [`crate::rt`], что и ядро. Память и
//! лимиты — как на плате: стек 6 КБ, куча до 24 КБ на процесс. Ловит
//! утечки и двойное освобождение.

extern crate std;

use mdat_lang::tr;
use crate::abi::{RT_COUNT, STACK_MARGIN};
use crate::rt::{self, Env};
use crate::{compile, CodeSink, CompileError, Output, Target, Workspace};
use std::boxed::Box;
use std::collections::BTreeMap;
use std::format;
use std::panic::{self, AssertUnwindSafe};
use std::string::String;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::vec;
use std::vec::Vec;

/// Адреса — как у слота 0 платы (для дизассемблера и сообщений).
pub const TEXT: u32 = 0x4009_0000;
const TEXT_CAP: usize = 16 * 1024;
const DATA: u32 = 0x3ffb_0000;
const DATA_CAP: usize = 8 * 1024;
const HEAP: u32 = 0x3fc0_0000;
const HEAP_CAP: usize = 1 << 20;
const STACK: u32 = 0x3ffe_0000;
/// Как USTACK_SIZE в ядре.
const STACK_CAP: usize = 6 * 1024;
/// Как HEAP_PER_PROC в ядре.
const HEAP_LIMIT: u32 = 24 * 1024;
const RT_BASE: u32 = 0x5000_0000;

struct Sink<'a>(&'a mut [u8]);
impl CodeSink for Sink<'_> {
    fn put(&mut self, off: usize, b: u8) {
        if off < self.0.len() {
            self.0[off] = b;
        }
    }
}

#[derive(Debug)]
enum Stop {
    Exit(i32),
    Fail(String),
}

struct Mem {
    text: Vec<u8>,
    data: Vec<u8>,
    heap: Vec<u8>,
    stack: Vec<u8>,
    brk: u32,
    live: BTreeMap<u32, u32>,
    /// Свободные блоки ниже `brk` (адрес → размер), соседние слиты.
    holes: BTreeMap<u32, u32>,
    peak: u32,
    input: Box<dyn FnMut() -> Option<u8> + Send>,
    unget: Option<u8>,
    output: Box<dyn FnMut(&[u8]) + Send>,
    args: Vec<u8>,
    rng: u32,
    steps: u64,
    /// Сокеты `<mtools.h>`: в эмуляторе — настоящие сокеты хоста.
    socks: Vec<Option<HwSock>>,
    pins: [i8; 40],
}

enum HwSock {
    Listen(std::net::TcpListener),
    Stream(std::net::TcpStream),
}

impl Mem {
    fn sock_add(&mut self, s: HwSock) -> i32 {
        match self.socks.iter().position(|x| x.is_none()) {
            Some(i) => {
                self.socks[i] = Some(s);
                i as i32
            }
            None => {
                self.socks.push(Some(s));
                self.socks.len() as i32 - 1
            }
        }
    }

    fn put_str(out: &mut [u8], s: &str) -> i32 {
        let n = s.len().min(out.len());
        out[..n].copy_from_slice(&s.as_bytes()[..n]);
        n as i32
    }
}

impl Mem {
    fn slot(&mut self, a: u32) -> &mut u8 {
        let (v, base) = if (TEXT..TEXT + TEXT_CAP as u32).contains(&a) {
            (&mut self.text, TEXT)
        } else if (DATA..DATA + DATA_CAP as u32).contains(&a) {
            (&mut self.data, DATA)
        } else if (HEAP..HEAP + HEAP_CAP as u32).contains(&a) {
            (&mut self.heap, HEAP)
        } else if (STACK..STACK + STACK_CAP as u32).contains(&a) {
            (&mut self.stack, STACK)
        } else {
            panic::panic_any(Stop::Fail(tr!(format, "memory access outside mapped regions at {a:#010x}", "обращение к памяти вне областей: {a:#010x}")));
        };
        &mut v[(a - base) as usize]
    }
}

impl Env for Mem {
    fn r32(&mut self, a: u32) -> u32 {
        if a % 4 != 0 {
            panic::panic_any(Stop::Fail(tr!(format, "unaligned 32-bit read at {a:#x}", "невыровненное 32-битное чтение {a:#x}")));
        }
        u32::from_le_bytes([*self.slot(a), *self.slot(a + 1), *self.slot(a + 2), *self.slot(a + 3)])
    }
    fn w32(&mut self, a: u32, v: u32) {
        if a % 4 != 0 {
            panic::panic_any(Stop::Fail(tr!(format, "unaligned 32-bit write at {a:#x}", "невыровненная 32-битная запись {a:#x}")));
        }
        for (k, b) in v.to_le_bytes().into_iter().enumerate() {
            *self.slot(a + k as u32) = b;
        }
    }
    fn r8(&mut self, a: u32) -> u8 {
        *self.slot(a)
    }
    fn w8(&mut self, a: u32, v: u8) {
        *self.slot(a) = v;
    }
    fn alloc(&mut self, n: u32) -> u32 {
        // Как в ядре: блок кратен 8 + заголовок 8 байт, лимит на процесс.
        let n = n.next_multiple_of(8) + 8;
        let mine: u32 = self.live.values().sum();
        if mine + n > HEAP_LIMIT || (self.brk - HEAP) as usize + n as usize > HEAP_CAP {
            return 0;
        }
        // Первый подходящий свободный блок (first-fit, как subr_heap в ядре),
        // иначе — с вершины.
        let hole = self.holes.iter().find(|&(_, &sz)| sz >= n).map(|(&a, &sz)| (a, sz));
        let p = match hole {
            Some((a, sz)) => {
                self.holes.remove(&a);
                if sz > n {
                    self.holes.insert(a + n, sz - n);
                }
                a
            }
            None => {
                let p = self.brk;
                self.brk += n;
                p
            }
        };
        // Мусор в новой памяти — чтобы ловить чтение неинициализированного.
        for k in 0..n {
            self.heap[(p - HEAP + k) as usize] = 0xa5;
        }
        self.live.insert(p, n);
        self.peak = self.peak.max(self.live.values().sum());
        p
    }
    fn free(&mut self, a: u32) {
        let Some(mut n) = self.live.remove(&a) else {
            panic::panic_any(Stop::Fail(tr!(format,
                "free of unknown block {a:#x} (double free?)",
                "free неизвестного блока {a:#x} (двойное освобождение?)")));
        };
        // Слить с соседями; блок у вершины возвращается в `brk`.
        let mut a = a;
        if let Some((&pa, &pn)) = self.holes.range(..a).next_back() {
            if pa + pn == a {
                self.holes.remove(&pa);
                a = pa;
                n += pn;
            }
        }
        if let Some(&nn) = self.holes.get(&(a + n)) {
            self.holes.remove(&(a + n));
            n += nn;
        }
        if a + n == self.brk {
            self.brk = a;
        } else {
            self.holes.insert(a, n);
        }
    }
    fn out(&mut self, b: &[u8]) {
        (self.output)(b);
    }
    fn getc(&mut self) -> Option<u8> {
        if let Some(c) = self.unget.take() {
            return Some(c);
        }
        (self.input)()
    }
    fn ungetc(&mut self, c: u8) {
        self.unget = Some(c);
    }
    fn fail(&mut self, code: i32, line: i32, a: i32, b: i32) -> ! {
        let mut m = tr!(format, "line {line}: {}", "строка {line}: {}", rt::err_text(code));
        if code == crate::abi::err::INDEX {
            m += &tr!(format, " ({a} with size {b})", " ({a} при размере {b})");
        }
        panic::panic_any(Stop::Fail(m))
    }
    fn exit(&mut self, code: i32) -> ! {
        panic::panic_any(Stop::Exit(code))
    }
    fn millis(&mut self) -> u32 {
        (self.steps / 240_000) as u32
    }
    fn delay(&mut self, ms: u32) {
        self.steps += ms as u64 * 240_000;
    }
    fn getpid(&mut self) -> u32 {
        42
    }
    fn rng(&mut self) -> &mut u32 {
        &mut self.rng
    }
    fn args(&mut self, buf: &mut [u8]) -> usize {
        let n = self.args.len().min(buf.len());
        buf[..n].copy_from_slice(&self.args[..n]);
        n
    }
    fn hw(&mut self, op: i32, a: i32, b: i32, s: &[u8], out: &mut [u8]) -> i32 {
        use crate::abi::hw::*;
        use std::io::{Read, Write};
        const EBADF: i32 = 9;
        const EINVAL: i32 = 22;
        const EPERM: i32 = 1;
        let pin_ok = |p: i32| (0..40).contains(&p) && !matches!(p, 1 | 3 | 6..=11 | 20 | 24 | 28..=31);
        match op {
            PIN_MODE | DWRITE | DREAD if !pin_ok(a) => -EPERM,
            PIN_MODE => {
                tr!(std::eprintln, "[emulator] GPIO{a}: mode {b}", "[эмулятор] GPIO{a}: режим {b}");
                0
            }
            DWRITE => {
                let v = (b != 0) as i8;
                if self.pins[a as usize] != v {
                    tr!(std::eprintln, "[emulator] GPIO{a} = {}", "[эмулятор] GPIO{a} = {}", if v != 0 { "HIGH" } else { "LOW" });
                }
                self.pins[a as usize] = v;
                0
            }
            DREAD => self.pins[a as usize].max(0) as i32,
            WIFI_CONNECTED => 1,
            WIFI_SSID => Self::put_str(out, tr!("emulator", "эмулятор")),
            WIFI_IP => Self::put_str(out, "127.0.0.1"),
            WIFI_RSSI => -50,
            WIFI_MAC => Self::put_str(out, "02:00:00:00:00:01"),
            HOSTNAME => Self::put_str(out, "emulator"),
            UPTIME => (self.steps / 240_000_000) as i32,
            TCP_LISTEN => match std::net::TcpListener::bind(("0.0.0.0", a as u16)) {
                Ok(l) => {
                    tr!(std::eprintln, "[emulator] tcpListen: opened port {a} on host", "[эмулятор] tcpListen: порт {a} открыт на хосте");
                    self.sock_add(HwSock::Listen(l))
                }
                Err(_) => -48,
            },
            TCP_ACCEPT => match self.socks.get(a as usize) {
                Some(Some(HwSock::Listen(l))) => match l.accept() {
                    Ok((st, _)) => self.sock_add(HwSock::Stream(st)),
                    Err(_) => -5,
                },
                _ => -EBADF,
            },
            TCP_CONNECT => {
                let host = String::from_utf8_lossy(s).into_owned();
                match std::net::TcpStream::connect((host.as_str(), b as u16)) {
                    Ok(st) => self.sock_add(HwSock::Stream(st)),
                    Err(_) => -61,
                }
            }
            TCP_SEND => match self.socks.get_mut(a as usize) {
                Some(Some(HwSock::Stream(st))) => match st.write_all(s) {
                    Ok(()) => s.len() as i32,
                    Err(_) => -32,
                },
                _ => -EBADF,
            },
            TCP_RECV => match self.socks.get_mut(a as usize) {
                Some(Some(HwSock::Stream(st))) => st.read(out).map(|n| n as i32).unwrap_or(0),
                _ => -EBADF,
            },
            TCP_PEER => match self.socks.get(a as usize) {
                Some(Some(HwSock::Stream(st))) => match st.peer_addr() {
                    Ok(p) => Self::put_str(out, &p.to_string()),
                    Err(_) => 0,
                },
                _ => 0,
            },
            TCP_CLOSE => {
                if let Some(x) = self.socks.get_mut(a as usize) {
                    *x = None;
                }
                0
            }
            _ => -EINVAL,
        }
    }
}

struct Cpu {
    m: Mem,
    phys: Vec<u32>,
    wb: usize,
    pc: u32,
    max_depth: usize,
    sar: u32,
    stop: Arc<AtomicBool>,
    max_steps: u64,
}

impl Cpu {
    fn a(&self, r: u32) -> u32 {
        self.phys[self.wb + r as usize]
    }
    fn set(&mut self, r: u32, v: u32) {
        let i = self.wb + r as usize;
        self.phys[i] = v;
    }
    fn fetch(&mut self) -> u32 {
        let pc = self.pc;
        u32::from_le_bytes([self.m.r8(pc), self.m.r8(pc + 1), self.m.r8(pc + 2), 0])
    }

    fn run(&mut self, entry: u32) -> u32 {
        const RET_MAGIC: u32 = 0x0bad_0000;
        self.pc = entry;
        // Вызывающий «ядро»: callx8 → a8 = адрес возврата, стек в a9 → callee a1.
        self.set(1, STACK + STACK_CAP as u32);
        self.set(8, RET_MAGIC);
        let base = 8;
        loop {
            self.m.steps += 1;
            if self.m.steps & 0xffff == 0 {
                if self.stop.load(Ordering::Relaxed) {
                    panic::panic_any(Stop::Fail(tr!("stopped", "остановлено").into()));
                }
                if self.m.steps > self.max_steps {
                    panic::panic_any(Stop::Fail(tr!("step limit exceeded (infinite loop?)", "слишком долго (бесконечный цикл?)").into()));
                }
            }
            let w = self.fetch();
            let op0 = w & 0xf;
            let t = (w >> 4) & 0xf;
            let s = (w >> 8) & 0xf;
            let r = (w >> 12) & 0xf;
            let op1 = (w >> 16) & 0xf;
            let op2 = (w >> 20) & 0xf;
            let imm8 = (w >> 16) & 0xff;
            let mut next = self.pc + 3;
            match op0 {
                0 => match (op1, op2) {
                    (0, 0) => {
                        if r == 0 && s == 0 && t == 9 {
                            // retw
                            let ra = self.a(0);
                            self.wb -= 8;
                            if ra == RET_MAGIC {
                                return self.a(10);
                            }
                            next = ra;
                        } else if r == 0 && t == 0xe {
                            // callx8
                            let tgt = self.a(s);
                            if (RT_BASE..RT_BASE + 4 * RT_COUNT as u32).contains(&tgt) {
                                let f = ((tgt - RT_BASE) / 4) as u8;
                                let mut a = [0u32; 6];
                                for (k, x) in a.iter_mut().enumerate() {
                                    *x = self.a(10 + k as u32);
                                }
                                let res = rt::call(&mut self.m, f, a);
                                self.set(10, res);
                            } else {
                                self.set(8, next);
                                next = tgt;
                            }
                        } else {
                            self.bad(w);
                        }
                    }
                    (0, 8) => self.set(r, self.a(s).wrapping_add(self.a(t))),
                    (0, 0xc) => self.set(r, self.a(s).wrapping_sub(self.a(t))),
                    (0, 1) => self.set(r, self.a(s) & self.a(t)),
                    (0, 2) => self.set(r, self.a(s) | self.a(t)),
                    (0, 3) => self.set(r, self.a(s) ^ self.a(t)),
                    (0, 0xa) => self.set(r, (self.a(s) << 2).wrapping_add(self.a(t))),
                    (0, 6) if s == 0 => self.set(r, (self.a(t) as i32).wrapping_neg() as u32),
                    (0, 6) if s == 1 => self.set(r, (self.a(t) as i32).wrapping_abs() as u32),
                    (0, 4) if r == 1 => self.sar = 32 - (self.a(s) & 31),
                    (0, 4) if r == 0 => self.sar = self.a(s) & 31,
                    (1, 0xa) => {
                        // sll: a[r] = a[s] << (32 - sar)
                        let sh = 32 - self.sar;
                        self.set(r, if sh >= 32 { 0 } else { self.a(s) << sh });
                    }
                    (1, 0xb) => {
                        let sh = self.sar.min(31);
                        self.set(r, ((self.a(t) as i32) >> sh) as u32);
                    }
                    (2, 8) => self.set(r, self.a(s).wrapping_mul(self.a(t))),
                    (2, 0xd) | (2, 0xf) => {
                        let (x, y) = (self.a(s) as i32, self.a(t) as i32);
                        if y == 0 {
                            panic::panic_any(Stop::Fail(tr!("IntegerDivideByZero exception", "исключение IntegerDivideByZero").into()));
                        }
                        self.set(r, if op2 == 0xd { x.wrapping_div(y) } else { x.wrapping_rem(y) } as u32);
                    }
                    _ => self.bad(w),
                },
                1 => {
                    let imm16 = (w >> 8) & 0xffff;
                    let addr = ((self.pc + 3) & !3).wrapping_add((imm16 | 0xffff_0000) << 2);
                    let v = self.m.r32(addr);
                    self.set(t, v);
                }
                2 => match r {
                    0 => {
                        let v = self.m.r8(self.a(s).wrapping_add(imm8));
                        self.set(t, v as u32);
                    }
                    2 => {
                        let v = self.m.r32(self.a(s).wrapping_add(imm8 << 2));
                        self.set(t, v);
                    }
                    4 => {
                        let a = self.a(s).wrapping_add(imm8);
                        let v = self.a(t) as u8;
                        if (TEXT..TEXT + TEXT_CAP as u32).contains(&a) {
                            panic::panic_any(Stop::Fail(tr!(format, "s8i in IRAM at {a:#x}", "s8i в IRAM {a:#x}")));
                        }
                        self.m.w8(a, v);
                    }
                    6 => {
                        let a = self.a(s).wrapping_add(imm8 << 2);
                        let v = self.a(t);
                        self.m.w32(a, v);
                    }
                    0xc => self.set(t, self.a(s).wrapping_add(imm8 as u8 as i8 as i32 as u32)),
                    0xa => {
                        let i = (imm8 | (s << 8)) as i32;
                        let i = (i << 20) >> 20;
                        self.set(t, i as u32);
                    }
                    _ => self.bad(w),
                },
                5 => {
                    if (w >> 4) & 3 != 2 {
                        self.bad(w);
                    }
                    let off = ((w >> 6) as i32) << 14 >> 14;
                    self.set(8, next);
                    next = ((self.pc & !3) as i32 + (off << 2) + 4) as u32;
                }
                6 => {
                    let n = (w >> 4) & 3;
                    let m = (w >> 6) & 3;
                    match n {
                        0 => {
                            let off = ((w >> 6) as i32) << 14 >> 14;
                            next = (self.pc as i32 + 4 + off) as u32;
                        }
                        1 => {
                            let off = ((w >> 12) as i32) << 20 >> 20;
                            let v = self.a(s);
                            let take = if m == 0 { v == 0 } else if m == 1 { v != 0 } else { self.bad(w) };
                            if take {
                                next = (self.pc as i32 + 4 + off) as u32;
                            }
                        }
                        3 if m == 0 => {
                            let frame = ((w >> 12) & 0xfff) << 3;
                            if s != 1 {
                                self.bad(w);
                            }
                            // entry: окно сдвигается на 8, новый sp = старый sp - frame.
                            let old_sp = self.a(1);
                            let _ = old_sp;
                            let caller_sp = self.phys[self.wb + 1];
                            self.wb += 8;
                            if self.wb + 16 > self.phys.len() {
                                self.phys.resize(self.wb + 64, 0);
                            }
                            self.max_depth = self.max_depth.max((self.wb - base) / 8);
                            let sp = caller_sp - frame;
                            if sp < STACK {
                                panic::panic_any(Stop::Fail(tr!("emulator stack exhausted", "стек эмулятора исчерпан").into()));
                            }
                            self.set(1, sp);
                        }
                        _ => self.bad(w),
                    }
                }
                7 => {
                    let (x, y) = (self.a(s), self.a(t));
                    let take = match r {
                        1 => x == y,
                        9 => x != y,
                        2 => (x as i32) < (y as i32),
                        0xa => (x as i32) >= (y as i32),
                        3 => x < y,
                        0xb => x >= y,
                        _ => self.bad(w),
                    };
                    if take {
                        next = (self.pc as i32 + 4 + (imm8 as u8 as i8 as i32)) as u32;
                    }
                }
                _ => self.bad(w),
            }
            self.pc = next;
        }
    }

    fn bad(&self, w: u32) -> ! {
        panic::panic_any(Stop::Fail(tr!(format, "unknown instruction {w:06x} at {:#x}", "неизвестная инструкция {w:06x} по адресу {:#x}", self.pc)))
    }
}

/// Скомпилированная программа для эмулятора.
pub struct Program {
    pub text: Vec<u8>,
    pub data: Vec<u8>,
    pub out: Output,
}

/// Компиляция под адреса эмулятора (как под слот платы).
pub fn build(src: &[u8]) -> Result<Program, CompileError> {
    let tg = Target { text_base: TEXT, text_cap: TEXT_CAP, data_base: DATA, rt: &RT_TABLE };
    let mut ws = Box::new(Workspace::new());
    let mut text = vec![0u8; TEXT_CAP];
    let mut data = vec![0u8; DATA_CAP];
    let out = compile(src, &tg, &mut ws, &mut Sink(&mut text), &mut data)?;
    text.truncate(out.text_len);
    data.truncate(out.data_len);
    Ok(Program { text, data, out })
}

/// Текст ошибки в стиле компилятора: `строка:столбец: ошибка: … [лексема]`.
pub fn format_error(e: &CompileError) -> String {
    let d = e.detail();
    if d.is_empty() {
        tr!(format, "{}:{}: error: {}", "{}:{}: ошибка: {}", e.line, e.col, e.msg)
    } else {
        tr!(format, "{}:{}: error: {} [{}]", "{}:{}: ошибка: {} [{}]", e.line, e.col, e.msg, d)
    }
}

const RT_TABLE: [u32; RT_COUNT] = {
    let mut t = [0u32; RT_COUNT];
    let mut i = 0;
    while i < RT_COUNT {
        t[i] = RT_BASE + 4 * i as u32;
        i += 1;
    }
    t
};

pub struct RunOpts {
    pub args: String,
    /// Источник ввода (может блокироваться); None — конец ввода.
    pub input: Box<dyn FnMut() -> Option<u8> + Send>,
    pub output: Box<dyn FnMut(&[u8]) + Send>,
    /// Взвести, чтобы остановить программу.
    pub stop: Arc<AtomicBool>,
    pub max_steps: u64,
}

impl RunOpts {
    /// Ввод — готовые байты, вывод — в вектор (через `Arc<Mutex>`).
    pub fn buffered(input: Vec<u8>, args: &str) -> (Self, Arc<std::sync::Mutex<Vec<u8>>>) {
        let out = Arc::new(std::sync::Mutex::new(Vec::new()));
        let o2 = out.clone();
        let mut it = input.into_iter();
        (
            RunOpts {
                args: args.into(),
                input: Box::new(move || it.next()),
                output: Box::new(move |b| o2.lock().unwrap().extend_from_slice(b)),
                stop: Arc::new(AtomicBool::new(false)),
                max_steps: 3_000_000_000,
            },
            out,
        )
    }
}

#[derive(Debug, Clone)]
pub struct RunResult {
    /// Ok(код выхода) или Err(ошибка выполнения).
    pub status: Result<i32, String>,
    /// Блоков кучи, не освобождённых к выходу.
    pub leaks: usize,
    pub heap_peak: u32,
    pub depth: usize,
    pub steps: u64,
}

/// Выполнить программу. Тактовая частота платы — 240 МГц, так что
/// `steps / 240_000` ≈ мс на ESP32 (одна инструкция за такт — оптимистично).
pub fn run(p: &Program, o: RunOpts) -> RunResult {
    quiet_panics();
    let mut text = p.text.clone();
    text.resize(TEXT_CAP, 0);
    let mut data = vec![0; DATA_CAP];
    data[..p.data.len()].copy_from_slice(&p.data);
    data[..4].copy_from_slice(&(STACK + STACK_MARGIN).to_le_bytes());
    let m = Mem {
        text,
        data,
        heap: vec![0; HEAP_CAP],
        stack: vec![0; STACK_CAP],
        brk: HEAP,
        live: BTreeMap::new(),
        holes: BTreeMap::new(),
        peak: 0,
        input: o.input,
        unget: None,
        output: o.output,
        args: o.args.into_bytes(),
        rng: 0,
        steps: 0,
        socks: Vec::new(),
        pins: [-1; 40],
    };
    let mut cpu = Cpu { m, phys: vec![0; 4096], wb: 0, pc: 0, max_depth: 0, sar: 0, stop: o.stop, max_steps: o.max_steps };
    let entry = p.out.entry;
    let r = panic::catch_unwind(AssertUnwindSafe(|| cpu.run(entry)));
    let status = match r {
        Ok(v) => Ok(v as i32),
        Err(p) => match p.downcast::<Stop>() {
            Ok(s) => match *s {
                Stop::Exit(c) => Ok(c),
                Stop::Fail(m) => Err(m),
            },
            Err(_) => Err(tr!("internal emulator error", "внутренняя ошибка эмулятора").into()),
        },
    };
    RunResult { status, leaks: cpu.m.live.len(), heap_peak: cpu.m.peak, depth: cpu.max_depth, steps: cpu.m.steps }
}

/// Остановки эмулятора реализованы паникой с `Stop`: не печатаем их.
fn quiet_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if info.payload().downcast_ref::<Stop>().is_none() {
                prev(info);
            }
        }));
    });
}
