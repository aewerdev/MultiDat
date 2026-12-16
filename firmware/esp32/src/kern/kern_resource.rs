//! Лимиты ресурсов (`kern/kern_resource.c`, идея `rctl(8)` из FreeBSD).
//!
//! Жёсткие пределы заданы при сборке (MAXPROC, размеры стеков и слотов —
//! память под них выделена статически, «больше, чем есть» взять негде).
//! Мягкие правила меняются во время работы командой `rctl`:
//!   rctl -a user:0:maxproc:deny=4
//!   rctl -a user:0:cputime:sigxcpu=30
//!   rctl -a user:0:memoryuse:deny=16384
//!   rctl -a process:<pid>:cputime:sigxcpu=10

use mdat_lang::tr;
use super::param::*;
use super::proc::Kernel;
use mdat_abi::errno::{EINVAL, ESRCH};

#[derive(Clone, Copy)]
pub struct Rctl {
    /// Максимум пользовательских процессов (≤ MAXPROC−3).
    pub maxprocperuid: u32,
    /// Лимит ЦП по умолчанию для новых процессов, с (0 — нет).
    pub cputime: u32,
    /// Куча на процесс, байт (0 — без лимита, кроме размера кучи).
    pub memoryuse: u32,
}

impl Rctl {
    pub const DEFAULT: Rctl = Rctl { maxprocperuid: NUSTACK as u32, cputime: 0, memoryuse: HEAP_PER_PROC };
}

impl Kernel {
    /// Разбор и применение правила `subject:id:resource:action=amount`.
    pub fn rctl_add(&mut self, rule: &str) -> Result<(), i32> {
        let mut it = rule.split(':');
        let subject = it.next().ok_or(EINVAL)?;
        let id = it.next().ok_or(EINVAL)?;
        let resource = it.next().ok_or(EINVAL)?;
        let (action, amount) = it.next().ok_or(EINVAL)?.split_once('=').ok_or(EINVAL)?;
        let amount: u32 = amount.parse().map_err(|_| EINVAL)?;
        match (subject, resource, action) {
            ("user", "maxproc", "deny") => {
                if amount as usize > NUSTACK {
                    return Err(EINVAL);
                }
                self.rctl.maxprocperuid = amount;
            }
            ("user", "cputime", "sigxcpu") => self.rctl.cputime = amount,
            ("user", "memoryuse", "deny") => {
                if amount as usize > HEAP_SIZE {
                    return Err(EINVAL);
                }
                self.rctl.memoryuse = amount;
            }
            ("process", "cputime", "sigxcpu") => {
                let pid: u16 = id.parse().map_err(|_| EINVAL)?;
                let idx = self.pfind(pid).ok_or(ESRCH)?;
                if self.procs[idx].is_system() {
                    return Err(EINVAL);
                }
                self.procs[idx].cpulimit = amount;
            }
            _ => return Err(EINVAL),
        }
        Ok(())
    }

    /// Проверка лимита ЦП текущего процесса (раз в секунду).
    pub fn rctl_enforce(&mut self) {
        for idx in 1..MAXPROC {
            let p = &self.procs[idx];
            if !matches!(p.stat, super::proc::Stat::Run | super::proc::Stat::Sleep | super::proc::Stat::Stop) {
                continue;
            }
            if p.cpulimit != 0 && !p.is_system() && p.rtime / HZ as u64 >= p.cpulimit as u64 && p.siglist == 0 {
                tr!(crate::kprintf, "pid {} ({}): CPU time limit of {} s exceeded\n", "pid {} ({}): превышен лимит cputime={} с\n", p.pid, p.comm.as_str(), p.cpulimit);
                self.psignal(idx, mdat_abi::sig::SIGXCPU);
            }
        }
    }
}
