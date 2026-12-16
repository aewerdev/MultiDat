//! sh — системная оболочка ядра (pid 2).
//!
//! Пока нет файловой системы и загрузки ELF с флеша, sh живёт в ядре как
//! системный процесс (P_SYSTEM) и умеет встроенные команды в духе FreeBSD:
//! ps, kill, sysctl, uptime, dmesg, rctl, renice, vmstat… Программы из слотов
//! запускаются по имени, как из $PATH, или `exec N`. Строки `load`/`T`/`D`/`E` —
//! протокол установки программ с хоста (`mdat run`).

use mdat_lang::tr;
use crate::kern::kern_exec::{self, LoadInfo, SlotState};
use crate::kern::kern_sig::{signame, signum};
use crate::kern::param::*;
use crate::kern::proc::Stat;
use crate::kern::subr_prf::msgbuf_read;
use crate::kern::rcc_drv::{self, JobResult};
use crate::kern::{kern_exit, kern_sysctl, machdep, subr_heap, tmpfs, tty, with_kernel};
use crate::printf;
use mdat_abi::errno::*;

mod users;
mod vi;
mod fastfetch;
mod wli;

pub const MAXWORDS: usize = 16;

pub fn strerror(e: i32) -> &'static str {
    match e {
        EPERM => "Operation not permitted",
        ENOENT => "No such file or directory",
        ESRCH => "No such process",
        EINTR => "Interrupted system call",
        EIO => "Input/output error (CRC)",
        E2BIG => tr!("Argument list too long or image too large", "Argument list too long / слишком большой образ"),
        ENOEXEC => "Exec format error",
        ECHILD => "No child processes",
        ENOMEM => tr!("Cannot allocate memory (no free stack)", "Cannot allocate memory (нет свободного стека)"),
        ENOSPC => tr!("No space left on device (tmpfs full)", "No space left on device (tmpfs полна)"),
        EBUSY => "Device busy",
        EINVAL => "Invalid argument",
        EAGAIN => "Resource temporarily unavailable (kern.maxproc)",
        EPROCLIM => "Too many processes (maxprocperuid)",
        EACCES => "Permission denied",
        EMFILE => tr!("Too many open files (sockets)", "Too many open files (сокетов)"),
        EPIPE => "Broken pipe",
        EADDRINUSE => "Address already in use",
        ENETDOWN => "Network is down (wli wifi on)",
        ENETUNREACH => tr!("Network is unreachable (no IP address)", "Network is unreachable (нет IP-адреса)"),
        ENOBUFS => "No buffer space available",
        ETIMEDOUT => "Operation timed out",
        ECONNREFUSED => "Connection refused",
        EEXIST => "File exists",
        _ => "Unknown error",
    }
}

pub extern "C" fn sh_main(_: u32) -> ! {
    users::reset_cred();
    let mut line = [0u8; 256];
    loop {
        if tty::remote() && crate::kern::sshd::hung_up() { kern_exit::exit(0); }
        reap_background();
        if !tty::remote() || crate::kern::sshd::interactive() {
            printf!("{}", users::prompt());
        }
        let n = match tty::ttread(&mut line, 0) {
            Ok(Some(n)) => n,
            Ok(None) => {
                if tty::remote() { kern_exit::exit(0); }
                printf!("\n");
                continue;
            }
            Err(_) => {
                clear_signals();
                continue;
            }
        };
        let Ok(s) = core::str::from_utf8(&line[..n]) else {
            tr!(printf, "sh: invalid UTF-8\n", "sh: не UTF-8\n");
            continue;
        };
        if s.trim_start().starts_with('#') {
            if tty::remote() && crate::kern::sshd::single_command() { kern_exit::exit(0); }
            continue;
        }
        let mut store = [0u8; 256];
        let mut words: [&str; MAXWORDS] = [""; MAXWORDS];
        let argc = match split_words(s, &mut store, &mut words) {
            Ok(n) => n,
            Err(e) => {
                printf!("sh: {}\n", e);
                if tty::remote() && crate::kern::sshd::single_command() { kern_exit::exit(2); }
                continue;
            }
        };
        if argc == 0 {
            continue;
        }
        run(&words[..argc], s);
        if tty::remote() && crate::kern::sshd::single_command() { kern_exit::exit(0); }
    }
}

/// Разбор строки на слова с кавычками ("…" и '…') и `\` — как в sh(1).
pub fn split_words<'a>(s: &str, store: &'a mut [u8], words: &mut [&'a str]) -> Result<usize, &'static str> {
    let b = s.as_bytes();
    let mut spans: [(usize, usize); MAXWORDS] = [(0, 0); MAXWORDS];
    let (mut i, mut o, mut n) = (0usize, 0usize, 0usize);
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == b.len() {
            break;
        }
        if n == words.len().min(MAXWORDS) {
            return Err(tr!("too many words", "слишком много слов"));
        }
        let start = o;
        let mut quote = 0u8;
        while i < b.len() && (quote != 0 || !b[i].is_ascii_whitespace()) {
            let c = b[i];
            i += 1;
            match (quote, c) {
                (0, b'"' | b'\'') => quote = c,
                (q, c) if q != 0 && c == q => quote = 0,
                (0 | b'"', b'\\') if i < b.len() => {
                    store[o] = b[i];
                    o += 1;
                    i += 1;
                }
                _ => {
                    if o == store.len() {
                        return Err(tr!("line too long", "строка слишком длинная"));
                    }
                    store[o] = c;
                    o += 1;
                }
            }
        }
        if quote != 0 {
            return Err(tr!("unterminated quote", "незакрытая кавычка"));
        }
        spans[n] = (start, o);
        n += 1;
    }
    let store: &'a [u8] = store;
    for k in 0..n {
        words[k] = core::str::from_utf8(&store[spans[k].0..spans[k].1]).map_err(|_| tr!("invalid UTF-8", "не UTF-8"))?;
    }
    Ok(n)
}

