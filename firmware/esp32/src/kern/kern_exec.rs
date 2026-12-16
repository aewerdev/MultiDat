//! Создание процессов и запуск программ (`kern/kern_fork.c`, `kern/kern_exec.c`,
//! `kern/kern_kthread.c`).
//!
//! Программы — машинный код Xtensa, собранный хостом (`mdat build`) под
//! адреса конкретного слота: код в IRAM, данные в DRAM. Загрузчику не нужно
//! делать релокации: «компоновка при установке». В IRAM ESP32 можно писать и
//! читать только 32-битными словами — поэтому код хранится как `[u32]`.
//!
//! Слот хранит код и (сразу за ним) исходный образ .data/.rodata. При каждом
//! exec образ копируется в DRAM-область слота, .bss обнуляется — как `execve`
//! заново отображает сегменты.

use super::machdep;
use super::param::*;
use super::proc::{Kernel, Proc, Stat, P_SYSTEM};
use super::subr_prf::StrBuf;
use mdat_abi::errno::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotState {
    Free,
    Loading,
    Ready,
    Busy,
}

pub struct Slot {
    pub state: SlotState,
    pub name: StrBuf<{ MAXCOMLEN + 1 }>,
    pub entry: u32,
    pub text_len: u32,
    pub data_len: u32,
    pub bss_len: u32,
    pub crc: u32,
    pub runs: u32,
    /// Программа скомпилирована на плате (rcc): нужна среда RCC.
    pub rcc: bool,
}

impl Slot {
    pub const EMPTY: Slot = Slot {
        state: SlotState::Free,
        name: StrBuf::new(),
        entry: 0,
        text_len: 0,
        data_len: 0,
        bss_len: 0,
        crc: 0,
        runs: 0,
        rcc: false,
    };

    pub fn state_str(&self) -> &'static str {
        match self.state {
            SlotState::Free => "free",
            SlotState::Loading => "loading",
            SlotState::Ready => "ready",
            SlotState::Busy => "busy",
        }
    }
}

#[repr(C, align(16))]
struct SlotText([[u32; SLOT_TEXT / 4]; NSLOTS]);
#[repr(C, align(16))]
struct SlotData([[u8; SLOT_DATA]; NSLOTS]);

/// Код программ — в исполняемой IRAM (секция .rwtext скрипта esp-hal).
#[unsafe(link_section = ".rwtext.mdat_slots")]
static mut SLOT_TEXT_MEM: SlotText = SlotText([[0; SLOT_TEXT / 4]; NSLOTS]);
static mut SLOT_DATA_MEM: SlotData = SlotData([[0; SLOT_DATA]; NSLOTS]);

pub fn slot_text_base(n: usize) -> usize {
    (&raw const SLOT_TEXT_MEM) as usize + n * SLOT_TEXT
}
pub fn slot_data_base(n: usize) -> usize {
    (&raw const SLOT_DATA_MEM) as usize + n * SLOT_DATA
}

fn text_ptr(n: usize) -> *mut u32 {
    slot_text_base(n) as *mut u32
}
fn data_ptr(n: usize) -> *mut u8 {
    slot_data_base(n) as *mut u8
}

/// CRC-32 IEEE — та же, что у хоста (`mdat::image::Image::crc32`).
pub fn crc32_update(mut c: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    c
}

// ---------------------------------------------------------------- загрузчик

impl Kernel {
    pub fn slot_begin_load(&mut self, n: usize) -> Result<(), i32> {
        let s = self.slots.get_mut(n).ok_or(EINVAL)?;
        if s.state == SlotState::Busy {
            return Err(EBUSY);
        }
        *s = Slot::EMPTY;
        s.state = SlotState::Loading;
        Ok(())
    }

    pub fn slot_abort(&mut self, n: usize) {
        if let Some(s) = self.slots.get_mut(n) {
            if s.state == SlotState::Loading {
                *s = Slot::EMPTY;
            }
        }
    }
}

