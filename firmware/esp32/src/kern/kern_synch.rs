//! Сон и пробуждение, переключение контекста (`kern/kern_synch.c`).
//!
//! `tsleep(chan, wmesg, timo)` / `wakeup(chan)` — классический BSD-механизм
//! каналов ожидания: канал — любое число-адрес, процесс спит на нём, пока
//! кто-то не вызовет `wakeup` с тем же каналом (или не истечёт таймаут).

use mdat_lang::tr;
use super::kern_sig;
use super::machdep;
use super::param::*;
use super::proc::{Kernel, Stat, P_SINTR, P_STOPPED, P_TIMEOUT};
use super::with_kernel;
use esp_hal::xtensa_lx_rt::exception::Context;
use mdat_abi::errno::{EINTR, EWOULDBLOCK};

/// Признак «прерываемого сна» (PCATCH): сигнал будит процесс с EINTR.
pub const PCATCH: bool = true;

/// Спать на канале `chan`. `timo` — таймаут в тиках (0 — без таймаута).
/// Возвращает 0, EWOULDBLOCK (таймаут) или EINTR (сигнал).
pub fn tsleep(chan: usize, wmesg: &'static str, catch: bool, timo: u32) -> i32 {
    tsleep_unless(chan, wmesg, catch, timo, |_| false)
}

/// tsleep с условием, проверяемым атомарно с переходом в сон: если `ready`
/// уже истинно — не спим. Так не теряется wakeup, пришедший между проверкой
/// условия и засыпанием (в BSD ту же роль играет мьютекс, передаваемый в msleep).
pub fn tsleep_unless(
    chan: usize,
    wmesg: &'static str,
    catch: bool,
    timo: u32,
    ready: impl FnOnce(&Kernel) -> bool,
) -> i32 {
    let early = with_kernel(|k| {
        let idx = k.curproc;
        if idx == 0 || ready(k) {
            // proc0 (idle) не спит; условие уже выполнено.
            return Some(0);
        }
        let ticks = k.ticks;
        let p = &mut k.procs[idx];
        if catch && kern_sig::has_pending(p) {
            return Some(EINTR);
        }
        p.stat = Stat::Sleep;
        p.wchan = chan;
        p.wmesg = wmesg;
        p.slptime = 0;
        p.flag &= !P_TIMEOUT;
        if catch {
            p.flag |= P_SINTR;
        } else {
            p.flag &= !P_SINTR;
        }
        p.wake_at = if timo > 0 { ticks + timo as u64 } else { 0 };
        p.nvcsw += 1;
        None
    });
    if let Some(r) = early {
        return r;
    }
    // Если wakeup случится между установкой SSLEEP и этим вызовом —
    // процесс уже SRUN, и mi_switch просто вернёт его в очередь.
    machdep::cpu_yield();
    with_kernel(|k| {
        let p = &mut k.procs[k.curproc];
        p.flag &= !P_SINTR;
        if p.flag & P_TIMEOUT != 0 {
            p.flag &= !P_TIMEOUT;
            EWOULDBLOCK
        } else if catch && kern_sig::has_pending(p) {
            EINTR
        } else {
            0
        }
    })
}

/// pause(9): поспать `ms` миллисекунд.
pub fn pause_ms(ms: u32, catch: bool) -> i32 {
    let ticks = (ms as u64 * HZ as u64).div_ceil(1000).max(1) as u32;
    match tsleep(super::proc::CHAN_PAUSE, "pause", catch, ticks) {
        EWOULDBLOCK => 0,
        e => e,
    }
}

/// `sched_yield(2)`: уступить ЦП, оставаясь готовым.
pub fn yield_cpu() {
    with_kernel(|k| {
        let idx = k.curproc;
        k.procs[idx].nvcsw += 1;
    });
    machdep::cpu_yield();
}

impl Kernel {
    /// Разбудить всех, кто спит на `chan`.
    pub fn wakeup(&mut self, chan: usize) {
        for idx in 1..MAXPROC {
            let p = &self.procs[idx];
            if p.stat == Stat::Sleep && p.wchan == chan {
                self.setrunnable(idx);
            }
        }
    }

    /// Обработка таймаутов сна (упрощённый callout: таблица мала, линейный проход).
    pub fn softclock(&mut self) {
        let now = self.ticks;
        for idx in 1..MAXPROC {
            let p = &mut self.procs[idx];
            if p.stat == Stat::Sleep && p.wake_at != 0 && p.wake_at <= now {
                p.flag |= P_TIMEOUT;
                p.wake_at = 0;
                self.setrunnable(idx);
            }
        }
    }

    /// `mi_switch` + `cpu_switch`: сохранить кадр текущего процесса, выбрать
    /// следующий и подставить его кадр. Вызывается только из обработчика
    /// прерывания уровня 1 (Timer0/Software0): на выходе ассемблерный
    /// RESTORE_CONTEXT восстановит регистры уже нового процесса, включая SP.
    pub fn mi_switch(&mut self, frame: &mut Context) {
        let old = self.curproc;
        self.procs[old].ctx = *frame;
        self.need_resched = false;

        if old != 0 && !machdep::stack_ok(&self.procs[old]) {
            self.stack_overflows += 1;
            let pid = self.procs[old].pid;
            tr!(crate::kprintf, "pid {} ({}): stack overflow, process killed\n", "pid {} ({}): переполнение стека, процесс убит\n", pid, self.procs[old].comm.as_str());
            self.exit1(old, 128 + mdat_abi::sig::SIGSEGV);
        }

        if old != 0 && self.procs[old].stat == Stat::Run {
            let p = &self.procs[old];
            if kern_sig::fatal_pending(p) {
                let sig = kern_sig::first_fatal(p);
                self.exit1(old, 128 + sig);
            } else if p.flag & P_STOPPED != 0 {
                self.procs[old].stat = Stat::Stop;
            } else {
                // Вытеснен, не уступив сам (`nivcsw`).
                self.procs[old].nivcsw += 1;
                let pri = self.procs[old].pri;
                self.runq.add(old, pri);
            }
        }

        let next = loop {
            let Some(n) = self.runq.choose() else { break 0 };
            let p = &self.procs[n];
            if p.stat != Stat::Run {
                continue;
            }
            if kern_sig::fatal_pending(p) {
                let sig = kern_sig::first_fatal(p);
                self.exit1(n, 128 + sig);
                continue;
            }
            if p.flag & P_STOPPED != 0 {
                self.procs[n].stat = Stat::Stop;
                continue;
            }
            break n;
        };

        if next != old {
            self.nswitch += 1;
        }
        self.curproc = next;
        super::tty::select_remote(self.procs[next].remote);
        self.quantum_left = self.quantum;
        *frame = self.procs[next].ctx;
    }
}
