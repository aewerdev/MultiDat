//! wli(8) — WireLess Interface: управление Wi-Fi (и, в будущем, Bluetooth).
//!
//! ```text
//! wli                              сводка (как ifconfig wlan0)
//! wli wifi on                      включить радио
//! wli wifi scan                    сети вокруг
//! wli wifi connect "Сеть" --pwd    подключиться; пароль спросит без эха
//! wli wifi connect "Сеть" --pwd=…  пароль в строке (для скриптов)
//! wli wifi connect "Сеть"          открытая сеть
//! wli wifi disconnect
//! ```
//! Также `ping хост [-c N]` и `host имя`.

use mdat_lang::tr;
use super::strerror;
use crate::kern::net::{self, Req, Resp};
use crate::kern::kern_environment as kenv;
use crate::kern::tty;
use crate::printf;
use alloc::string::String;
use mdat_abi::errno::*;

pub fn wli(args: &[&str]) {
    match args {
        [] | ["status"] | ["wifi"] | ["wifi", "status"] => status(),
        ["wifi", "on" | "connect" | "disconnect" | "off" | "forget", ..] if !super::users::need_root("wli") => {}
        ["wifi", "on"] => simple(Req::On, tr!("radio on", "радио включено")),
        ["wifi", "scan"] => scan(),
        ["wifi", "connect", ssid, rest @ ..] => connect(ssid, rest),
        ["wifi", "disconnect"] | ["wifi", "off"] => simple(Req::Disconnect, tr!("disconnected", "отключено")),
        ["wifi", "forget"] => forget(),
        ["bt", ..] | ["bluetooth", ..] => tr!(printf,
            "wli: Bluetooth needs 64 KiB of DRAM on ESP32.\n     The kernel and Wi-Fi use this memory. Bluetooth requires a separate build.\n",
            "wli: Bluetooth пока недоступен: стеку BT на ESP32 нужно 64 КБ DRAM,\n\
             \x20    а они заняты ядром и Wi-Fi. Будет отдельной сборкой прошивки.\n"
        ),
        ["help" | "-h" | "--help", ..] => usage(),
        _ => usage(),
    }
}

fn usage() {
    tr!(printf,
        "usage: wli [status]\n       wli wifi on | scan | disconnect | forget\n       wli wifi connect \"SSID\" [--pwd | --pwd=PASSWORD]\n       wli bt … (unavailable)\n",
        "usage: wli [status]\n\
         \x20      wli wifi on | scan | disconnect\n\
         \x20      wli wifi connect \"сеть\" [--pwd | --pwd=пароль]\n\
         \x20      wli bt …            (пока нет)\n"
    );
}

fn simple(r: Req, ok: &str) {
    match net::request(r) {
        Ok(Resp::Ok) => printf!("wli: {}\n", ok),
        Ok(Resp::Err(e)) => printf!("wli: {}\n", e),
        Ok(_) => {}
        Err(e) => printf!("wli: {}\n", strerror(e)),
    }
}

fn bars(rssi: i32) -> &'static str {
    match rssi {
        r if r >= -55 => "▂▄▆█",
        r if r >= -67 => "▂▄▆_",
        r if r >= -78 => "▂▄__",
        _ => "▂___",
    }
}

fn scan() {
    tr!(printf, "wli: scanning…\n", "wli: сканирую…\n");
    match net::request(Req::Scan) {
        Ok(Resp::Scan(list)) => {
            tr!(printf, "  RSSI      CH   SECURITY   SSID\n", "  RSSI      КАН  ЗАЩИТА     SSID\n");
            for e in &list {
                let ssid = if e.ssid.is_empty() { tr!("(hidden)", "(скрытая)") } else { e.ssid.as_str() };
                printf!("  {:4} {}  {:3}  {:9}  {}\n", e.rssi, bars(e.rssi as i32), e.channel, e.auth, ssid);
            }
            tr!(printf, "{} networks\n", "{} сетей\n", list.len());
        }
        Ok(Resp::Err(e)) => printf!("wli: {}\n", e),
        Ok(_) => {}
        Err(e) => printf!("wli: {}\n", strerror(e)),
    }
}

/// Прочитать секрет без эха (как пароль в sudo/passwd).
pub fn read_secret(prompt: &str, out: &mut [u8]) -> Option<usize> {
    printf!("{}", prompt);
    tty::with_tty(|t| t.echo = false);
    let r = tty::ttread(out, 0);
    tty::with_tty(|t| t.echo = true);
    printf!("\n");
    match r {
        Ok(Some(n)) => Some(n),
        _ => {
            crate::kern::with_kernel(|k| {
                let i = k.curproc;
                k.procs[i].siglist = 0;
            });
            None
        }
    }
}

