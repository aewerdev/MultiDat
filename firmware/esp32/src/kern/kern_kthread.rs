//! Потоки ядра (`kern/kern_kthread.c`) и привязка планировщика к esp-radio.
//!
//! Драйверу радио (esp-radio, внутри — бинарные блобы Espressif) нужна ОС в
//! духе FreeRTOS: задачи, задержки и очереди ожидания. Здесь всё это
//! выражено через механизмы ядра:
//!
//! * задача → системный процесс (P_SYSTEM) со стеком из кучи ядра;
//! * очередь ожидания → канал `tsleep`/`wakeup` (адрес очереди);
//! * время → микросекунды `esp_hal::time::Instant`.
//!
//! Тонкость: esp-radio зовёт `wait_until` внутри своего мьютекса, то есть
//! при запрещённых прерываниях. Поэтому `wait_until` только переводит процесс
//! в SSLEEP и запрашивает программное прерывание — переключение произойдёт,
//! когда мьютекс будет отпущен. Это та же схема, что у нашего `tsleep`.

use mdat_lang::tr;
use super::param::*;
use super::proc::{Kernel, Stat, P_SYSTEM, P_TIMEOUT};
use super::{kern_exit, machdep, with_kernel};
use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use core::ffi::c_void;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};
use esp_radio_rtos_driver::semaphore::{CompatSemaphore, SemaphoreHandle, SemaphoreKind, SemaphorePtr};
use esp_radio_rtos_driver::queue::CompatQueue;
use esp_radio_rtos_driver::timer::CompatTimer;
use esp_radio_rtos_driver::wait_queue::{WaitQueueImplementation, WaitQueuePtr};
use esp_radio_rtos_driver::{
    register_queue_implementation, register_scheduler_implementation, register_semaphore_implementation,
    register_timer_implementation, register_wait_queue_implementation, SchedulerImplementation, ThreadPtr,
};
use mdat_abi::errno::*;

/// Планировщик запущен (после `cpu_initclocks`).
pub static SCHED_RUNNING: AtomicBool = AtomicBool::new(false);

const KSTACK_ALIGN: usize = 16;
/// Самый высокий приоритет среди потоков ядра (меньше — лучше, как в BSD).
const PRI_KTHREAD_BEST: u8 = 1;

/// Микросекунды с загрузки.
#[inline]
pub fn now_us() -> u64 {
    esp_hal::time::Instant::now().duration_since_epoch().as_micros()
}

/// Микросекунды → тики (с округлением вверх, минимум 1).
fn us_to_ticks(us: u64) -> u32 {
    let per_tick = 1_000_000 / HZ as u64;
    us.div_ceil(per_tick).clamp(1, u32::MAX as u64) as u32
}

impl Kernel {
    /// `kthread_add`: системный процесс с собственным стеком из кучи ядра.
    /// Родитель — init (он и подберёт зомби, освободив стек).
    pub fn kthread_create(
        &mut self,
        name: &str,
        entry: usize,
        arg: usize,
        pri: u8,
        stack_size: usize,
    ) -> Result<usize, i32> {
        let size = stack_size.max(2048).next_multiple_of(KSTACK_ALIGN);
        let layout = Layout::from_size_align(size, KSTACK_ALIGN).map_err(|_| EINVAL)?;
        // SAFETY: размер ненулевой.
        let base = unsafe { alloc_zeroed(layout) };
        if base.is_null() {
            return Err(ENOMEM);
        }
        match self.proc_create(name, kthread_trampoline, (base as usize, size), 1, P_SYSTEM, pri, None) {
            Ok(idx) => {
                let p = &mut self.procs[idx];
                p.kentry = entry;
                p.karg = arg;
                p.kstack_heap = true;
                self.setrunnable(idx);
                Ok(idx)
            }
            Err(e) => {
                unsafe { dealloc(base, layout) };
                Err(e)
            }
        }
    }

