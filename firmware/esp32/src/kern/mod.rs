//! Машинно-независимое ядро (`sys/kern` в BSD) и machdep для Xtensa.

pub mod param;
pub mod subr_prf;
pub mod tty;
pub mod proc;
pub mod sched_4bsd;
pub mod kern_synch;
pub mod kern_clock;
pub mod kern_sig;
pub mod kern_exit;
pub mod kern_exec;
pub mod kern_sysctl;
pub mod kern_resource;
pub mod sys_generic;
pub mod subr_heap;
pub mod tmpfs;
pub mod rcc_rt;
pub mod rcc_drv;
pub mod machdep;
pub mod gpio;
pub mod kern_kthread;
pub mod net;
pub mod sshd;
pub mod kern_environment;
pub mod kern_prot;
pub mod kern_time;
pub mod romfs;
pub mod init_main;

use core::cell::RefCell;
use critical_section::Mutex;

pub use proc::Kernel;

static KERNEL: Mutex<RefCell<Kernel>> = Mutex::new(RefCell::new(Kernel::new()));

/// Доступ к состоянию ядра под критической секцией (аналог `Giant` в ранних
/// FreeBSD: одноядерная система, один большой замок = запрет прерываний).
/// Вложенный вызов — ошибка ядра.
#[inline]
pub fn with_kernel<R>(f: impl FnOnce(&mut Kernel) -> R) -> R {
    critical_section::with(|cs| f(&mut KERNEL.borrow_ref_mut(cs)))
}
