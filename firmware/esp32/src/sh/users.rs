//! Пользователи и права: whoami, id, su, sudo, passwd, chmod, chown, touch,
//! ls -l, date, kenv.

use mdat_lang::tr;
use super::{strerror, tty};
use super::wli::read_secret;
use crate::kern::kern_environment as kenv;
use crate::kern::kern_prot::{self, user_by_name, user_name, UID_ROOT};
use crate::kern::param::*;
use crate::kern::{kern_time, tmpfs, with_kernel};
use crate::printf;

/// Сколько sudo помнит пароль (как `timestamp_timeout` = 5 мин).
const SUDO_TIMEOUT_MS: u64 = 5 * 60 * 1000;

/// Состояние sh на процесс: метка sudo и uid до `su`.
struct ShCred {
    sudo_at: u64,
    su_prev: Option<u16>,
}
const CRED0: ShCred = ShCred { sudo_at: 0, su_prev: None };
static mut CRED: [ShCred; MAXPROC] = [CRED0; MAXPROC];

fn cred() -> &'static mut ShCred {
    let i = with_kernel(|k| k.curproc);
    // SAFETY: запись принадлежит текущему процессу sh.
    unsafe { &mut (*(&raw mut CRED))[i] }
}

pub fn reset_cred() {
    *cred() = CRED0;
}

pub fn prompt() -> &'static str {
    if kern_prot::curuid() == UID_ROOT {
        "# "
    } else {
        "$ "
    }
}

pub fn whoami() {
    printf!("{}\n", user_name(kern_prot::curuid()));
}

pub fn id(args: &[&str]) {
    let uid = match args.first() {
        Some(n) => match user_by_name(n) {
            Some(u) => u.uid,
            None => return tr!(printf, "id: {}: no such user\n", "id: {}: нет такого пользователя\n", n),
        },
        None => kern_prot::curuid(),
    };
    let groups = if uid == UID_ROOT { "0(wheel)" } else { "1000(user),0(wheel)" };
    printf!("uid={}({}) gid={} groups={}\n", uid, user_name(uid), if uid == 0 { "0(wheel)" } else { "1000(user)" }, groups);
}

/// Спросить пароль пользователя `name` (3 попытки).
fn authenticate(name: &str, prompt: &str) -> bool {
    if tty::remote() && !kern_prot::has_password(name) {
        tr!(printf, "Set a password on the USB console.\n", "Задайте пароль на USB-консоли.\n");
        return false;
    }
    for attempt in 0..3 {
        let mut buf = [0u8; 64];
        let Some(n) = read_secret(prompt, &mut buf) else { return false };
        let ok = core::str::from_utf8(&buf[..n]).map(|p| kern_prot::check_password(name, p)).unwrap_or(false);
        buf.fill(0);
        if ok {
            return true;
        }
        if attempt < 2 {
            tr!(printf, "Incorrect password. Try again.\n", "Неверный пароль, попробуйте ещё раз.\n");
        }
    }
    false
}

fn now_ms() -> u64 {
    with_kernel(|k| k.uptime_ms())
}

/// `sudo [-k] команда …`: выполнить команду от root.
pub fn sudo(args: &[&str]) {
    let me = kern_prot::curuid();
    let args = match args.first() {
        Some(&"-k") => {
            cred().sudo_at = 0;
            &args[1..]
        }
        _ => args,
    };
    if args.is_empty() {
        return tr!(printf, "usage: sudo [-k] COMMAND [ARGS]\n", "usage: sudo [-k] команда [аргументы]\n");
    }
    if me != UID_ROOT {
        let c = cred();
        let fresh = c.sudo_at != 0 && now_ms() - c.sudo_at < SUDO_TIMEOUT_MS;
        if !fresh {
            let name = user_name(me);
            if !tty::remote() && !kern_prot::has_password(name) && c.sudo_at == 0 {
                tr!(printf,
                    "(default password is '{}'. Run passwd to change it.)\n",
                    "(пароль по умолчанию — «{}»; смените его: passwd)\n", kern_prot::DEFAULT_PASSWORD);
            }
            let p = tr!(alloc::format, "[sudo] password for {}: ", "[sudo] пароль для {}: ", name);
            if !authenticate(name, &p) {
                tr!(crate::kprintf, "sudo: {}: incorrect password, command={}\n", "sudo: {}: неверный пароль ; КОМАНДА={}\n", name, args[0]);
                return tr!(printf, "sudo: 3 incorrect password attempts\n", "sudo: 3 неверные попытки ввода пароля\n");
            }
        }
        cred().sudo_at = now_ms();
    }
    let mut raw = alloc::string::String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            raw.push(' ');
        }
        raw.push_str(a);
    }
    kern_prot::setuid_cur(UID_ROOT);
    super::run(args, &raw);
    kern_prot::setuid_cur(me);
}