/// Записать кусок кода (смещение и длина кратны 4).
pub fn slot_write_text(n: usize, off: usize, bytes: &[u8]) -> Result<(), i32> {
    if n >= NSLOTS || off % 4 != 0 || bytes.len() % 4 != 0 || off + bytes.len() > SLOT_TEXT {
        return Err(EINVAL);
    }
    let base = text_ptr(n);
    for (i, w) in bytes.chunks_exact(4).enumerate() {
        let v = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        // SAFETY: в пределах слота; слот в состоянии Loading никто не исполняет.
        unsafe { base.add(off / 4 + i).write_volatile(v) };
    }
    Ok(())
}

/// Записать кусок данных (во временную DRAM-область слота).
pub fn slot_write_data(n: usize, off: usize, bytes: &[u8]) -> Result<(), i32> {
    if n >= NSLOTS || off + bytes.len() > SLOT_DATA {
        return Err(EINVAL);
    }
    // SAFETY: в пределах слота; слот в состоянии Loading.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr(n).add(off), bytes.len()) };
    Ok(())
}

fn text_byte_iter(n: usize, len: usize) -> impl Iterator<Item = u8> {
    let base = text_ptr(n);
    (0..len.div_ceil(4))
        .flat_map(move |i| unsafe { base.add(i).read_volatile() }.to_le_bytes())
        .take(len)
}

/// CRC образа слота (код из IRAM + данные) — как у загрузчика с хоста.
pub fn slot_crc(n: usize, text_len: usize, data: &[u8]) -> u32 {
    let mut c = !0u32;
    for b in text_byte_iter(n, text_len) {
        c = crc32_update(c, &[b]);
    }
    !crc32_update(c, data)
}

pub struct LoadInfo<'a> {
    pub entry: u32,
    pub text_len: usize,
    pub data_len: usize,
    pub bss_len: usize,
    pub crc: u32,
    pub name: &'a str,
}

/// Завершить загрузку: проверки, CRC, сохранение образа данных за кодом.
pub fn slot_finish(k: &mut Kernel, n: usize, li: &LoadInfo) -> Result<(), i32> {
    let s = k.slots.get(n).ok_or(EINVAL)?;
    if s.state != SlotState::Loading {
        return Err(EINVAL);
    }
    let tlen = li.text_len.next_multiple_of(4);
    let dlen = li.data_len.next_multiple_of(4);
    if tlen + dlen > SLOT_TEXT || dlen + li.bss_len > SLOT_DATA {
        return Err(E2BIG);
    }
    let tb = slot_text_base(n) as u32;
    if li.entry < tb || li.entry >= tb + li.text_len as u32 {
        return Err(ENOEXEC);
    }
    let mut c = !0u32;
    for b in text_byte_iter(n, li.text_len) {
        c = crc32_update(c, &[b]);
    }
    // SAFETY: в пределах слота.
    let data = unsafe { core::slice::from_raw_parts(data_ptr(n), li.data_len) };
    c = crc32_update(c, data);
    if !c != li.crc {
        return Err(EIO);
    }
    // Образ данных — в IRAM сразу за кодом (словами).
    let words = dlen / 4;
    for i in 0..words {
        let mut w = [0u8; 4];
        for (j, b) in w.iter_mut().enumerate() {
            *b = *data.get(i * 4 + j).unwrap_or(&0);
        }
        unsafe { text_ptr(n).add(tlen / 4 + i).write_volatile(u32::from_le_bytes(w)) };
    }
    let s = &mut k.slots[n];
    s.entry = li.entry;
    s.text_len = li.text_len as u32;
    s.data_len = li.data_len as u32;
    s.bss_len = li.bss_len as u32;
    s.crc = li.crc;
    s.name.clear();
    let _ = core::fmt::Write::write_str(&mut s.name, li.name);
    s.state = SlotState::Ready;
    Ok(())
}