    /// Освободить стек потока ядра (из `reap`).
    pub fn kthread_free_stack(&mut self, idx: usize) {
        let p = &mut self.procs[idx];
        if p.kstack_heap && p.stack_base != 0 {
            if let Ok(layout) = Layout::from_size_align(p.stack_size, KSTACK_ALIGN) {
                // SAFETY: выделен в kthread_create с тем же Layout; процесс — зомби.
                unsafe { dealloc(p.stack_base as *mut u8, layout) };
            }
            p.stack_base = 0;
            p.kstack_heap = false;
        }
    }

    /// Перевести текущий процесс в сон на `chan`, не переключаясь
    /// (переключит программное прерывание, когда его разрешат).
    fn sleep_prepare(&mut self, chan: usize, wmesg: &'static str, timo: u32) {
        let idx = self.curproc;
        if idx == 0 {
            return;
        }
        let ticks = self.ticks;
        let p = &mut self.procs[idx];
        p.stat = Stat::Sleep;
        p.wchan = chan;
        p.wmesg = wmesg;
        p.slptime = 0;
        p.flag &= !P_TIMEOUT;
        p.wake_at = if timo > 0 { ticks + timo as u64 } else { 0 };
        p.nvcsw += 1;
    }

    fn proc_index(&self, t: ThreadPtr) -> usize {
        let base = self.procs.as_ptr() as usize;
        (t.as_ptr() as usize - base) / core::mem::size_of_val(&self.procs[0])
    }
}

extern "C" fn kthread_trampoline(idx: u32) -> ! {
    let (entry, arg) = with_kernel(|k| {
        let p = &k.procs[idx as usize];
        (p.kentry, p.karg)
    });
    // SAFETY: адрес функции передал создатель потока.
    let f: extern "C" fn(*mut c_void) = unsafe { core::mem::transmute(entry) };
    f(arg as *mut c_void);
    kern_exit::exit(0)
}

/// Приоритет FreeRTOS (больше — важнее) → приоритет ядра (меньше — важнее).
/// Все потоки радио важнее sh и пользовательских процессов.
fn rtos_to_pri(p: u32) -> u8 {
    let p = p.min(31) as u8;
    PRI_KTHREAD_BEST + (31 - p) / 8
}

fn pri_to_rtos(pri: u8) -> u32 {
    31u32.saturating_sub((pri.saturating_sub(PRI_KTHREAD_BEST) as u32) * 8)
}

// ---------------------------------------------------------------- esp-radio

pub struct MdatScheduler;

impl SchedulerImplementation for MdatScheduler {
    fn initialized(&self) -> bool {
        SCHED_RUNNING.load(Ordering::Acquire)
    }

    fn yield_task(&self) {
        machdep::cpu_yield();
    }

    fn yield_task_from_isr(&self) {
        with_kernel(|k| k.need_resched = true);
        machdep::cpu_yield();
    }

    fn current_task(&self) -> ThreadPtr {
        with_kernel(|k| NonNull::from(&k.procs[k.curproc]).cast())
    }

    fn max_task_priority(&self) -> u32 {
        31
    }

    fn task_create(
        &self,
        name: &str,
        task: extern "C" fn(*mut c_void),
        param: *mut c_void,
        priority: u32,
        _core_id: Option<u32>,
        task_stack_size: usize,
    ) -> ThreadPtr {
        let r = with_kernel(|k| {
            let idx = k.kthread_create(name, task as usize, param as usize, rtos_to_pri(priority), task_stack_size)?;
            Ok::<_, i32>(NonNull::from(&k.procs[idx]).cast())
        });
        match r {
            Ok(t) => {
                tr!(crate::kprintf, "kthread: {} ({} B stack, priority {})\n", "kthread: {} (стек {} Б, приоритет {})\n", name, task_stack_size, priority);
                t
            }
            Err(e) => panic!("kthread {}: errno {}", name, e),
        }
    }