/// `su [пользователь]`: сменить пользователя оболочки до `exit`.
pub fn su(args: &[&str]) {
    let target = args.first().copied().unwrap_or("root");
    let Some(u) = user_by_name(target) else { return tr!(printf, "su: unknown user {}\n", "su: неизвестный пользователь {}\n", target) };
    let me = kern_prot::curuid();
    if me != UID_ROOT && !authenticate(u.name, tr!("Password: ", "Пароль: ")) {
        return printf!("su: Sorry\n");
    }
    let c = cred();
    if c.su_prev.is_none() {
        c.su_prev = Some(me);
    }
    kern_prot::setuid_cur(u.uid);
}

/// `exit` в sh: вернуться из `su`. true — было куда вернуться.
pub fn su_exit() -> bool {
    match cred().su_prev.take() {
        Some(uid) => {
            kern_prot::setuid_cur(uid);
            true
        }
        None => false,
    }
}

pub fn passwd(args: &[&str]) {
    let me = kern_prot::curuid();
    let name = args.first().copied().unwrap_or(user_name(me));
    let Some(u) = user_by_name(name) else { return tr!(printf, "passwd: unknown user {}\n", "passwd: неизвестный пользователь {}\n", name) };
    if me != UID_ROOT {
        if u.uid != me {
            return tr!(printf,
                "passwd: only root can change another user's password\n",
                "passwd: менять чужой пароль может только root\n");
        }
        if !authenticate(name, tr!("Current password: ", "Старый пароль: ")) {
            return tr!(printf, "passwd: incorrect password\n", "passwd: неверный пароль\n");
        }
    }
    tr!(printf, "Changing password for {}.\n", "Смена пароля {}.\n", name);
    let mut a = [0u8; 64];
    let mut b = [0u8; 64];
    let Some(na) = read_secret(tr!("New password: ", "Новый пароль: "), &mut a) else { return };
    let Some(nb) = read_secret(tr!("Retype new password: ", "Повторите: "), &mut b) else { return };
    if a[..na] != b[..nb] {
        return tr!(printf, "passwd: passwords do not match\n", "passwd: пароли не совпадают\n");
    }
    if na < 6 {
        return tr!(printf,
            "passwd: password too short (minimum 6 characters)\n",
            "passwd: слишком короткий пароль (нужно хотя бы 6 символов)\n");
    }
    let p = core::str::from_utf8(&a[..na]).unwrap_or("");
    match kern_prot::set_password(name, p) {
        Ok(()) => tr!(printf,
            "passwd: password updated (hash stored in flash)\n",
            "passwd: пароль обновлён (хранится во flash как хеш)\n"),
        Err(e) => printf!("passwd: {}\n", strerror(e)),
    }
    a.fill(0);
    b.fill(0);
}

pub fn chmod(args: &[&str]) {
    let [spec, files @ ..] = args else { return tr!(printf,
        "usage: chmod MODE FILE...   (644, u+x, go-w, a=r)\n",
        "usage: chmod режим файл…   (644, u+x, go-w, a=r)\n") };
    if files.is_empty() {
        return tr!(printf, "usage: chmod MODE FILE...\n", "usage: chmod режим файл…\n");
    }
    for f in files {
        let old = match tmpfs::stat(f) {
            Ok(st) => st.mode,
            Err(e) => {
                printf!("chmod: {}: {}\n", f, strerror(e));
                continue;
            }
        };
        let Some(m) = kern_prot::parse_mode(spec, old) else { return tr!(printf, "chmod: invalid mode: {}\n", "chmod: неверный режим: {}\n", spec) };
        if let Err(e) = tmpfs::chmod(f, m) {
            printf!("chmod: {}: {}\n", f, strerr_fs(e));
        }
    }
}

pub fn chown(args: &[&str]) {
    let [who, files @ ..] = args else { return tr!(printf, "usage: chown USER FILE...\n", "usage: chown пользователь файл…\n") };
    let Some(u) = user_by_name(who) else { return tr!(printf, "chown: unknown user {}\n", "chown: неизвестный пользователь {}\n", who) };
    for f in files {
        if let Err(e) = tmpfs::chown(f, u.uid) {
            printf!("chown: {}: {}\n", f, strerr_fs(e));
        }
    }
}

pub fn touch(args: &[&str]) {
    if args.is_empty() {
        return tr!(printf, "usage: touch FILE...\n", "usage: touch файл…\n");
    }
    for f in args {
        if let Err(e) = tmpfs::touch(f) {
            printf!("touch: {}: {}\n", f, strerr_fs(e));
        }
    }
}