fn clear_signals() {
    with_kernel(|k| {
        let i = k.curproc;
        k.procs[i].siglist = 0;
    });
}

fn reap_background() {
    while let Ok(Some((pid, st))) = kern_exit::wait(-1, true) {
        printf!("[{}] Done ({})\n", pid, st);
    }
}

fn run(argv: &[&str], raw: &str) {
    let (bg, argv) = match argv.last() {
        Some(&"&") => (true, &argv[..argv.len() - 1]),
        _ => (false, argv),
    };
    if argv.is_empty() { return; }
    match argv[0] {
        "sshd" => crate::kern::sshd::command(&argv[1..]),
        "load" if tty::remote() => tr!(printf, "load: USB only\n", "load: только USB\n"),
        "help" | "?" => help(),
        "lang" => language(&argv[1..]),
        "echo" => {
            // Аргументы как есть — без разбиения (sh-маркер __MDAT_SYNC__ и т.п.).
            let rest = raw.trim_start().strip_prefix("echo").unwrap_or("").trim();
            printf!("{}\n", rest);
        }
        "ps" => ps(),
        "uptime" => uptime(),
        "sysctl" => sysctl(&argv[1..]),
        "kill" => kill(&argv[1..]),
        "renice" => renice(&argv[1..]),
        "slots" => slots(),
        "load" => match argv.get(1).and_then(|s| s.parse::<usize>().ok()) {
            Some(n) => load(n),
            None => printf!("ERR usage: load N\n"),
        },
        "exec" => match argv.get(1) {
            Some(what) => exec(what, &argv[2..], bg),
            None => printf!("usage: exec N|name [args] [&]\n"),
        },
        "spin" => spawn_spin(bg),
        "ls" => users::ls(&argv[1..]),
        "whoami" => users::whoami(),
        "vi" | "vim" | "edit" => vi::vi(&argv[1..]),
        "fastfetch" | "neofetch" => fastfetch::fastfetch(),
        "id" => users::id(&argv[1..]),
        "sudo" => users::sudo(&argv[1..]),
        "su" => users::su(&argv[1..]),
        "exit" | "logout" => {
            if !users::su_exit() {
                if tty::remote() { kern_exit::exit(0); }
                tr!(printf,
                    "exit: local board console. Press Ctrl-] to close mdat console.\n",
                    "exit: это консоль платы — выходить некуда (Ctrl-] закрывает mdat console)\n");
            }
        }
        "passwd" => users::passwd(&argv[1..]),
        "chmod" => users::chmod(&argv[1..]),
        "chown" => users::chown(&argv[1..]),
        "touch" => users::touch(&argv[1..]),
        "date" => users::date(&argv[1..]),
        "kenv" => users::kenv_cmd(&argv[1..]),
        "cat" => match argv {
            [_, ">", f] => cat_to(f),
            [_, f] if f.starts_with('>') && f.len() > 1 => cat_to(&f[1..]),
            [_, files @ ..] if !files.is_empty() => {
                for f in files {
                    cat(f);
                }
            }
            _ => tr!(printf, "usage: cat FILE... | cat > FILE\n", "usage: cat файл… | cat > файл\n"),
        },
        "rm" => {
            for f in &argv[1..] {
                if let Err(e) = tmpfs::remove(f) {
                    printf!("rm: {}: {}\n", f, users::strerr_fs(e));
                }
            }
        }
        "put" => match argv.get(1) {
            Some(f) => put(f),
            None => tr!(printf, "ERR usage: put NAME\n", "ERR usage: put имя\n"),
        },
        "rcc" | "cc" => rcc(&argv[1..], bg),
        "wait" => {
            let pid = argv.get(1).and_then(|s| s.parse().ok()).unwrap_or(-1);
            match kern_exit::wait(pid, false) {
                Ok(Some((p, st))) => printf!("[{}] exit {}\n", p, st),
                Ok(None) => {}
                Err(e) => printf!("wait: {}\n", strerror(e)),
            }
        }
        "rctl" if argv.len() > 1 && !users::need_root("rctl") => {}
        "rctl" => rctl(&argv[1..]),
        "wli" => wli::wli(&argv[1..]),
        "ping" => wli::ping(&argv[1..]),
        "host" | "nslookup" => wli::host(&argv[1..]),
        "dmesg" => msgbuf_read(|b| tty::tty_write(b)),
        "vmstat" | "free" => vmstat(),
        "hostname" => match argv.get(1) {
            Some(_) if !users::need_root("hostname") => {}
            Some(h) => {
                if let Err(e) = kern_sysctl::sysctl_set("kern.hostname", h) {
                    printf!("hostname: {}\n", strerror(e));
                }
            }
            None => printf!("{}\n", kern_sysctl::sysctl_get("kern.hostname").unwrap().as_str()),
        },
        "uname" => {
            let a = argv.get(1) == Some(&"-a");
            if a {
                let host = kern_sysctl::sysctl_get("kern.hostname").unwrap();
                printf!("{} {} {} 0.{} xtensa\n", OSTYPE, host.as_str(), OSRELEASE, OSRELEASE);
            } else {
                printf!("{}\n", OSTYPE);
            }
        }
        "reboot" if !users::need_root("reboot") => {}
        "reboot" => {
            tr!(printf, "Rebooting…\n", "Перезагрузка…\n");
            for _ in 0..20_000 {
                core::hint::spin_loop();
            }
            esp_hal::system::software_reset();
        }
        name => {
            // Поиск программы по имени среди слотов — как по $PATH.
            match find_slot(name) {
                Some(n) => exec_slot(n, &argv[1..], bg),
                None => {
                    tr!(printf,
                        "sh: {}: command not found (type help for a list of commands)\n",
                        "sh: {}: not found (help — список команд)\n", name);
                    if tty::remote() && crate::kern::sshd::single_command() { kern_exit::exit(127); }
                }
            }
        }
    }
}

