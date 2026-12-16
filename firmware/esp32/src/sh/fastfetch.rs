//! fastfetch(1) — сводка о системе рядом с логотипом (порт идеи
//! fastfetch/neofetch под MultiDat: те же поля, данные — из ядра).

use mdat_lang::tr;
use crate::kern::param::*;
use crate::kern::{kern_prot, kern_sysctl, kern_time, net, subr_heap, tmpfs, with_kernel};
use crate::printf;
use alloc::string::String;
use alloc::vec::Vec;

const C1: &str = "\x1b[1;36m";
const C2: &str = "\x1b[1;32m";
const R: &str = "\x1b[0m";

/// Логотип: микросхема с выводами и буквами MD.
const LOGO: [&str; 13] = [
    "     ║ ║ ║ ║ ║ ║ ║     ",
    "   ╔═╩═╩═╩═╩═╩═╩═╩═╗   ",
    " ══╣               ╠══ ",
    " ══╣  ╔╗╔╗  ╔══╗   ╠══ ",
    " ══╣  ║╚╝║  ║  ╚╗  ╠══ ",
    " ══╣  ║  ║  ║   ║  ╠══ ",
    " ══╣  ║  ║  ║  ╔╝  ╠══ ",
    " ══╣  ╝  ╚  ╚══╝   ╠══ ",
    " ══╣  ◉ MultiDat   ╠══ ",
    "   ╚═╦═╦═╦═╦═╦═╦═╦═╝   ",
    "     ║ ║ ║ ║ ║ ║ ║     ",
    "                       ",
    "                       ",
];

fn kb(b: usize) -> String {
    if b >= 1024 * 1024 {
        tr!(alloc::format, "{}.{} MiB", "{}.{} МБ", b / (1024 * 1024), b % (1024 * 1024) * 10 / (1024 * 1024))
    } else {
        tr!(alloc::format, "{} KiB", "{} КБ", b.div_ceil(1024))
    }
}

pub fn fastfetch() {
    let uid = kern_prot::curuid();
    let user = kern_prot::user_name(uid);
    let host = kern_sysctl::sysctl_get("kern.hostname").map(|v| String::from(v.as_str())).unwrap_or_default();
    let (ticks, nprocs, la) = with_kernel(|k| (k.ticks, k.nprocs(), k.loadav[0]));
    let secs = ticks / HZ as u64;
    let rev = esp_hal::efuse::chip_revision();
    let cores = esp_hal::efuse::core_count();
    let mac = esp_hal::efuse::base_mac_address();
    let h = subr_heap::stats();
    let (tu, tt, tn) = tmpfs::usage();
    let kfree = net::kmem_free();
    let ns = net::status();

    let mut info: Vec<String> = Vec::new();
    let title = alloc::format!("{}{}{}@{}{}{}", C1, user, R, C1, host, R);
    info.push(title);
    info.push(String::from("-".repeat(user.len() + host.len() + 1)));
    let kv = |k: &str, v: String| alloc::format!("{}{}{}: {}", C1, k, R, v);
    info.push(kv(tr!("OS", "ОС"), alloc::format!("{} {} xtensa", OSTYPE, OSRELEASE)));
    info.push(kv(tr!("Host", "Хост"), tr!(alloc::format, "ESP32-D0WD rev v{}.{} ({} cores, MAC {})", "ESP32-D0WD rev v{}.{} ({} ядра, MAC {})", rev.major, rev.minor, cores, mac)));
    info.push(kv(tr!("Kernel", "Ядро"), alloc::format!("{} {} (sched_4bsd, hz={})", OSTYPE, OSRELEASE, HZ)));
    let up = if secs >= 3600 {
        tr!(alloc::format, "{} h {} min", "{} ч {} мин", secs / 3600, secs / 60 % 60)
    } else if secs >= 60 {
        tr!(alloc::format, "{} min {} s", "{} мин {} с", secs / 60, secs % 60)
    } else {
        tr!(alloc::format, "{} s", "{} с", secs)
    };
    info.push(kv(tr!("Uptime", "Время работы"), up));
    info.push(kv(tr!("Processes", "Процессы"), tr!(alloc::format, "{} of {} (load {}.{:02})", "{} из {} (load {}.{:02})", nprocs, MAXPROC, la / FSCALE, la % FSCALE * 100 / FSCALE)));
    info.push(kv(tr!("Shell", "Оболочка"), tr!(alloc::format, "sh (built-in, pid {})", "sh (встроенная, pid {})", with_kernel(|k| k.cur().pid))));
    info.push(kv(tr!("Terminal", "Терминал"), String::from(if crate::kern::tty::remote() { "SSH" } else { "tty0 (UART0 115200)" })));
    info.push(kv(tr!("CPU", "ЦП"), tr!(alloc::format, "Xtensa LX6 @ {} MHz", "Xtensa LX6 @ {} МГц", CPU_HZ / 1_000_000)));
    info.push(kv(tr!("Memory", "Память"), tr!(alloc::format, "heap {} / {} · kmem {} free of {}", "куча {} / {} · kmem свободно {} из {}", kb(h.used), kb(HEAP_SIZE), kb(kfree), kb(KMEM_SIZE))));
    info.push(kv(tr!("Disk (/)", "Диск (/)"), tr!(alloc::format, "tmpfs {} / {} ({} files) + romfs", "tmpfs {} / {} ({} файлов) + romfs", kb(tu), kb(tt), tn)));
    info.push(kv("Flash", String::from(tr!("4 MiB (SPI)", "4 МБ (SPI)"))));
    let wifi = match (ns.connected, ns.ip) {
        (true, Some((ip, p))) => tr!(alloc::format, "{} — {}.{}.{}.{}/{} ({} dBm)", "{} — {}.{}.{}.{}/{} ({} дБм)", ns.ssid, ip[0], ip[1], ip[2], ip[3], p, ns.rssi),
        (true, None) => tr!(alloc::format, "{} (waiting for DHCP)", "{} (ждём DHCP)", ns.ssid),
        _ if ns.radio => String::from(tr!("radio on, disconnected", "радио включено, не подключено")),
        _ => String::from(tr!("off (wli wifi scan)", "выключен (wli wifi scan)")),
    };
    info.push(kv("Wi-Fi", wifi));
    if let Some(t) = kern_time::time_secs() {
        let (y, mo, d, hh, mi, _) = kern_time::civil(t);
        info.push(kv(tr!("Date", "Дата"), alloc::format!("{:02}.{:02}.{} {:02}:{:02}", d, mo, y, hh, mi)));
    }
    info.push(kv(tr!("Locale", "Локаль"), String::from(tr!("en_US.UTF-8", "ru_RU.UTF-8"))));
    info.push(String::new());
    let mut blocks = String::new();
    for c in 0..8 {
        blocks.push_str(&alloc::format!("\x1b[4{}m   ", c));
    }
    blocks.push_str(R);
    info.push(blocks);

    let rows = LOGO.len().max(info.len());
    for i in 0..rows {
        let logo = LOGO.get(i).copied().unwrap_or("                       ");
        let col = if i >= 2 && i <= 8 { C2 } else { C1 };
        printf!("{}{}{}  {}\n", col, logo, R, info.get(i).map(|s| s.as_str()).unwrap_or(""));
    }
}