    fn schedule_task_deletion(&self, task_handle: Option<ThreadPtr>) {
        let me = with_kernel(|k| {
            let idx = match task_handle {
                Some(t) => k.proc_index(t),
                None => k.curproc,
            };
            k.exit1(idx, 0);
            idx == k.curproc
        });
        if me {
            loop {
                machdep::cpu_yield();
            }
        }
    }

    fn current_task_thread_semaphore(&self) -> SemaphorePtr {
        let cur = with_kernel(|k| k.procs[k.curproc].tsem);
        if let Some(p) = NonNull::new(cur as *mut ()) {
            return p;
        }
        // Создаём вне with_kernel: создание семафора выделяет память.
        let sem = SemaphoreHandle::new(SemaphoreKind::Counting { max: 1, initial: 0 }).leak();
        with_kernel(|k| {
            let i = k.curproc;
            k.procs[i].tsem = sem.as_ptr() as usize;
        });
        sem
    }

    unsafe fn task_priority(&self, task: ThreadPtr) -> u32 {
        with_kernel(|k| pri_to_rtos(k.procs[k.proc_index(task)].pri))
    }

    unsafe fn set_task_priority(&self, task: ThreadPtr, priority: u32) {
        with_kernel(|k| {
            let idx = k.proc_index(task);
            if k.procs[idx].is_system() {
                let pri = rtos_to_pri(priority);
                let p = &mut k.procs[idx];
                p.pri = pri;
                p.usrpri = pri;
            }
        })
    }

    fn usleep(&self, us: u32) {
        if us == 0 {
            machdep::cpu_yield();
            return;
        }
        let _ = super::kern_synch::tsleep(CHAN_USLEEP, "usleep", false, us_to_ticks(us as u64));
    }

    fn usleep_until(&self, target: u64) {
        let now = now_us();
        if target > now {
            self.usleep((target - now).min(u32::MAX as u64) as u32);
        }
    }

    fn now(&self) -> u64 {
        now_us()
    }
}

/// Канал «просто спим» для usleep: никто его не будит.
const CHAN_USLEEP: usize = 4;

register_scheduler_implementation!(pub static SCHEDULER: MdatScheduler = MdatScheduler);

/// Очередь ожидания: её адрес и есть канал сна.
pub struct MdatWaitQueue {
    _nonzero: u32,
}

impl WaitQueueImplementation for MdatWaitQueue {
    fn create() -> WaitQueuePtr {
        let q = alloc::boxed::Box::new(MdatWaitQueue { _nonzero: 0 });
        NonNull::from(alloc::boxed::Box::leak(q)).cast()
    }

    unsafe fn delete(queue: WaitQueuePtr) {
        drop(unsafe { alloc::boxed::Box::from_raw(queue.cast::<MdatWaitQueue>().as_ptr()) });
    }

    unsafe fn wait_until(queue: WaitQueuePtr, deadline_instant: Option<u64>) {
        let timo = match deadline_instant {
            None | Some(u64::MAX) => 0,
            Some(d) => us_to_ticks(d.saturating_sub(now_us())),
        };
        with_kernel(|k| k.sleep_prepare(queue.as_ptr() as usize, "radio", timo));
        machdep::cpu_yield();
    }

    unsafe fn notify(queue: WaitQueuePtr) {
        with_kernel(|k| k.wakeup(queue.as_ptr() as usize));
    }

    unsafe fn notify_from_isr(queue: WaitQueuePtr, higher_prio_task_waken: Option<&mut bool>) {
        let r = with_kernel(|k| {
            k.wakeup(queue.as_ptr() as usize);
            k.need_resched
        });
        if let Some(w) = higher_prio_task_waken {
            *w |= r;
        }
    }
}

register_wait_queue_implementation!(MdatWaitQueue);
register_semaphore_implementation!(CompatSemaphore);
register_timer_implementation!(CompatTimer);
register_queue_implementation!(CompatQueue);