/// Язык общий для UART, SSH, диагностики RCC и исходников в ROMFS.
fn language(args: &[&str]) {
    use crate::kern::kern_environment as env;
    match args {
        [] => {}
        [code @ ("en" | "ru")] | [code @ ("en" | "ru"), "--save"] => {
            if args.len() == 2 {
                if !users::need_root("lang") { return; }
                if env::getenv("lang").as_deref() != Some(*code) {
                    if let Err(e) = env::setenv("lang", Some(code)) {
                        return printf!("lang: {}\n", strerror(e));
                    }
                }
            }
            mdat_lang::set_russian(*code == "ru");
        }
        _ => return printf!("usage: lang [en|ru] [--save]\n"),
    }
    printf!("{}\n", mdat_lang::code());
}

fn help() {
    tr!(printf,
        "Built-in commands:\n\
         \x20 lang [en|ru] [--save]  show or change the board language\n\
         \x20 sshd [status|authorize ssh-ed25519 KEY|off]  SSH (configure over USB)\n\
         \x20 ps                     list processes\n\
         \x20 kill [-SIG] PID        send a signal (kill -l lists signals)\n\
         \x20 renice N PID           change scheduling priority\n\
         \x20 sysctl [-a] [NAME[=VALUE]]  kernel parameters\n\
         \x20 rctl [-a RULE]         resource limits, e.g. user:0:maxproc:deny=N\n\
         \x20 uptime, vmstat, dmesg, uname [-a], hostname [NAME], reboot\n\
         \x20 slots                  list program slots\n\
         \x20 exec N|NAME [ARGS] [&] run a slot by number or name\n\
         \x20 spin [&]               run a scheduler load test\n\
         \x20 ls [-l], cat FILE, cat > FILE (end with ^D), rm FILE\n\
         \x20 vi FILE, touch FILE, chmod, chown, put, date, kenv, fastfetch\n\
         \x20 whoami, id, sudo, su, passwd, exit, wli, ping, host\n\
         \x20 rcc FILE.c [-o NAME] [-r [ARGS...]]  compile on board, -r also runs\n\
         \x20 wait [PID]             wait for a background process\n\
         Keys: ^C interrupts the foreground process, ^U clears the line, ^D sends EOF.\n",
        "Встроенные команды:\n\
         \x20 lang [en|ru] [--save]  язык платы\n\
         \x20 sshd [status|authorize ssh-ed25519 KEY|off]  SSH (настройка по USB)\n\
         \x20 ps                     процессы (PID PPID STAT PRI NI %CPU TIME WCHAN)\n\
         \x20 kill [-SIG] pid        послать сигнал (kill -l — список)\n\
         \x20 renice n pid           изменить nice\n\
         \x20 sysctl [-a] [имя[=v]]  параметры ядра\n\
         \x20 rctl [-a правило]      лимиты: user:0:maxproc:deny=N, user:0:cputime:sigxcpu=S,\n\
         \x20                        process:PID:cputime:sigxcpu=S\n\
         \x20 uptime, vmstat, dmesg, uname [-a], hostname [имя], reboot\n\
         \x20 slots                  слоты программ\n\
         \x20 exec N|имя [арг] [&]   запустить программу из слота (или просто: имя [арг])\n\
         \x20 spin [&]               процесс-«нагрузка» для проверки планировщика\n\
         \x20 ls, cat файл, cat > файл (до ^D), rm файл   файлы tmpfs (в RAM)\n\
         \x20 rcc файл.c [-o имя] [-r [арг…]]   компилятор RCC (C на плате);\n\
         \x20                        -r — сразу запустить; программа доступна по имени\n\
         \x20 vi файл, touch файл, chmod, chown, put, date, kenv, fastfetch\n\
         \x20 whoami, id, sudo, su, passwd, exit, wli, ping, host\n\
         \x20 wait [pid]             дождаться фонового процесса\n\
         Клавиши: ^C — SIGINT процессу переднего плана, ^U — стереть строку, ^D — EOF.\n"
    );
}

