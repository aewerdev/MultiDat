//! hello — первая программа MultiDat: собрана на Mac в машинный код Xtensa,
//! установлена в слот по USB-Serial и запущена ядром как процесс.

#![no_std]
#![no_main]

use mdat_rt::println;

mdat_rt::entry!(main);

fn main(args: &str) -> i32 {
    let mut buf = [0u8; 64];
    let os = mdat_rt::sysctl("kern.version", &mut buf).unwrap_or("?");
    println!("Привет из пользовательского процесса!");
    println!("  pid={} ppid={} uptime={} мс", mdat_rt::getpid(), mdat_rt::getppid(), mdat_rt::uptime_ms());
    println!("  ядро: {}", os);
    if !args.is_empty() {
        println!("  аргументы: «{}»", args);
    }
    // Простая проверка .data/.bss и рекурсии на своём стеке.
    println!("  fib(20) = {}", fib(20));
    0
}

static mut CALLS: u32 = 0;

fn fib(n: u32) -> u32 {
    unsafe { CALLS += 1 };
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}
