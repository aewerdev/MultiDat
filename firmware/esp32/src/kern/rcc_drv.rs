//! Компилятор RCC как процесс ядра: исходник из tmpfs → машинный код прямо
//! в IRAM-слот, без промежуточных файлов (как `cc` + `ld` за один проход).
//!
//! Процесс `rcc` создаётся на каждую компиляцию со своим статическим стеком
//! (разбор рекурсивный) и общей рабочей областью компилятора; одновременно
//! идёт не больше одной компиляции.

use super::kern_exec::{self, LoadInfo, SlotState};
use super::param::*;
use super::subr_prf::StrBuf;
use super::{kern_exit, rcc_rt, tmpfs, with_kernel};
use core::sync::atomic::{AtomicBool, Ordering};
use mdat_abi::errno::*;
use rcc::{compile, CodeSink, CompileError, Output, Target, Workspace};

static mut WS: Workspace = Workspace::new();

#[repr(C, align(16))]
struct Stack([u8; RCC_STACK_SIZE]);
static mut STACK: Stack = Stack([0; RCC_STACK_SIZE]);

static BUSY: AtomicBool = AtomicBool::new(false);

pub enum JobResult {
    None,
    Ok(Output, u32),
    Compile(CompileError),
    Sys(i32),
}

pub struct Job {
    pub src: StrBuf<{ tmpfs::NAMELEN }>,
    pub name: StrBuf<{ MAXCOMLEN + 1 }>,
    pub slot: usize,
    pub result: JobResult,
}

static mut JOB: Job = Job { src: StrBuf::new(), name: StrBuf::new(), slot: 0, result: JobResult::None };

/// Запись в IRAM: только 32-битные слова — чтение-изменение-запись.
struct IramSink {
    base: usize,
    cap: usize,
}

impl CodeSink for IramSink {
    #[inline]
    fn put(&mut self, off: usize, b: u8) {
        if off >= self.cap {
            return;
        }
        let p = (self.base + (off & !3)) as *mut u32;
        let sh = (off & 3) * 8;
        // SAFETY: внутри слота в состоянии Loading.
        unsafe {
            let w = p.read_volatile();
            p.write_volatile((w & !(0xff << sh)) | ((b as u32) << sh));
        }
    }
}

extern "C" fn rcc_main(_: u32) -> ! {
    // SAFETY: JOB заполнен sh до запуска; sh ждёт завершения.
    let job = unsafe { &mut *(&raw mut JOB) };
    job.result = run(job);
    kern_exit::exit(match job.result {
        JobResult::Ok(..) => 0,
        _ => 1,
    })
}

fn run(job: &Job) -> JobResult {
    let n = job.slot;
    let src = match tmpfs::lock(job.src.as_str()) {
        Ok(s) => s,
        Err(e) => return JobResult::Sys(e),
    };
    if let Err(e) = with_kernel(|k| k.slot_begin_load(n)) {
        tmpfs::unlock();
        return JobResult::Sys(e);
    }
    let rt = rcc_rt::rt_table();
    let tg = Target {
        text_base: kern_exec::slot_text_base(n) as u32,
        text_cap: SLOT_TEXT,
        data_base: kern_exec::slot_data_base(n) as u32,
        rt: &rt,
    };
    // SAFETY: слот в состоянии Loading — его DRAM-область ничья.
    let data = unsafe { core::slice::from_raw_parts_mut(kern_exec::slot_data_base(n) as *mut u8, SLOT_DATA) };
    let mut sink = IramSink { base: kern_exec::slot_text_base(n), cap: SLOT_TEXT };
    let t0 = with_kernel(|k| k.uptime_ms());
    // SAFETY: одна компиляция за раз (BUSY).
    let ws = unsafe { &mut *(&raw mut WS) };
    let r = compile(src, &tg, ws, &mut sink, data);
    tmpfs::unlock();
    let ms = (with_kernel(|k| k.uptime_ms()) - t0) as u32;
    match r {
        Ok(o) => {
            let crc = kern_exec::slot_crc(n, o.text_len, &data[..o.data_len]);
            let li = LoadInfo { entry: o.entry, text_len: o.text_len, data_len: o.data_len, bss_len: 0, crc, name: job.name.as_str() };
            match with_kernel(|k| {
                kern_exec::slot_finish(k, n, &li)?;
                k.slots[n].rcc = true;
                Ok::<(), i32>(())
            }) {
                Ok(()) => JobResult::Ok(o, ms),
                Err(e) => {
                    with_kernel(|k| k.slot_abort(n));
                    JobResult::Sys(e)
                }
            }
        }
        Err(e) => {
            with_kernel(|k| k.slot_abort(n));
            JobResult::Compile(e)
        }
    }
}

/// Выбор слота: свободный слот с этим именем, иначе свободный, иначе
/// готовый (не занятый) — самый давно загруженный не ищем: первый попавшийся.
fn pick_slot(name: &str) -> Option<usize> {
    with_kernel(|k| {
        let s = &k.slots;
        (0..NSLOTS)
            .find(|&i| s[i].state == SlotState::Ready && s[i].name.as_str() == name)
            .or_else(|| (0..NSLOTS).find(|&i| s[i].state == SlotState::Free))
            .or_else(|| (0..NSLOTS).find(|&i| s[i].state == SlotState::Ready))
    })
}

/// Запустить компиляцию процессом `rcc` (потомок `ppid`). Возвращает PID;
/// результат — [`take_result`] после `wait`.
pub fn start(src: &str, name: &str, ppid: u16) -> Result<(u16, usize), i32> {
    if BUSY.swap(true, Ordering::Acquire) {
        return Err(EBUSY);
    }
    let r = (|| {
        if !tmpfs::exists(src) {
            return Err(ENOENT);
        }
        let n = pick_slot(name).ok_or(EBUSY)?;
        // SAFETY: BUSY захвачен — JOB наш.
        let job = unsafe { &mut *(&raw mut JOB) };
        job.src.clear();
        let _ = core::fmt::Write::write_str(&mut job.src, src);
        job.name.clear();
        let _ = core::fmt::Write::write_str(&mut job.name, name);
        job.slot = n;
        job.result = JobResult::None;
        let base = (&raw mut STACK) as usize;
        with_kernel(|k| {
            let idx = k.proc_create("rcc", rcc_main, (base, RCC_STACK_SIZE), ppid, 0, PUSER, None)?;
            // Компилятор читает исходник с правами вызвавшего.
            k.procs[idx].uid = k.cur().uid;
            k.setrunnable(idx);
            Ok((k.procs[idx].pid, n))
        })
    })();
    if r.is_err() {
        BUSY.store(false, Ordering::Release);
    }
    r
}

/// Забрать результат (после завершения процесса `rcc`) и освободить компилятор.
pub fn take_result() -> JobResult {
    // SAFETY: процесс rcc завершён.
    let job = unsafe { &mut *(&raw mut JOB) };
    let r = core::mem::replace(&mut job.result, JobResult::None);
    BUSY.store(false, Ordering::Release);
    r
}
