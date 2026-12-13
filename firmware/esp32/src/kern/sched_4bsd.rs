//! Планировщик 4BSD (`kern/sched_4bsd.c`, McKusick & Karels).
//!
//! * Очереди готовых: NQS=16 очередей по RQ_PPQ=4 приоритета + битовая карта
//!   непустых (`runq` из FreeBSD `kern_switch.c`), выбор — первый установленный бит.
//! * p_estcpu растёт на 1 каждый тик, пока процесс на ЦП; раз в секунду
//!   `schedcpu` гасит его коэффициентом (2·load)/(2·load+1) — «decay filter».
//! * Пользовательский приоритет: PUSER + estcpu/4 + 2·nice (`resetpriority`).
//! * Квант — hz/10: по его истечении `roundrobin` просит перепланирования.
//! * Системные процессы (P_SYSTEM: init, sh) имеют фиксированный приоритет.

use super::param::*;
use super::proc::{Kernel, Stat};

pub struct RunQ {
    bits: u16,
    q: [[u8; MAXPROC]; NQS],
    n: [u8; NQS],
}

impl RunQ {
    pub const fn new() -> Self {
        Self { bits: 0, q: [[0; MAXPROC]; NQS], n: [0; NQS] }
    }

    pub fn add(&mut self, idx: usize, pri: u8) {
        let qi = (pri / RQ_PPQ) as usize;
        let n = self.n[qi] as usize;
        if n < MAXPROC {
            self.q[qi][n] = idx as u8;
            self.n[qi] += 1;
            self.bits |= 1 << qi;
        }
    }

    pub fn remove(&mut self, idx: usize) -> bool {
        for qi in 0..NQS {
            let n = self.n[qi] as usize;
            if let Some(pos) = self.q[qi][..n].iter().position(|&x| x as usize == idx) {
                self.q[qi].copy_within(pos + 1..n, pos);
                self.n[qi] -= 1;
                if self.n[qi] == 0 {
                    self.bits &= !(1 << qi);
                }
                return true;
            }
        }
        false
    }

    /// `runq_choose`: голова самой приоритетной непустой очереди.
    pub fn choose(&mut self) -> Option<usize> {
        if self.bits == 0 {
            return None;
        }
        let qi = self.bits.trailing_zeros() as usize;
        let idx = self.q[qi][0] as usize;
        let n = self.n[qi] as usize;
        self.q[qi].copy_within(1..n, 0);
        self.n[qi] -= 1;
        if self.n[qi] == 0 {
            self.bits &= !(1 << qi);
        }
        Some(idx)
    }

    /// Лучшая (наименьшая) очередь, если есть готовые.
    pub fn best_queue(&self) -> Option<usize> {
        (self.bits != 0).then(|| self.bits.trailing_zeros() as usize)
    }

    pub fn count(&self) -> usize {
        self.n.iter().map(|&n| n as usize).sum()
    }
}

/// Коэффициент затухания estcpu: loadfac/(loadfac+FSCALE), loadfac = 2·load.
#[inline(never)]
fn decay_cpu(loadav: u32, estcpu: u32) -> u32 {
    // Всё в u32: loadfac < 2^18, estcpu ≤ ESTCPULIM < 2^7 — переполнения нет.
    // (В u64 бэкенд LLVM-Xtensa спотыкается на этом делении.)
    let loadfac = 2 * loadav.min(64 * FSCALE);
    loadfac * estcpu / (loadfac + core::hint::black_box(FSCALE))
}

impl Kernel {
    /// `resetpriority`: пересчёт пользовательского приоритета.
    pub fn resetpriority(&mut self, idx: usize) {
        let p = &mut self.procs[idx];
        if p.is_system() || idx == 0 {
            return;
        }
        let pri = PUSER as i32 + (p.estcpu / 4) as i32 + 2 * p.nice as i32;
        let pri = pri.clamp(PUSER as i32 - 2 * (-NICE_MIN) as i32, PRI_MAX as i32) as u8;
        p.usrpri = pri;
        let old = p.pri;
        p.pri = pri;
        // Процесс в очереди с изменившимся номером очереди — переставляем.
        if p.stat == Stat::Run && idx != self.curproc && old / RQ_PPQ != pri / RQ_PPQ {
            if self.runq.remove(idx) {
                self.runq.add(idx, pri);
            }
        }
    }

