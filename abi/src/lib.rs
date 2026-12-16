//! ABI MultiDat: общий для ядра и пользовательских программ.
//!
//! Программа получает адрес [`SysTable`] в первом аргументе точки входа
//! `_start` и вызывает ядро через неё (аналог `sysent[]` в BSD, только
//! вызов идёт напрямую через указатель, без trap-инструкции).

#![no_std]

/// Увеличивается при несовместимых изменениях таблицы.
pub const ABI_VERSION: u32 = 1;

/// Таблица системных вызовов. Порядок полей — часть ABI: новые только в конец.
#[repr(C)]
pub struct SysTable {
    pub abi_version: u32,
    /// write(2): fd 1/2 — консоль. Возвращает число байт или -errno.
    pub write: extern "C" fn(fd: i32, buf: *const u8, len: usize) -> isize,
    /// read(2): fd 0 — строка с консоли (канонический режим). -errno при ошибке.
    pub read: extern "C" fn(fd: i32, buf: *mut u8, len: usize) -> isize,
    /// _exit(2).
    pub exit: extern "C" fn(status: i32) -> !,
    pub getpid: extern "C" fn() -> i32,
    pub getppid: extern "C" fn() -> i32,
    /// Сон на `ms` миллисекунд (tsleep с таймаутом). 0 или -EINTR.
    pub msleep: extern "C" fn(ms: u32) -> i32,
    pub sched_yield: extern "C" fn(),
    /// Время с загрузки, мс.
    pub uptime_ms: extern "C" fn() -> u64,
    /// sysctlbyname(3) в текстовом виде: имя → значение строкой. Длина или -errno.
    pub sysctl: extern "C" fn(name: *const u8, name_len: usize, out: *mut u8, out_len: usize) -> isize,
    /// kill(2).
    pub kill: extern "C" fn(pid: i32, sig: i32) -> i32,
}

/// Точка входа программы: `_start(sys, args, args_len) -> код выхода`.
pub type Entry = extern "C" fn(sys: &'static SysTable, args: *const u8, args_len: usize) -> i32;

/// Номера сигналов — как в FreeBSD/NetBSD.
pub mod sig {
    pub const SIGHUP: i32 = 1;
    pub const SIGINT: i32 = 2;
    pub const SIGQUIT: i32 = 3;
    pub const SIGABRT: i32 = 6;
    pub const SIGKILL: i32 = 9;
    pub const SIGSEGV: i32 = 11;
    pub const SIGTERM: i32 = 15;
    pub const SIGSTOP: i32 = 17;
    pub const SIGCONT: i32 = 19;
    pub const SIGXCPU: i32 = 24;
    pub const NSIG: i32 = 32;
}

/// Коды ошибок — как в FreeBSD `<sys/errno.h>`.
pub mod errno {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const ESRCH: i32 = 3;
    pub const EINTR: i32 = 4;
    pub const EIO: i32 = 5;
    pub const E2BIG: i32 = 7;
    pub const EBADF: i32 = 9;
    pub const ECHILD: i32 = 10;
    pub const EAGAIN: i32 = 35;
    pub const ENOMEM: i32 = 12;
    pub const EBUSY: i32 = 16;
    pub const EINVAL: i32 = 22;
    pub const ENOSPC: i32 = 28;
    pub const EWOULDBLOCK: i32 = EAGAIN;
    pub const ENOTDIR: i32 = 20;
    pub const ENOEXEC: i32 = 8;
    pub const EPROCLIM: i32 = 67;
    pub const EACCES: i32 = 13;
    pub const EMFILE: i32 = 24;
    pub const EPIPE: i32 = 32;
    pub const EADDRINUSE: i32 = 48;
    pub const ENETDOWN: i32 = 50;
    pub const ENETUNREACH: i32 = 51;
    pub const ENOBUFS: i32 = 55;
    pub const ETIMEDOUT: i32 = 60;
    pub const ECONNREFUSED: i32 = 61;
    pub const EEXIST: i32 = 17;
}
