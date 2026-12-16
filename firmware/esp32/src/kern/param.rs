//! Параметры ядра (`sys/param.h`, `kern/subr_param.c`).

/// Частота системного таймера (`hz`). Тик — 5 мс.
pub const HZ: u32 = 200;
/// Частота ЦП после `CpuClock::max()`.
pub const CPU_HZ: u32 = 240_000_000;
/// Квант планировщика: hz/10, как `sched_quantum` в 4BSD.
pub const QUANTUM_DEFAULT: u32 = HZ / 10;

/// Жёсткий предел процессов (`kern.maxproc`): proc0 (idle), init, sh,
/// потоки ядра (сеть, радио) + пользовательские.
pub const MAXPROC: usize = 14;
/// Пул стеков для пользовательских процессов.
pub const NUSTACK: usize = 6;
pub const USTACK_SIZE: usize = 6144;
pub const SH_STACK_SIZE: usize = 8192;
pub const INIT_STACK_SIZE: usize = 2048;
/// Маркер на дне стека: его порча = переполнение стека.
pub const STACK_CANARY: u32 = 0xDEAD_BEEF;

/// Слоты для программ: код в IRAM, данные в DRAM.
pub const NSLOTS: usize = 4;
pub const SLOT_TEXT: usize = 16 * 1024;
pub const SLOT_DATA: usize = 8 * 1024;

/// Куча пользовательских процессов (string/vector программ RCC).
pub const HEAP_SIZE: usize = 32 * 1024;
/// Лимит кучи на процесс по умолчанию (`rctl … memoryuse`).
pub const HEAP_PER_PROC: u32 = 24 * 1024;
/// tmpfs: файлы в RAM (исходники для rcc).
pub const TMPFS_SIZE: usize = 12 * 1024;
pub const TMPFS_NFILES: usize = 16;
/// Куча ядра (esp-alloc) в области dram2 (её освобождает загрузчик ESP-IDF).
pub const KMEM_SIZE: usize = 84 * 1024;
/// Стек процесса-компилятора rcc.
pub const RCC_STACK_SIZE: usize = 12 * 1024;

/// Приоритеты: 0 — лучший, 63 — худший (как в 4.4BSD до 256-уровневой схемы).
pub const NQS: usize = 16;
pub const RQ_PPQ: u8 = 4;
pub const PRI_MAX: u8 = 63;
pub const PRI_INIT: u8 = 4;
pub const PRI_SH: u8 = 8;
/// База пользовательского приоритета (`PUSER`).
pub const PUSER: u8 = 32;
pub const NICE_MIN: i8 = -20;
pub const NICE_MAX: i8 = 20;
/// Потолок p_estcpu (`ESTCPULIM`).
pub const ESTCPULIM: u32 = 4 * (PRI_MAX - PUSER) as u32 + 3;

/// Фиксированная точка для loadavg (`FSHIFT`/`FSCALE`).
pub const FSHIFT: u32 = 11;
pub const FSCALE: u32 = 1 << FSHIFT;
/// exp(-1/12), exp(-1/60), exp(-1/180) — выборка каждые 5 с (как в kern_synch.c).
pub const CEXP: [u32; 3] = [1884, 2014, 2037];
/// exp(-1/20) — затухание %CPU (`ccpu`).
pub const CCPU: u32 = 1948;

pub const OSTYPE: &str = "MultiDat";
pub const OSRELEASE: &str = env!("CARGO_PKG_VERSION");
pub const MAXCOMLEN: usize = 15;
pub const MAXARGS: usize = 96;
