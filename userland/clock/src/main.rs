//! clock — показывает время с загрузки раз в `N` мс (по умолчанию 1000),
//! засыпая через tsleep. Прерывается ^C (SIGINT).

#![no_std]
#![no_main]

use mdat_rt::println;

mdat_rt::entry!(main);

fn main(args: &str) -> i32 {
    let period: u32 = args.trim().parse().unwrap_or(1000);
    let ru = mdat_rt::sysctl("kern.language", &mut [0; 8]) == Ok("ru");
    let mut n = 0u32;
    loop {
        let t = mdat_rt::uptime_ms();
        if ru { println!("[{}] tick {} — uptime {}.{:03} с", mdat_rt::getpid(), n, t / 1000, t % 1000) } else { println!("[{}] tick {} — uptime {}.{:03} s", mdat_rt::getpid(), n, t / 1000, t % 1000) };
        n += 1;
        if mdat_rt::sleep_ms(period).is_err() {
            return 0;
        }
    }
}
