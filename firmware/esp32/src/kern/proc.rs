//! Таблица процессов (`sys/proc.h`, `kern/kern_proc.c`).

use super::kern_exec::Slot;
use super::kern_resource::Rctl;
use super::param::*;
use super::sched_4bsd::RunQ;
use super::subr_prf::StrBuf;
use esp_hal::xtensa_lx_rt::exception::Context;

/// Состояние процесса (`p_stat`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stat {
    /// Слот таблицы свободен.
    Free,
    /// SIDL — создаётся.
    Idl,
    /// SRUN — готов или выполняется.
    Run,
    /// SSLEEP — ждёт события (`wchan`).
    Sleep,
    /// SSTOP — остановлен сигналом.
    Stop,
    /// SZOMB — завершён, ждёт wait() родителя.
    Zomb,
}

/// `p_flag`.
pub const P_SYSTEM: u32 = 0x0200;
pub const P_STOPPED: u32 = 0x0004;
pub const P_TIMEOUT: u32 = 0x0400;
pub const P_SINTR: u32 = 0x0080;

pub struct Proc {
    pub stat: Stat,
    pub pid: u16,
    pub ppid: u16,
    pub uid: u16,
    pub flag: u32,
    pub comm: StrBuf<{ MAXCOMLEN + 1 }>,

    // Планирование (sched_4bsd).
    pub pri: u8,
    pub usrpri: u8,
    pub nice: i8,
    pub estcpu: u32,
    /// Тики за текущую секунду (для %CPU).
    pub cpticks: u32,
    /// %CPU в FSCALE.
    pub pctcpu: u32,
    /// Секунд в сне (`p_slptime`).
    pub slptime: u32,
    /// Отработано тиков всего (`p_rux.rux_runtime`).
    pub rtime: u64,
    pub start_tick: u64,
    pub nvcsw: u32,
    pub nivcsw: u32,

    // Сон.
    pub wchan: usize,
    pub wmesg: &'static str,
    pub wake_at: u64,

    // Сигналы и выход.
    pub siglist: u32,
    pub xstat: i32,

    // Машинно-зависимое (`p_md`/`td_pcb`).
    pub ctx: Context,
    pub stack_base: usize,
    pub stack_size: usize,
    pub ustack: Option<u8>,
    pub stack_count: u8,
    pub remote: bool,

    // Образ.
    pub slot: Option<u8>,
    pub args: [u8; MAXARGS],
    pub args_len: usize,
    /// Лимит процессорного времени, с (RLIMIT_CPU). 0 — без лимита.
    pub cpulimit: u32,

    // Поток ядра (`kthread`): функция, аргумент и стек из общей кучи ядра.
    pub kentry: usize,
    pub karg: usize,
    pub kstack_heap: bool,
    /// Семафор потока для esp-radio (`thread_semaphore`), 0 — не создан.
    pub tsem: usize,
}

impl Proc {
    pub const EMPTY: Proc = Proc {
        stat: Stat::Free,
        pid: 0,
        ppid: 0,
        uid: 0,
        flag: 0,
        comm: StrBuf::new(),
        pri: PRI_MAX,
        usrpri: PRI_MAX,
        nice: 0,
        estcpu: 0,
        cpticks: 0,
        pctcpu: 0,
        slptime: 0,
        rtime: 0,
        start_tick: 0,
        nvcsw: 0,
        nivcsw: 0,
        wchan: 0,
        wmesg: "",
        wake_at: 0,
        siglist: 0,
        xstat: 0,
        // SAFETY: Context — набор u32, нулевое значение корректно.
        ctx: unsafe { core::mem::zeroed() },
        stack_base: 0,
        stack_size: 0,
        ustack: None,
        stack_count: 1,
        remote: false,
        slot: None,
        args: [0; MAXARGS],
        args_len: 0,
        cpulimit: 0,
        kentry: 0,
        karg: 0,
        kstack_heap: false,
        tsem: 0,
    };

    pub fn is_system(&self) -> bool {
        self.flag & P_SYSTEM != 0
    }

    /// Буква состояния для ps(1).
    pub fn stat_char(&self) -> char {
        match self.stat {
            Stat::Free => '-',
            Stat::Idl => 'I',
            Stat::Run => 'R',
            Stat::Sleep => 'S',
            Stat::Stop => 'T',
            Stat::Zomb => 'Z',
        }
    }
}

/// Всё состояние ядра. Доступ — через [`super::with_kernel`].
pub struct Kernel {
    pub procs: [Proc; MAXPROC],
    /// Индекс текущего процесса в `procs` (`curproc`).
    pub curproc: usize,
    pub runq: RunQ,
    pub ticks: u64,
    pub need_resched: bool,
    pub quantum: u32,
    pub quantum_left: u32,
    pub lastpid: u16,
    pub nswitch: u32,
    pub loadav: [u32; 3],
    pub hostname: StrBuf<32>,
    pub slots: [Slot; NSLOTS],
    pub ustack_used: [bool; NUSTACK],
    pub rctl: Rctl,
    pub nforks: u32,
    pub stack_overflows: u32,
}

/// Канал сна «ждём конкретный процесс» (как `&p` в BSD).
pub const fn chan_proc(idx: usize) -> usize {
    0x1000 + idx
}
pub const CHAN_TTYIN: usize = 1;
pub const CHAN_LBOLT: usize = 2;
pub const CHAN_PAUSE: usize = 3;

pub const PID_MAX: u16 = 30000;

impl Kernel {
    pub const fn new() -> Self {
        Self {
            procs: [Proc::EMPTY; MAXPROC],
            curproc: 0,
            runq: RunQ::new(),
            ticks: 0,
            need_resched: false,
            quantum: QUANTUM_DEFAULT,
            quantum_left: QUANTUM_DEFAULT,
            lastpid: 0,
            nswitch: 0,
            loadav: [0; 3],
            hostname: StrBuf::new(),
            slots: [Slot::EMPTY; NSLOTS],
            ustack_used: [false; NUSTACK],
            rctl: Rctl::DEFAULT,
            nforks: 0,
            stack_overflows: 0,
        }
    }

    pub fn cur(&self) -> &Proc {
        &self.procs[self.curproc]
    }

    pub fn pfind(&self, pid: u16) -> Option<usize> {
        self.procs.iter().position(|p| p.stat != Stat::Free && p.pid == pid)
    }

    pub fn nprocs(&self) -> usize {
        self.procs.iter().filter(|p| p.stat != Stat::Free).count()
    }

    pub fn nprocs_uid(&self, uid: u16) -> usize {
        self.procs.iter().filter(|p| p.stat != Stat::Free && !p.is_system() && p.uid == uid).count()
    }

    /// Следующий свободный PID (как `fork_findpid`: по кругу, без повторов живых).
    pub fn alloc_pid(&mut self) -> u16 {
        loop {
            self.lastpid = if self.lastpid >= PID_MAX { 10 } else { self.lastpid + 1 };
            let pid = self.lastpid;
            if self.pfind(pid).is_none() {
                return pid;
            }
        }
    }

    pub fn uptime_ms(&self) -> u64 {
        self.ticks * 1000 / HZ as u64
    }
}