    /// `setrunnable`/`setrunqueue`: процесс становится готовым.
    pub fn setrunnable(&mut self, idx: usize) {
        let p = &mut self.procs[idx];
        if p.stat == Stat::Run || p.stat == Stat::Free || p.stat == Stat::Zomb {
            return;
        }
        p.stat = Stat::Run;
        p.wchan = 0;
        p.wmesg = "";
        // `updatepri`: долго спавший процесс «забывает» потраченное ЦП.
        if p.slptime > 1 {
            let load = self.loadav[0];
            let mut est = p.estcpu;
            for _ in 0..p.slptime.min(7) {
                est = decay_cpu(load, est);
            }
            p.estcpu = est;
            p.slptime = 0;
            self.resetpriority(idx);
        }
        let pri = self.procs[idx].pri;
        // Текущий процесс в очередь не кладём: его положит mi_switch.
        if idx != self.curproc && idx != 0 {
            self.runq.add(idx, pri);
        }
        self.maybe_preempt(pri);
    }

    /// Готов процесс с лучшим приоритетом, чем текущий, — просим перепланирования.
    pub fn maybe_preempt(&mut self, pri: u8) {
        let cur = &self.procs[self.curproc];
        if self.curproc == 0 || pri / RQ_PPQ < cur.pri / RQ_PPQ || cur.stat != Stat::Run {
            self.need_resched = true;
        }
    }

    /// Учёт тика для текущего процесса (`statclock` + `sched_clock`).
    pub fn sched_clock(&mut self) {
        let idx = self.curproc;
        let p = &mut self.procs[idx];
        p.rtime += 1;
        p.cpticks += 1;
        if idx != 0 && !p.is_system() {
            p.estcpu = (p.estcpu + 1).min(ESTCPULIM);
            if p.estcpu % 4 == 0 {
                self.resetpriority(idx);
            }
        }
        // `roundrobin`: квант истёк — уступаем равным по приоритету.
        if self.quantum_left > 0 {
            self.quantum_left -= 1;
        }
        if self.quantum_left == 0 {
            self.quantum_left = self.quantum;
            if self.runq.best_queue().is_some() {
                self.need_resched = true;
            }
        }
        // Появился более приоритетный готовый процесс.
        if let Some(q) = self.runq.best_queue() {
            if idx == 0 || q < (self.procs[idx].pri / RQ_PPQ) as usize {
                self.need_resched = true;
            }
        }
    }

    /// `schedcpu`: раз в секунду — затухание estcpu и %CPU, slptime.
    pub fn schedcpu(&mut self) {
        let load = self.loadav[0];
        for idx in 0..MAXPROC {
            let p = &mut self.procs[idx];
            if p.stat == Stat::Free || p.stat == Stat::Zomb {
                continue;
            }
            if p.stat == Stat::Sleep || p.stat == Stat::Stop {
                p.slptime += 1;
            }
            // %CPU: pctcpu = pctcpu·ccpu + (1−ccpu)·(cpticks/hz)
            let recent = p.cpticks.min(HZ) * FSCALE / HZ;
            p.pctcpu = (p.pctcpu * CCPU + (FSCALE - CCPU) * recent) >> FSHIFT;
            p.cpticks = 0;
            if p.slptime > 1 {
                continue;
            }
            let nice = p.nice.max(0) as u32;
            p.estcpu = (decay_cpu(load, p.estcpu) + nice).min(ESTCPULIM);
            self.resetpriority(idx);
        }
    }

    /// Средняя загрузка (`loadav`): готовые + текущий (кроме idle).
    pub fn loadav_update(&mut self) {
        let mut nrun = self.runq.count() as u32;
        if self.curproc != 0 && self.procs[self.curproc].stat == Stat::Run {
            nrun += 1;
        }
        for i in 0..3 {
            self.loadav[i] = (CEXP[i] * self.loadav[i] + nrun * FSCALE * (FSCALE - CEXP[i])) >> FSHIFT;
        }
    }
}