fn fmt_time(ticks: u64) -> (u64, u64, u64) {
    let cs = ticks * 100 / HZ as u64;
    (cs / 6000, (cs / 100) % 60, cs % 100)
}

fn ps() {
    printf!("  PID  PPID STAT PRI  NI  %CPU      TIME WCHAN    STACK COMMAND\n");
    for idx in 0..MAXPROC {
        // Снимок одной записи под замком, печать — без него.
        let snap = with_kernel(|k| {
            let p = &k.procs[idx];
            if p.stat == Stat::Free {
                return None;
            }
            let mut st = [b' '; 3];
            st[0] = p.stat_char() as u8;
            let mut i = 1;
            if idx == k.curproc {
                st[i] = b'+';
                i += 1;
            }
            if p.is_system() {
                st[i] = b's';
            }
            let free = machdep::stack_unused(p);
            Some((p.pid, p.ppid, st, p.pri, p.nice, p.pctcpu, p.rtime, p.wmesg, p.stack_size, free, p.comm.as_bytes().len(), {
                let mut c = [0u8; MAXCOMLEN + 1];
                let b = p.comm.as_bytes();
                c[..b.len()].copy_from_slice(b);
                c
            }))
        });
        let Some((pid, ppid, st, pri, nice, pct, rtime, wmesg, ssize, sfree, clen, comm)) = snap else { continue };
        let pct10 = pct as u64 * 1000 / FSCALE as u64;
        let (m, s, c) = fmt_time(rtime);
        let st = core::str::from_utf8(&st).unwrap_or("?");
        let comm = core::str::from_utf8(&comm[..clen]).unwrap_or("?");
        let stack = if ssize == 0 { 0 } else { (ssize - sfree) * 100 / ssize };
        let wmesg = if wmesg.is_empty() { "-" } else { wmesg };
        printf!(
            "{:5} {:5} {:4} {:3} {:3} {:3}.{} {:3}:{:02}.{:02} {:8} {:4}% {}\n",
            pid,
            ppid,
            st,
            pri,
            nice,
            pct10 / 10,
            pct10 % 10,
            m,
            s,
            c,
            wmesg,
            stack,
            comm
        );
    }
}

fn load_str(l: u32) -> (u32, u32) {
    (l / FSCALE, (l % FSCALE) * 100 / FSCALE)
}

fn uptime() {
    let (ticks, n, la) = with_kernel(|k| (k.ticks, k.nprocs(), k.loadav));
    let secs = ticks / HZ as u64;
    let (a, b, c) = (load_str(la[0]), load_str(la[1]), load_str(la[2]));
    tr!(printf,
        "up {}:{:02}:{:02}, {} processes, load averages: {}.{:02}, {}.{:02}, {}.{:02}\n",
        "up {}:{:02}:{:02}, {} процессов, load averages: {}.{:02}, {}.{:02}, {}.{:02}\n",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60,
        n,
        a.0,
        a.1,
        b.0,
        b.1,
        c.0,
        c.1
    );
}

fn sysctl(args: &[&str]) {
    let mut descr = false;
    let mut any = false;
    for a in args {
        match *a {
            "-a" => {
                kern_sysctl::sysctl_walk("", |n, v, _| printf!("{}: {}\n", n, v));
                any = true;
            }
            "-d" => descr = true,
            a => {
                any = true;
                if let Some((name, val)) = a.split_once('=') {
                    if !users::need_root("sysctl") {
                        return;
                    }
                    let old = kern_sysctl::sysctl_get(name);
                    match kern_sysctl::sysctl_set(name, val) {
                        Ok(()) => printf!("{}: {} -> {}\n", name, old.map(|v| v).unwrap_or_default().as_str(), val),
                        Err(e) => printf!("sysctl: {}: {}\n", name, strerror(e)),
                    }
                } else {
                    let c = kern_sysctl::sysctl_walk(a, |n, v, d| {
                        if descr {
                            printf!("{}: {}\n", n, d)
                        } else {
                            printf!("{}: {}\n", n, v)
                        }
                    });
                    if c == 0 {
                        printf!("sysctl: unknown oid '{}'\n", a);
                    }
                }
            }
        }
    }
    if !any {
        tr!(printf, "usage: sysctl [-a] [-d] NAME[=VALUE] ...\n", "usage: sysctl [-a] [-d] имя[=значение] ...\n");
    }
}