pub fn strerr_fs(e: i32) -> &'static str {
    if e == tmpfs::EROFS {
        tr!("Read-only file system (built-in file)", "Read-only file system (встроенный файл)")
    } else {
        strerror(e)
    }
}

fn fmt_mtime(t: u32) -> alloc::string::String {
    if kern_time::time_secs().is_some() && t > 1_000_000_000 {
        let (_, mo, d, h, mi, _) = kern_time::civil(t as u64);
        alloc::format!("{:2} {} {:02}:{:02}", d, kern_time::month(mo), h, mi)
    } else {
        // Время неизвестно: секунды с загрузки.
        alloc::format!("+{:>10}", tr!(alloc::format, "{}s", "{}с", t))
    }
}

pub fn ls(args: &[&str]) {
    let long = args.iter().any(|a| a.starts_with('-') && a.contains('l'));
    let mut n = 0;
    tmpfs::list_stat(|name, st| {
        n += 1;
        if long {
            let mut m = [0u8; 10];
            kern_prot::mode_str(st.mode, &mut m);
            let when = if st.rom { alloc::string::String::from(tr!("    firmware", "    прошивка")) } else { fmt_mtime(st.mtime) };
            printf!("{} {:5} {:6} {} {}\n", core::str::from_utf8(&m).unwrap_or("?"), user_name(st.uid), st.len, when, name);
        } else {
            printf!("{:6} {}{}\n", st.len, name, if st.rom { "  (ro)" } else { "" });
        }
    });
    let (u, t, _) = tmpfs::usage();
    tr!(printf, "{} files, {} of {} B free\n", "{} файлов, свободно {} из {} Б\n", n, t - u, t);
}

pub fn date(args: &[&str]) {
    match args {
        ["-s", v] => {
            if let Err(e) = kern_prot::suser() {
                return printf!("date: {}\n", strerror(e));
            }
            match v.parse::<u64>() {
                Ok(t) => kern_time::settime(t),
                Err(_) => return tr!(printf, "date: -s expects a Unix timestamp in seconds\n", "date: -s ожидает Unix-время в секундах\n"),
            }
        }
        [] => {}
        _ => return tr!(printf, "usage: date [-s UNIX_TIME]\n", "usage: date [-s unix-время]\n"),
    }
    match kern_time::time_secs() {
        Some(t) => {
            let (y, mo, d, h, mi, s) = kern_time::civil(t);
            let tz = kern_time::tz_minutes();
            tr!(printf, "{:02} {} {} {:02}:{:02}:{:02} UTC{:+}\n", "{:02} {} {} г. {:02}:{:02}:{:02} UTC{:+}\n", d, kern_time::month(mo), y, h, mi, s, tz / 60);
        }
        None => tr!(printf,
            "Time unavailable. Connect to Wi-Fi to synchronize via SNTP.\n",
            "время неизвестно (оно приходит по SNTP после подключения к Wi-Fi)\n"),
    }
}

/// `kenv`: постоянные переменные во flash. Пароли и ключ Wi-Fi не показываются.
pub fn kenv_cmd(args: &[&str]) {
    let secret = |k: &str| k.starts_with("passwd.") || k.ends_with(".psk") || k.starts_with("ssh.");
    match args {
        [] => {
            for (k, v) in kenv::list("") {
                printf!("{}=\"{}\"\n", k, if secret(&k) { "********" } else { v.as_str() });
            }
        }
        ["-u", key] => {
            if let Err(e) = kern_prot::suser().and_then(|_| kenv::setenv(key, None)) {
                printf!("kenv: {}\n", strerror(e));
            }
        }
        [kv] if kv.contains('=') => {
            let (k, v) = kv.split_once('=').unwrap();
            if let Err(e) = kern_prot::suser().and_then(|_| kenv::setenv(k, Some(v))) {
                printf!("kenv: {}\n", strerror(e));
            }
        }
        [key] => match kenv::getenv(key) {
            Some(v) => printf!("{}\n", if secret(key) { "********" } else { v.as_str() }),
            None => tr!(printf, "kenv: {}: not set\n", "kenv: {}: не задано\n", key),
        },
        _ => tr!(printf, "usage: kenv [NAME[=VALUE]] | kenv -u NAME\n", "usage: kenv [имя[=значение]] | kenv -u имя\n"),
    }
}

/// Проверка «нужен root» для команд sh.
pub fn need_root(cmd: &str) -> bool {
    match kern_prot::suser() {
        Ok(()) => true,
        Err(_) => {
            tr!(printf, "{}: permission denied (try sudo {} …)\n", "{}: Operation not permitted (нужен root: sudo {} …)\n", cmd, cmd);
            false
        }
    }
}
