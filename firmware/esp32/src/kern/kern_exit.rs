//! Завершение процесса и ожидание потомков (`kern/kern_exit.c`).

use super::kern_exec::SlotState;
use super::kern_synch::tsleep_unless;
use super::param::*;
use super::proc::{chan_proc, Kernel, Proc, Stat};
use super::{machdep, tty, with_kernel};
use mdat_abi::errno::{ECHILD, EINTR};

impl Kernel {
    /// `exit1`: процесс становится зомби. Стек освобождается при `wait`,
    /// потому что сам процесс может ещё выполняться на нём до переключения.
    pub fn exit1(&mut self, idx: usize, xstat: i32) {
        if idx == 0 || self.procs[idx].stat == Stat::Zomb || self.procs[idx].stat == Stat::Free {
            return;
        }
        self.runq.remove(idx);
        let pid = self.procs[idx].pid;
        let ppid = self.procs[idx].ppid;
        {
            let p = &mut self.procs[idx];
            p.stat = Stat::Zomb;
            p.xstat = xstat;
            p.wchan = 0;
            p.siglist = 0;
        }
        super::subr_heap::free_all(pid);
        if let Some(s) = self.procs[idx].slot.take() {
            if let Some(slot) = self.slots.get_mut(s as usize) {
                if slot.state == SlotState::Busy {
                    slot.state = SlotState::Ready;
                }
            }
        }
        // Сироты переходят к init (pid 1).
        for c in 1..MAXPROC {
            if self.procs[c].stat != Stat::Free && self.procs[c].ppid == pid && c != idx {
                self.procs[c].ppid = 1;
            }
        }
        if let Some(pidx) = self.pfind(ppid) {
            self.wakeup(chan_proc(pidx));
        }
        if self.procs.iter().any(|p| p.stat == Stat::Zomb && p.ppid == 1) {
            self.wakeup(chan_proc(1));
        }
        tty::with_device(self.procs[idx].remote, |t| {
            if t.fg_pid == pid {
                t.fg_pid = 0;
            }
        });
        if idx == self.curproc {
            self.need_resched = true;
        }
    }

    /// Освободить ресурсы зомби (`proc_reap`).
    pub fn reap(&mut self, idx: usize) -> (u16, i32) {
        self.kthread_free_stack(idx);
        let p = &mut self.procs[idx];
        let r = (p.pid, p.xstat);
        if let Some(s) = p.ustack.take() {
            let first = s as usize;
            if p.remote || p.stack_count > 1 {
                // После wait стек уже не активен. Не оставлять ключи и ввод в пуле.
                use zeroize::Zeroize;
                unsafe { core::slice::from_raw_parts_mut(p.stack_base as *mut u8, p.stack_size) }.zeroize();
            }
            self.ustack_used[first..first + p.stack_count as usize].fill(false);
        }
        *p = Proc::EMPTY;
        r
    }
}

/// `_exit(2)` для текущего процесса. Не возвращается.
pub fn exit(status: i32) -> ! {
    with_kernel(|k| {
        let idx = k.curproc;
        k.exit1(idx, status & 0xff);
    });
    loop {
        machdep::cpu_yield();
    }
}

/// `wait4(2)`: дождаться потомка (`pid` = -1 — любого).
/// Ok(None) — при WNOHANG никто не завершился.
pub fn wait(pid: i32, nohang: bool) -> Result<Option<(u16, i32)>, i32> {
    loop {
        let r = with_kernel(|k| {
            let me = k.curproc;
            let mypid = k.procs[me].pid;
            let mut have_children = false;
            for c in 1..MAXPROC {
                let p = &k.procs[c];
                if p.stat == Stat::Free || p.ppid != mypid || c == me {
                    continue;
                }
                if pid > 0 && p.pid as i32 != pid {
                    continue;
                }
                have_children = true;
                if p.stat == Stat::Zomb {
                    return Ok(Some(k.reap(c)));
                }
            }
            if !have_children {
                Err(ECHILD)
            } else {
                Ok(None)
            }
        })?;
        if r.is_some() || nohang {
            return Ok(r);
        }
        let (me, mypid) = with_kernel(|k| (k.curproc, k.cur().pid));
        let zombie = move |k: &Kernel| k.procs.iter().any(|p| p.stat == Stat::Zomb && p.ppid == mypid);
        if tsleep_unless(chan_proc(me), "wait", true, 0, zombie) == EINTR {
            return Err(EINTR);
        }
    }
}