/// Подготовить DRAM-сегмент слота перед exec: .data из образа, .bss = 0.
fn slot_prepare_data(n: usize, s: &Slot) {
    let tlen = (s.text_len as usize).next_multiple_of(4);
    let dlen = (s.data_len as usize).next_multiple_of(4);
    let d = data_ptr(n);
    for i in 0..dlen / 4 {
        let w = unsafe { text_ptr(n).add(tlen / 4 + i).read_volatile() };
        unsafe { (d.add(i * 4) as *mut u32).write_unaligned(w) };
    }
    // .bss начинается сразу за (выровненными хостом) данными.
    unsafe { core::ptr::write_bytes(d.add(s.data_len as usize), 0, s.bss_len as usize) };
}

// ---------------------------------------------------------------- стеки

#[repr(C, align(16))]
struct UStacks([[u8; USTACK_SIZE]; NUSTACK]);
static mut USTACKS: UStacks = UStacks([[0; USTACK_SIZE]; NUSTACK]);

impl Kernel {
    fn ustack_alloc(&mut self) -> Option<(u8, usize)> {
        let i = self.ustack_used.iter().position(|u| !u)?;
        self.ustack_used[i] = true;
        Some((i as u8, (&raw mut USTACKS) as usize + i * USTACK_SIZE))
    }

    /// Системный процесс с несколькими смежными блоками из пула стеков.
    /// Резервируем с конца, обычные процессы занимают блоки с начала.
    pub fn pooled_task(&mut self, name: &str, entry: extern "C" fn(u32) -> !,
        parent: u16, blocks: usize) -> Result<usize, i32> {
        let first = self.ustack_used.windows(blocks).rposition(|w| !w.contains(&true)).ok_or(ENOMEM)?;
        let base = (&raw mut USTACKS) as usize + first * USTACK_SIZE;
        let size = blocks * USTACK_SIZE;
        // SAFETY: весь диапазон свободен, Giant удерживается до setrunnable.
        unsafe { core::ptr::write_bytes(base as *mut u8, 0, size) };
        let i = self.proc_create(name, entry, (base, size), parent, P_SYSTEM, PRI_SH, None)?;
        self.ustack_used[first..first + blocks].fill(true);
        self.procs[i].ustack = Some(first as u8);
        self.procs[i].stack_count = blocks as u8;
        self.setrunnable(i);
        Ok(i)
    }

    /// `fork1` + `cpu_fork` (без копирования адресного пространства: его нет —
    /// новый процесс сразу начинает с `entry(arg)` на собственном стеке).
    pub fn proc_create(
        &mut self,
        name: &str,
        entry: extern "C" fn(u32) -> !,
        stack: (usize, usize),
        ppid: u16,
        flags: u32,
        pri: u8,
        pid: Option<u16>,
    ) -> Result<usize, i32> {
        let idx = (1..MAXPROC).find(|&i| self.procs[i].stat == Stat::Free).ok_or(EAGAIN)?;
        let pid = pid.unwrap_or_else(|| self.alloc_pid());
        let ticks = self.ticks;
        let p = &mut self.procs[idx];
        *p = Proc::EMPTY;
        p.stat = Stat::Idl;
        p.pid = pid;
        p.ppid = ppid;
        p.flag = flags;
        p.pri = pri;
        p.usrpri = pri;
        p.start_tick = ticks;
        let _ = core::fmt::Write::write_str(&mut p.comm, name);
        p.stack_base = stack.0;
        p.stack_size = stack.1;
        p.ctx = machdep::cpu_fork(entry, idx as u32, stack.0, stack.1);
        self.nforks += 1;
        Ok(idx)
    }

    /// Системный процесс (`kproc_create`) со своим статическим стеком.
    pub fn kproc_create(
        &mut self,
        name: &str,
        entry: extern "C" fn(u32) -> !,
        stack: (usize, usize),
        pri: u8,
        pid: u16,
    ) -> Result<u16, i32> {
        let idx = self.proc_create(name, entry, stack, 0, P_SYSTEM, pri, Some(pid))?;
        self.setrunnable(idx);
        Ok(pid)
    }

