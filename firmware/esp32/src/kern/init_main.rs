//! Загрузка ядра (`kern/init_main.c`): `mi_startup` выполняет SYSINIT-шаги в
//! порядке подсистем, затем proc0 становится idle-процессом («swapper»).

use super::param::*;
use super::proc::{Stat, P_SYSTEM};
use super::{kern_exit, kern_synch, machdep, tty, with_kernel};
use core::fmt::Write;
use esp_hal::uart::{Config as UartConfig, Uart};

/// Подсистемы (`enum sysinit_sub_id`, по возрастанию порядка).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u32)]
enum SiSub {
    Copyright = 0x0080_0001,
    Vm = 0x0100_0000,
    Proc0 = 0x0200_0000,
    KthreadInit = 0x0E00_0000,
    KthreadSh = 0x0E40_0000,
    /// Последний шаг: запуск часов и планировщика (`SI_SUB_RUN_SCHEDULER`).
    RunScheduler = 0x0FFF_FFFF,
}

struct SysInit {
    sub: SiSub,
    name: &'static str,
    func: fn(),
}

static SYSINITS: &[SysInit] = &[
    // Порядок в массиве не важен — mi_startup сортирует, как в BSD.
    SysInit { sub: SiSub::RunScheduler, name: "scheduler", func: run_scheduler },
    SysInit { sub: SiSub::KthreadSh, name: "sh", func: start_sh },
    SysInit { sub: SiSub::Proc0, name: "proc0", func: proc0_init },
    SysInit { sub: SiSub::Copyright, name: "copyright", func: print_caddr },
    SysInit { sub: SiSub::KthreadInit, name: "init", func: start_init },
    SysInit { sub: SiSub::Vm, name: "vm", func: vm_init },
];

#[repr(C, align(16))]
struct KStack<const N: usize>([u8; N]);
static mut SH_STACK: KStack<SH_STACK_SIZE> = KStack([0; SH_STACK_SIZE]);
static mut INIT_STACK: KStack<INIT_STACK_SIZE> = KStack([0; INIT_STACK_SIZE]);

fn print_caddr() {
    crate::kprintf!(
        "Copyright (c) 2026 MultiDat contributors. BSD-3-Clause.\n\
         Архитектура по мотивам 4.4BSD, FreeBSD и NetBSD.\n\
         {} {} ({}): ESP32 Xtensa LX6 @ {} МГц, hz={}\n",
        OSTYPE,
        OSRELEASE,
        env!("CARGO_PKG_NAME"),
        CPU_HZ / 1_000_000,
        HZ
    );
}

fn vm_init() {
    crate::kprintf!(
        "vm: {} слота × ({} КБ IRAM код + {} КБ DRAM данные), стеки {}×{} КБ\n",
        NSLOTS,
        SLOT_TEXT / 1024,
        SLOT_DATA / 1024,
        NUSTACK,
        USTACK_SIZE / 1024
    );
    for n in 0..NSLOTS {
        crate::kprintf!(
            "slot{}: text=0x{:08x} data=0x{:08x}\n",
            n,
            super::kern_exec::slot_text_base(n),
            super::kern_exec::slot_data_base(n)
        );
    }
}

fn proc0_init() {
    with_kernel(|k| {
        let p = &mut k.procs[0];
        p.stat = Stat::Run;
        p.pid = 0;
        p.flag = P_SYSTEM;
        p.pri = PRI_MAX;
        p.usrpri = PRI_MAX;
        let _ = p.comm.write_str("idle");
        k.curproc = 0;
        let _ = k.hostname.write_str("multidat");
    });
}

fn run_scheduler() {
    crate::kprintf!("Загрузка завершена: init (pid 1), sh (pid 2); запуск планировщика.\n");
    machdep::cpu_initclocks();
}

fn start_init() {
    let stack = ((&raw mut INIT_STACK) as usize, INIT_STACK_SIZE);
    let r = with_kernel(|k| k.kproc_create("init", init_main, stack, PRI_INIT, 1));
    if let Err(e) = r {
        panic!("не удалось запустить init: errno {}", e);
    }
}

fn start_sh() {
    let stack = ((&raw mut SH_STACK) as usize, SH_STACK_SIZE);
    let r = with_kernel(|k| {
        let pid = k.kproc_create("sh", crate::sh::sh_main, stack, PRI_SH, 2)?;
        let idx = k.pfind(pid).unwrap();
        k.procs[idx].ppid = 1;
        k.lastpid = 2;
        Ok::<_, i32>(pid)
    });
    if let Err(e) = r {
        panic!("не удалось запустить sh: errno {}", e);
    }
}

/// init(8): родитель сирот. Собирает зомби и спит.
extern "C" fn init_main(_: u32) -> ! {
    loop {
        match kern_exit::wait(-1, false) {
            Ok(_) => {}
            Err(_) => {
                // Потомков нет — спим до следующей секунды.
                kern_synch::tsleep(super::proc::CHAN_LBOLT, "lbolt", false, 0);
            }
        }
    }
}

/// `mi_startup`: точка входа машинно-независимой части.
pub fn mi_startup(peripherals: esp_hal::peripherals::Peripherals) -> ! {
    let uart = Uart::new(peripherals.UART0, UartConfig::default())
        .expect("UART0")
        .with_rx(peripherals.GPIO3)
        .with_tx(peripherals.GPIO1);
    let (rx, tx) = uart.split();
    tty::tty_attach(rx, tx);
    crate::printf!("\n\n");

    let mut order: [usize; 8] = [0; 8];
    let n = SYSINITS.len();
    for (i, o) in order.iter_mut().enumerate().take(n) {
        *o = i;
    }
    order[..n].sort_unstable_by_key(|&i| SYSINITS[i].sub);
    for &i in &order[..n] {
        let si = &SYSINITS[i];
        let _ = si.name;
        (si.func)();
    }

    // proc0 — idle: спим до прерывания; таймер переключит на готовых.
    loop {
        machdep::cpu_idle();
    }
}