fn kill(args: &[&str]) {
    let mut sig = mdat_abi::sig::SIGTERM;
    let mut rest = args;
    match args.first() {
        Some(&"-l") => {
            for s in 1..mdat_abi::sig::NSIG {
                let n = signame(s);
                if n != "?" {
                    printf!("{:2} {}\n", s, n);
                }
            }
            return;
        }
        Some(&"-s") => {
            sig = match args.get(1).and_then(|s| signum(s)) {
                Some(s) => s,
                None => return tr!(printf, "kill: unknown signal\n", "kill: неизвестный сигнал\n"),
            };
            rest = &args[2.min(args.len())..];
        }
        Some(a) if a.starts_with('-') => {
            sig = match signum(&a[1..]) {
                Some(s) => s,
                None => return tr!(printf, "kill: {}: unknown signal\n", "kill: {}: неизвестный сигнал\n", &a[1..]),
            };
            rest = &args[1..];
        }
        _ => {}
    }
    if rest.is_empty() {
        return printf!("usage: kill [-s sig | -SIG] pid ...\n");
    }
    for p in rest {
        let Ok(pid) = p.parse::<i32>() else {
            tr!(printf, "kill: {}: expected a number\n", "kill: {}: не число\n", p);
            continue;
        };
        let me = crate::kern::kern_prot::curuid();
        let allowed = with_kernel(|k| match k.pfind(pid as u16) {
            Some(i) => me == 0 || (!k.procs[i].is_system() && k.procs[i].uid == me),
            None => true,
        });
        if !allowed {
            printf!("kill: {}: Operation not permitted\n", pid);
            continue;
        }
        if let Err(e) = with_kernel(|k| k.kill(pid, sig)) {
            printf!("kill: {}: {}\n", pid, strerror(e));
        }
    }
}

fn renice(args: &[&str]) {
    let (Some(n), Some(pid)) = (
        args.first().and_then(|s| s.parse::<i8>().ok()),
        args.get(1).and_then(|s| s.parse::<u16>().ok()),
    ) else {
        return printf!("usage: renice n pid\n");
    };
    let me = crate::kern::kern_prot::curuid();
    let r = with_kernel(|k| {
        let idx = k.pfind(pid).ok_or(ESRCH)?;
        if k.procs[idx].is_system() || (me != 0 && (k.procs[idx].uid != me || n < k.procs[idx].nice)) {
            return Err(EPERM);
        }
        let old = k.procs[idx].nice;
        k.procs[idx].nice = n.clamp(NICE_MIN, NICE_MAX);
        k.resetpriority(idx);
        Ok(old)
    });
    match r {
        Ok(old) => printf!("{}: old priority {}, new priority {}\n", pid, old, n.clamp(NICE_MIN, NICE_MAX)),
        Err(e) => printf!("renice: {}: {}\n", pid, strerror(e)),
    }
}

fn slots() {
    for n in 0..NSLOTS {
        let (state, name, tl, dl, bl, runs) = with_kernel(|k| {
            let s = &k.slots[n];
            let mut nm = [0u8; MAXCOMLEN + 1];
            let b = s.name.as_bytes();
            nm[..b.len()].copy_from_slice(b);
            (s.state_str(), (nm, b.len()), s.text_len, s.data_len, s.bss_len, s.runs)
        });
        let name = core::str::from_utf8(&name.0[..name.1]).unwrap_or("?");
        printf!(
            "SLOT {} {} text=0x{:08x}/{} data=0x{:08x}/{}",
            n,
            state,
            kern_exec::slot_text_base(n),
            SLOT_TEXT,
            kern_exec::slot_data_base(n),
            SLOT_DATA
        );
        if !name.is_empty() {
            printf!(" {} code={} data={} bss={} runs={}", name, tl, dl, bl, runs);
        }
        printf!("\n");
    }
    printf!("END\n");
}

fn find_slot(name: &str) -> Option<usize> {
    with_kernel(|k| {
        k.slots
            .iter()
            .position(|s| matches!(s.state, SlotState::Ready | SlotState::Busy) && s.name.as_str() == name)
    })
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn parse_hex_bytes(s: &str, out: &mut [u8]) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 || b.len() / 2 > out.len() {
        return None;
    }
    for i in 0..b.len() / 2 {
        out[i] = hex_nibble(b[2 * i])? << 4 | hex_nibble(b[2 * i + 1])?;
    }
    Some(b.len() / 2)
}