    /// Пользовательский процесс из пула стеков с проверкой лимитов
    /// (`kern.maxproc`, `maxprocperuid`, rctl).
    fn uproc_create(&mut self, name: &str, entry: extern "C" fn(u32) -> !, ppid: u16) -> Result<usize, i32> {
        // Процесс наследует uid создателя (как fork).
        let uid = self.cur().uid;
        if self.nprocs() >= MAXPROC {
            return Err(EAGAIN);
        }
        if self.nprocs_uid(uid) >= self.rctl.maxprocperuid as usize {
            return Err(EPROCLIM);
        }
        let (si, base) = self.ustack_alloc().ok_or(ENOMEM)?;
        match self.proc_create(name, entry, (base, USTACK_SIZE), ppid, 0, PUSER, None) {
            Ok(idx) => {
                let remote = self.cur().remote;
                let p = &mut self.procs[idx];
                p.remote = remote;
                p.ustack = Some(si);
                p.uid = uid;
                p.cpulimit = self.rctl.cputime;
                Ok(idx)
            }
            Err(e) => {
                self.ustack_used[si as usize] = false;
                Err(e)
            }
        }
    }

    /// `execve` программы из слота `n` новым процессом (fork+exec за один шаг,
    /// как `posix_spawn`). Возвращает PID.
    pub fn spawn_slot(&mut self, n: usize, args: &str, ppid: u16) -> Result<u16, i32> {
        let s = self.slots.get(n).ok_or(ENOENT)?;
        match s.state {
            SlotState::Ready => {}
            SlotState::Busy => return Err(EBUSY),
            _ => return Err(ENOENT),
        }
        if args.len() > MAXARGS {
            return Err(E2BIG);
        }
        let mut name = StrBuf::<{ MAXCOMLEN + 1 }>::new();
        let _ = core::fmt::Write::write_str(&mut name, s.name.as_str());
        let idx = self.uproc_create(name.as_str(), user_trampoline, ppid)?;
        slot_prepare_data(n, &self.slots[n]);
        let p = &mut self.procs[idx];
        p.slot = Some(n as u8);
        p.args[..args.len()].copy_from_slice(args.as_bytes());
        p.args_len = args.len();
        let pid = p.pid;
        self.slots[n].state = SlotState::Busy;
        self.slots[n].runs += 1;
        self.setrunnable(idx);
        Ok(pid)
    }

    /// Процесс, исполняющий функцию ядра, но на правах пользовательского
    /// (вытесняемый, с лимитами): `spin` и т. п.
    pub fn spawn_kfunc(&mut self, name: &str, entry: extern "C" fn(u32) -> !, ppid: u16) -> Result<u16, i32> {
        let idx = self.uproc_create(name, entry, ppid)?;
        let pid = self.procs[idx].pid;
        self.setrunnable(idx);
        Ok(pid)
    }
}

/// Первая функция пользовательского процесса: вызвать `_start` программы.
extern "C" fn user_trampoline(idx: u32) -> ! {
    let (entry, args, args_len, rcc) = super::with_kernel(|k| {
        let p = &k.procs[idx as usize];
        let slot = p.slot.map(|s| &k.slots[s as usize]);
        let rcc = match (slot, p.slot) {
            (Some(s), Some(n)) if s.rcc => {
                // Граница стека для пролога функций RCC — в слове 0 данных слота.
                let bound = (p.stack_base as u32) + rcc::abi::STACK_MARGIN;
                // SAFETY: данные слота подготовлены spawn_slot, процесс ещё не работает.
                unsafe { (slot_data_base(n as usize) as *mut u32).write_volatile(bound) };
                true
            }
            _ => false,
        };
        (slot.map(|s| s.entry).unwrap_or(0), p.args.as_ptr(), p.args_len, rcc)
    });
    if rcc {
        super::rcc_rt::io_reset(idx as usize);
    }
    if entry == 0 {
        super::kern_exit::exit(127);
    }
    // SAFETY: адрес проверен при загрузке (лежит в коде слота, CRC совпал).
    let f: mdat_abi::Entry = unsafe { core::mem::transmute(entry as usize) };
    let status = f(&super::sys_generic::SYSENT, args, args_len);
    super::kern_exit::exit(status)
}
