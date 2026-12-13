//! Сигналы (`kern/kern_sig.c`), минимальный набор.
//!
//! Обработчиков в пользовательском коде пока нет: действие по умолчанию —
//! завершить процесс (код 128+сигнал, как в sh), SIGSTOP/SIGCONT —
//! остановка/продолжение. Системные процессы (P_SYSTEM) сигналов не получают —
//! кроме их собственного ^C, который они читают как EINTR.

use super::proc::{Kernel, Proc, Stat, P_SINTR, P_STOPPED};
use mdat_abi::errno::{EINVAL, EPERM, ESRCH};
use mdat_abi::sig::*;

const fn bit(sig: i32) -> u32 {
    1 << (sig as u32)
}

/// Сигналы, завершающие процесс по умолчанию.
const FATAL: u32 = !(bit(SIGSTOP) | bit(SIGCONT) | 1);

pub fn has_pending(p: &Proc) -> bool {
    p.siglist != 0
}

pub fn fatal_pending(p: &Proc) -> bool {
    !p.is_system() && p.siglist & FATAL != 0
}

pub fn first_fatal(p: &Proc) -> i32 {
    // SIGKILL — в приоритете.
    if p.siglist & bit(SIGKILL) != 0 {
        return SIGKILL;
    }
    (p.siglist & FATAL).trailing_zeros() as i32
}

impl Kernel {
    /// `psignal`: послать сигнал процессу по индексу.
    pub fn psignal(&mut self, idx: usize, sig: i32) {
        let cur = self.curproc;
        let p = &mut self.procs[idx];
        match sig {
            SIGSTOP if !p.is_system() => {
                p.flag |= P_STOPPED;
                if idx == cur {
                    self.need_resched = true;
                } else if p.stat == Stat::Run && self.runq.remove(idx) {
                    p.stat = Stat::Stop;
                }
                return;
            }
            SIGCONT => {
                p.flag &= !P_STOPPED;
                if p.stat == Stat::Stop {
                    self.setrunnable(idx);
                }
                return;
            }
            _ => {}
        }
        p.siglist |= bit(sig);
        if sig == SIGKILL {
            p.flag &= !P_STOPPED;
        }
        // Прерываемый сон — будим, tsleep вернёт EINTR (или mi_switch убьёт).
        if p.stat == Stat::Sleep && p.flag & P_SINTR != 0 {
            self.setrunnable(idx);
        } else if p.stat == Stat::Stop && sig == SIGKILL {
            self.setrunnable(idx);
        }
        if idx == cur {
            // Доставим на ближайшем переключении.
            self.need_resched = !self.procs[idx].is_system() && fatal_pending(&self.procs[idx]);
        }
    }

    /// kill(2) по PID.
    pub fn kill(&mut self, pid: i32, sig: i32) -> Result<(), i32> {
        if !(0..NSIG).contains(&sig) {
            return Err(EINVAL);
        }
        let idx = self.pfind(pid as u16).filter(|_| pid > 0).ok_or(ESRCH)?;
        let p = &self.procs[idx];
        if p.stat == Stat::Zomb {
            return Ok(());
        }
        if idx == 0 || (p.is_system() && sig != 0) {
            return Err(EPERM);
        }
        if sig != 0 {
            self.psignal(idx, sig);
        }
        Ok(())
    }
}

/// Имя сигнала для kill -l / сообщений.
pub fn signame(sig: i32) -> &'static str {
    match sig {
        SIGHUP => "HUP",
        SIGINT => "INT",
        SIGQUIT => "QUIT",
        SIGABRT => "ABRT",
        SIGKILL => "KILL",
        SIGSEGV => "SEGV",
        SIGTERM => "TERM",
        SIGSTOP => "STOP",
        SIGCONT => "CONT",
        SIGXCPU => "XCPU",
        _ => "?",
    }
}

pub fn signum(name: &str) -> Option<i32> {
    if let Ok(n) = name.parse::<i32>() {
        return Some(n);
    }
    let name = name.strip_prefix("SIG").unwrap_or(name);
    [SIGHUP, SIGINT, SIGQUIT, SIGABRT, SIGKILL, SIGSEGV, SIGTERM, SIGSTOP, SIGCONT, SIGXCPU]
        .into_iter()
        .find(|&s| signame(s).eq_ignore_ascii_case(name))
}