/// Приём программы с хоста: READY, затем строки
/// `T <off> <hex>` / `D <off> <hex>` (ответ K) и `E <entry> <tlen> <dlen> <blen> <crc> <имя>` (ответ OK).
fn load(n: usize) {
    if let Err(e) = with_kernel(|k| k.slot_begin_load(n)) {
        return printf!("ERR load: {}\n", strerror(e));
    }
    tty::with_tty(|t| t.echo = false);
    printf!("READY\n");
    let mut line = [0u8; 256];
    let mut buf = [0u8; 128];
    let result: Result<(), &'static str> = loop {
        let n_read = match tty::ttread(&mut line, 5 * HZ) {
            Ok(Some(l)) => l,
            Ok(None) => break Err("EOF"),
            Err(EINTR) => break Err("interrupted"),
            Err(_) => break Err("timeout"),
        };
        let Ok(s) = core::str::from_utf8(&line[..n_read]) else { break Err("bad line") };
        let mut it = s.split_whitespace();
        match it.next() {
            Some(tag @ ("T" | "D")) => {
                let off = it.next().and_then(|o| usize::from_str_radix(o, 16).ok());
                let len = it.next().and_then(|h| parse_hex_bytes(h, &mut buf));
                let (Some(off), Some(len)) = (off, len) else { break Err("bad chunk") };
                let r = if tag == "T" {
                    kern_exec::slot_write_text(n, off, &buf[..len])
                } else {
                    kern_exec::slot_write_data(n, off, &buf[..len])
                };
                if r.is_err() {
                    break Err("chunk out of range");
                }
                printf!("K\n");
            }
            Some("E") => {
                let mut f = [0usize; 5];
                let mut ok = true;
                for (i, v) in f.iter_mut().enumerate() {
                    let radix = if i == 0 || i == 4 { 16 } else { 10 };
                    match it.next().and_then(|x| usize::from_str_radix(x, radix).ok()) {
                        Some(x) => *v = x,
                        None => ok = false,
                    }
                }
                let name = it.next().unwrap_or("prog");
                if !ok {
                    break Err("bad E line");
                }
                let li = LoadInfo {
                    entry: f[0] as u32,
                    text_len: f[1],
                    data_len: f[2],
                    bss_len: f[3],
                    crc: f[4] as u32,
                    name,
                };
                match with_kernel(|k| kern_exec::slot_finish(k, n, &li)) {
                    Ok(()) => {
                        tr!(crate::kprintf,
                            "slot{}: loaded {} ({} B code, {} B data, {} B bss)\n",
                            "slot{}: загружена программа {} ({} Б кода, {} Б данных, {} Б bss)\n", n, name, li.text_len, li.data_len, li.bss_len);
                        printf!("OK {} {}\n", n, name);
                        break Ok(());
                    }
                    Err(e) => {
                        tty::with_tty(|t| t.echo = true);
                        with_kernel(|k| k.slot_abort(n));
                        return printf!("ERR finish: {}\n", strerror(e));
                    }
                }
            }
            _ => break Err("unexpected line"),
        }
    };
    tty::with_tty(|t| t.echo = true);
    if let Err(why) = result {
        with_kernel(|k| k.slot_abort(n));
        clear_signals();
        printf!("ERR load: {}\n", why);
    }
}

fn exec(what: &str, args: &[&str], bg: bool) {
    let n = what.parse::<usize>().ok().filter(|&n| n < NSLOTS).or_else(|| find_slot(what));
    match n {
        Some(n) => exec_slot(n, args, bg),
        None => {
            printf!("sh: exec: {}: not found\n", what);
            if !bg {
                printf!("[exit 127]\n");
            }
        }
    }
}

fn exec_slot(n: usize, args: &[&str], bg: bool) {
    let mut a = crate::kern::subr_prf::StrBuf::<MAXARGS>::new();
    for (i, w) in args.iter().enumerate() {
        if i > 0 {
            let _ = core::fmt::Write::write_str(&mut a, " ");
        }
        let _ = core::fmt::Write::write_str(&mut a, w);
    }
    let r = with_kernel(|k| {
        let me = k.cur().pid;
        k.spawn_slot(n, a.as_str(), me)
    });
    finish_spawn(r, bg);
}

extern "C" fn spin_main(_: u32) -> ! {
    let mut x: u32 = 0;
    loop {
        x = core::hint::black_box(x.wrapping_add(1));
    }
}

fn spawn_spin(bg: bool) {
    let r = with_kernel(|k| {
        let me = k.cur().pid;
        k.spawn_kfunc("spin", spin_main, me)
    });
    finish_spawn(r, bg);
}

fn cat(f: &str) {
    let mut last = b'\n';
    match tmpfs::read(f, |b| {
        tty::tty_write(b);
        if let Some(&c) = b.last() {
            last = c;
        }
    }) {
        Ok(_) => {
            if last != b'\n' {
                printf!("\n");
            }
        }
        Err(e) => printf!("cat: {}: {}\n", f, strerror(e)),
    }
}

