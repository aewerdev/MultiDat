//! Часы (`kern/kern_clock.c`): `hardclock` вызывается на каждом тике (HZ раз
//! в секунду) из прерывания таймера CCOMPARE0 (см. machdep).

use super::param::*;
use super::proc::{Kernel, CHAN_LBOLT};

impl Kernel {
    pub fn hardclock(&mut self) {
        self.ticks += 1;
        self.sched_clock();
        self.softclock();
        if self.ticks % HZ as u64 == 0 {
            // Раз в секунду: schedcpu, лимиты, «lbolt».
            self.schedcpu();
            self.rctl_enforce();
            self.wakeup(CHAN_LBOLT);
        }
        if self.ticks % (5 * HZ as u64) == 0 {
            self.loadav_update();
        }
    }
}