fn connect(ssid: &str, rest: &[&str]) {
    if ssid.is_empty() || ssid.len() > 32 {
        return tr!(printf, "wli: SSID must be 1 to 32 bytes long\n", "wli: SSID — от 1 до 32 байт\n");
    }
    let mut pwd = String::new();
    match rest {
        [] => {}
        ["--pwd" | "-p"] => {
            let mut buf = [0u8; 64];
            let prompt = tr!(alloc::format, "Wi-Fi password for '{}': ", "Пароль Wi-Fi для «{}»: ", ssid);
            let Some(n) = read_secret(&prompt, &mut buf) else { return tr!(printf, "wli: cancelled\n", "wli: отменено\n") };
            pwd.push_str(core::str::from_utf8(&buf[..n]).unwrap_or(""));
            buf.fill(0);
        }
        [p] if p.starts_with("--pwd=") => pwd.push_str(&p[6..]),
        _ => return usage(),
    }
    if !pwd.is_empty() && !(8..=63).contains(&pwd.len()) {
        return tr!(printf, "wli: WPA2 password must be 8 to 63 characters long\n", "wli: пароль WPA2 — от 8 до 63 символов\n");
    }
    tr!(printf, "wli: connecting to '{}'…\n", "wli: подключаюсь к «{}»…\n", ssid);
    let r = net::request(Req::Connect(String::from(ssid), pwd.clone()));
    match r {
        Ok(Resp::Ok) => {
            // Запомнить сеть во flash: при загрузке подключимся сами.
            let saved = kenv::setenv("wifi.ssid", Some(ssid)).and_then(|_| kenv::setenv("wifi.psk", Some(&pwd)));
            match saved {
                Ok(()) => tr!(printf,
                    "wli: network saved for automatic connection at boot. Run wli wifi forget to remove it.\n",
                    "wli: сеть сохранена, при загрузке подключусь сам (wli wifi forget — забыть)\n"),
                Err(e) => tr!(printf, "wli: could not save network: {}\n", "wli: не удалось сохранить сеть: {}\n", strerror(e)),
            }
            // Ждём адрес от DHCP (до 10 с).
            for _ in 0..100 {
                if net::status().ip.is_some() {
                    break;
                }
                if crate::kern::kern_synch::pause_ms(100, true) != 0 {
                    break;
                }
            }
            status();
        }
        Ok(Resp::Err(e)) => printf!("wli: {}\n", e),
        Ok(_) => {}
        Err(e) => printf!("wli: {}\n", strerror(e)),
    }
}

fn forget() {
    let r = kenv::setenv("wifi.ssid", None).and_then(|_| kenv::setenv("wifi.psk", None));
    match r {
        Ok(()) => tr!(printf, "wli: saved network removed\n", "wli: сохранённая сеть забыта\n"),
        Err(e) => printf!("wli: {}\n", strerror(e)),
    }
}

pub fn ip4(a: [u8; 4]) -> alloc::string::String {
    alloc::format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3])
}

fn status() {
    let s = net::status();
    let m = s.mac;
    tr!(printf,
        "wlan0: radio {}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n",
        "wlan0: радио {}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n",
        if s.radio { tr!("on", "вкл") } else { tr!("off", "выкл") },
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5]
    );
    if !s.radio {
        return tr!(printf,
            "\twli wifi on — enable radio, wli wifi scan — find networks\n",
            "\twli wifi on — включить, wli wifi scan — найти сети\n");
    }
    if s.connected {
        tr!(printf, "\tssid '{}' channel {} signal {} dBm {}\n", "\tssid «{}» канал {} сигнал {} дБм {}\n", s.ssid, s.channel, s.rssi, bars(s.rssi));
    } else {
        tr!(printf, "\tdisconnected\n", "\tне подключено\n");
    }
    match s.ip {
        Some((ip, pfx)) => printf!("\tinet {}/{}\n", ip4(ip), pfx),
        None if s.connected => tr!(printf, "\tinet — (waiting for DHCP)\n", "\tinet — (ждём DHCP)\n"),
        None => {}
    }
    if let Some(g) = s.gw {
        printf!("\tgateway {}\n", ip4(g));
    }
    if let Some(d) = s.dns {
        printf!("\tdns {}\n", ip4(d));
    }
    tr!(printf, "\tkmem: {} B free\n", "\tkmem: свободно {} Б\n", net::kmem_free());
}

pub fn host(args: &[&str]) {
    let Some(name) = args.first() else { return tr!(printf, "usage: host NAME\n", "usage: host имя\n") };
    match net::resolve(name) {
        Ok(ip) => printf!("{} has address {}\n", name, ip4(ip)),
        Err(e) => printf!("host: {}: {}\n", name, strerror(e)),
    }
}

pub fn ping(args: &[&str]) {
    let mut count = 4u32;
    let mut target = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-c" if i + 1 < args.len() => {
                count = args[i + 1].parse().unwrap_or(4);
                i += 1;
            }
            a => target = Some(a),
        }
        i += 1;
    }
    let Some(t) = target else { return tr!(printf, "usage: ping HOST [-c N]\n", "usage: ping хост [-c N]\n") };
    let ip = match net::resolve(t) {
        Ok(ip) => ip,
        Err(e) => return printf!("ping: {}: {}\n", t, strerror(e)),
    };
    tr!(printf, "PING {} ({}): 13 data bytes\n", "PING {} ({}): 13 байт данных\n", t, ip4(ip));
    let (mut ok, mut sum, mut min, mut max) = (0u32, 0u64, u32::MAX, 0u32);
    let mut sent = 0;
    for seq in 0..count {
        sent += 1;
        match net::ping(ip, seq as u16, 2000) {
            Ok(us) => {
                ok += 1;
                sum += us as u64;
                min = min.min(us);
                max = max.max(us);
                tr!(printf, "from {}: icmp_seq={} time={}.{:03} ms\n", "от {}: icmp_seq={} время={}.{:03} мс\n", ip4(ip), seq, us / 1000, us % 1000);
            }
            Err(EINTR) => break,
            Err(e) => printf!("icmp_seq={}: {}\n", seq, strerror(e)),
        }
        if seq + 1 < count && crate::kern::kern_synch::pause_ms(1000, true) != 0 {
            break;
        }
    }
    tr!(printf,
        "--- {} ping statistics ---\n{} packets transmitted, {} received",
        "--- {} ping ---\n{} отправлено, {} получено", t, sent, ok);
    if ok > 0 {
        let avg = (sum / ok as u64) as u32;
        tr!(printf, ", min/avg/max = {}.{:03}/{}.{:03}/{}.{:03} ms", ", min/avg/max = {}.{:03}/{}.{:03}/{}.{:03} мс", min / 1000, min % 1000, avg / 1000, avg % 1000, max / 1000, max % 1000);
    }
    printf!("\n");
}