/// `cat > файл`: строки до ^D.
fn cat_to(f: &str) {
    if let Err(e) = tmpfs::create(f) {
        return printf!("cat: {}: {}\n", f, strerror(e));
    }
    let mut line = [0u8; 256];
    loop {
        match tty::ttread(&mut line[..255], 0) {
            Ok(Some(n)) => {
                line[n] = b'\n';
                if let Err(e) = tmpfs::append(f, &line[..n + 1]) {
                    printf!("cat: {}: {}\n", f, strerror(e));
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => {
                clear_signals();
                break;
            }
        }
    }
}

/// Приём файла с хоста: READY, строки `H <hex>` (ответ K), затем
/// `E <длина> <crc32 hex>` (ответ OK). Ошибка — ERR, файл удаляется.
fn put(f: &str) {
    if let Err(e) = tmpfs::create(f) {
        return printf!("ERR put: {}\n", strerror(e));
    }
    tty::with_tty(|t| t.echo = false);
    printf!("READY\n");
    let mut line = [0u8; 300];
    let mut buf = [0u8; 150];
    let mut crc = !0u32;
    let mut total = 0usize;
    let r: Result<(), &'static str> = loop {
        let n = match tty::ttread(&mut line, 5 * HZ) {
            Ok(Some(n)) => n,
            Ok(None) => break Err("EOF"),
            Err(_) => break Err("timeout"),
        };
        let Ok(s) = core::str::from_utf8(&line[..n]) else { break Err("bad line") };
        let mut it = s.split_whitespace();
        match (it.next(), it.next()) {
            (Some("H"), Some(h)) => {
                let Some(k) = parse_hex_bytes(h, &mut buf) else { break Err("bad hex") };
                if let Err(e) = tmpfs::append(f, &buf[..k]) {
                    break Err(if e == ENOSPC { "no space" } else { "write" });
                }
                crc = kern_exec::crc32_update(crc, &buf[..k]);
                total += k;
                printf!("K\n");
            }
            (Some("E"), Some(len)) => {
                let want_crc = it.next().and_then(|c| u32::from_str_radix(c, 16).ok());
                if len.parse::<usize>().ok() != Some(total) || want_crc != Some(!crc) {
                    break Err("length/crc mismatch");
                }
                break Ok(());
            }
            _ => break Err("unexpected line"),
        }
    };
    tty::with_tty(|t| t.echo = true);
    match r {
        Ok(()) => printf!("OK {} {}\n", f, total),
        Err(why) => {
            let _ = tmpfs::remove(f);
            clear_signals();
            printf!("ERR put: {}\n", why);
        }
    }
}

/// Строка `ln` файла (для показа места ошибки).
fn print_src_line(f: &str, ln: u32, col: u32) {
    let mut cur = 1u32;
    let mut out = [0u8; 120];
    let mut n = 0usize;
    let _ = tmpfs::read(f, |b| {
        for &c in b {
            if cur == ln && c != b'\n' && n < out.len() {
                out[n] = if c == b'\t' { b' ' } else { c };
                n += 1;
            }
            if c == b'\n' {
                cur += 1;
            }
        }
    });
    if n == 0 {
        return;
    }
    while n > 0 && core::str::from_utf8(&out[..n]).is_err() {
        n -= 1;
    }
    let s = core::str::from_utf8(&out[..n]).unwrap_or("");
    printf!("{:5} | {}\n      | ", ln, s);
    // col — в байтах; считаем символы до него.
    let upto = (col.saturating_sub(1) as usize).min(s.len());
    let chars = s.char_indices().take_while(|(i, _)| *i < upto).count();
    for _ in 0..chars {
        printf!(" ");
    }
    printf!("^\n");
}

/// `rcc файл.c [-o имя] [-r [арг…]]`
fn rcc(args: &[&str], bg: bool) {
    let mut src = None;
    let mut name = None;
    let mut run_args: Option<&[&str]> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-o" if i + 1 < args.len() => {
                name = Some(args[i + 1]);
                i += 1;
            }
            "-r" => {
                run_args = Some(&args[i + 1..]);
                break;
            }
            a if src.is_none() && !a.starts_with('-') => src = Some(a),
            _ => return tr!(printf, "usage: rcc FILE.c [-o NAME] [-r [ARGS...]]\n", "usage: rcc файл.c [-o имя] [-r [арг…]]\n"),
        }
        i += 1;
    }
    let Some(src) = src else { return tr!(printf, "usage: rcc FILE.c [-o NAME] [-r [ARGS...]]\n", "usage: rcc файл.c [-o имя] [-r [арг…]]\n") };
    let stem = src.rsplit_once('.').map(|(a, _)| a).unwrap_or(src);
    let name = name.unwrap_or(stem);
    if name.is_empty() || name.len() > MAXCOMLEN {
        return tr!(printf, "rcc: program names must be 1 to {} characters long\n", "rcc: имя программы: 1..{} символов\n", MAXCOMLEN);
    }
    let me = with_kernel(|k| k.cur().pid);
    let (pid, slot) = match rcc_drv::start(src, name, me) {
        Ok(x) => x,
        Err(e) => {
            printf!("rcc: {}: {}\n", src, strerror(e));
            if run_args.is_some() && !bg {
                printf!("[exit 1]\n");
            }
            return;
        }
    };
    loop {
        match kern_exit::wait(pid as i32, false) {
            Ok(Some(_)) => break,
            Ok(None) => continue,
            Err(EINTR) => {
                clear_signals();
                continue;
            }
            Err(_) => break,
        }
    }
    let ok = match rcc_drv::take_result() {
        JobResult::Ok(o, ms) => {
            tr!(printf,
                "rcc: {} -> {} (slot {}): {} B code, {} B data, functions: {}, {} ms\n",
                "rcc: {} -> {} (слот {}): код {} Б, данные {} Б, функций {}, {} мс\n",
                src,
                name,
                slot,
                o.text_len,
                o.data_len,
                o.funcs,
                ms
            );
            true
        }
        JobResult::Compile(e) => {
            let d = e.detail();
            if d.is_empty() {
                tr!(printf, "{}:{}:{}: error: {}\n", "{}:{}:{}: ошибка: {}\n", src, e.line, e.col, e.msg);
            } else {
                tr!(printf, "{}:{}:{}: error: {} [{}]\n", "{}:{}:{}: ошибка: {} [{}]\n", src, e.line, e.col, e.msg, d);
            }
            print_src_line(src, e.line, e.col);
            false
        }
        JobResult::Sys(e) => {
            printf!("rcc: {}: {}\n", src, strerror(e));
            false
        }
        JobResult::None => {
            tr!(printf, "rcc: compiler terminated unexpectedly\n", "rcc: компилятор завершился аварийно\n");
            false
        }
    };
    if let Some(a) = run_args {
        if ok {
            exec_slot(slot, a, bg);
        } else if !bg {
            printf!("[exit 1]\n");
        }
    }
}

fn finish_spawn(r: Result<u16, i32>, bg: bool) {
    let pid = match r {
        Ok(p) => p,
        Err(e) => {
            printf!("sh: {}\n", strerror(e));
            if !bg {
                printf!("[exit 126]\n");
            }
            return;
        }
    };
    if bg {
        printf!("[{}]\n", pid);
        return;
    }
    tty::with_tty(|t| t.fg_pid = pid);
    let st = loop {
        match kern_exit::wait(pid as i32, false) {
            Ok(Some((_, st))) => break st,
            Ok(None) => continue,
            Err(EINTR) => {
                clear_signals();
                continue;
            }
            Err(_) => break -1,
        }
    };
    tty::with_tty(|t| {
        t.fg_pid = 0;
    });
    if st > 128 {
        printf!("{}: {}\n", pid, signame(st - 128));
    }
    if tty::remote() && crate::kern::sshd::single_command() { kern_exit::exit(st); }
    printf!("[exit {}]\n", st);
}

fn rctl(args: &[&str]) {
    match args {
        [] => {
            let (r, procs) = with_kernel(|k| {
                let mut lim = [(0u16, 0u32); MAXPROC];
                for (i, p) in k.procs.iter().enumerate() {
                    if p.stat != Stat::Free && p.cpulimit != 0 {
                        lim[i] = (p.pid, p.cpulimit);
                    }
                }
                (k.rctl, lim)
            });
            printf!("user:0:maxproc:deny={}\n", r.maxprocperuid);
            if r.cputime != 0 {
                printf!("user:0:cputime:sigxcpu={}\n", r.cputime);
            }
            for (pid, l) in procs {
                if l != 0 {
                    printf!("process:{}:cputime:sigxcpu={}\n", pid, l);
                }
            }
            tr!(printf,
                "(hard limits: kern.maxproc={}, stack {} B, slot {}+{} B)\n",
                "(жёстко: kern.maxproc={}, стек {} Б, слот {}+{} Б)\n", MAXPROC, USTACK_SIZE, SLOT_TEXT, SLOT_DATA);
        }
        ["-a", rule] => {
            if let Err(e) = with_kernel(|k| k.rctl_add(rule)) {
                printf!("rctl: {}: {}\n", rule, strerror(e));
            }
        }
        _ => printf!("usage: rctl [-a subject:id:resource:action=amount]\n"),
    }
}

fn vmstat() {
    let (nrun, nsleep, nzomb, nsw, forks, stacks_free, ticks) = with_kernel(|k| {
        let c = |s: Stat| k.procs.iter().filter(|p| p.stat == s).count();
        (
            c(Stat::Run),
            c(Stat::Sleep),
            c(Stat::Zomb),
            k.nswitch,
            k.nforks,
            k.ustack_used.iter().filter(|u| !**u).count(),
            k.ticks,
        )
    });
    let secs = (ticks / HZ as u64).max(1);
    printf!(" procs: r={} s={} z={}  (max {})\n", nrun, nsleep, nzomb, MAXPROC);
    tr!(printf, " cs: {} total, {}/s   forks: {}\n", " cs: {} всего, {}/с   forks: {}\n", nsw, nsw as u64 / secs, forks);
    tr!(printf, " stacks: {} free of {}, {} B each\n", " стеки: свободно {} из {} по {} Б\n", stacks_free, NUSTACK, USTACK_SIZE);
    let busy = with_kernel(|k| k.slots.iter().filter(|s| s.state != SlotState::Free).count());
    tr!(printf,
        " slots: {} of {} used ({} B IRAM code, {} B DRAM data)\n",
        " слоты: занято {} из {} (код {} Б IRAM, данные {} Б DRAM)\n", busy, NSLOTS, SLOT_TEXT, SLOT_DATA);
    let h = subr_heap::stats();
    tr!(printf,
        " heap: {} B used in {} blocks, {} free (largest {}) of {}, {} allocations, {} failures\n",
        " куча: занято {} Б в {} блоках, свободно {} (крупнейший {}) из {}, выделений {}, отказов {}\n",
        h.used,
        h.blocks,
        h.free,
        h.largest,
        HEAP_SIZE,
        h.allocs,
        h.fails
    );
    let (u, t, n) = tmpfs::usage();
    tr!(printf, " tmpfs: {} files, {} of {} B\n", " tmpfs: {} файлов, {} из {} Б\n", n, u, t);
}
