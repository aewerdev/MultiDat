//! Учётные записи и полномочия (`kern/kern_prot.c` + `/etc/master.passwd`).
//!
//! Пользователей двое, как в минимальной установке BSD: `root` (uid 0) и
//! обычный `user` (uid 1000, группа wheel — может sudo). Пароли хранятся во
//! flash (kenv `passwd.<имя>`) как `соль$sha256(соль|пароль)` в hex; пока
//! пароль не задан, действует пароль по умолчанию [`DEFAULT_PASSWORD`].

use super::kern_environment as kenv;
use super::with_kernel;
use alloc::string::String;
use mdat_abi::errno::*;
use sha2::{Digest, Sha256};

pub const UID_ROOT: u16 = 0;
pub const UID_USER: u16 = 1000;
pub const DEFAULT_PASSWORD: &str = "multidat";

pub struct User {
    pub name: &'static str,
    pub uid: u16,
    pub gecos: &'static str,
    pub home: &'static str,
}

pub static USERS: &[User] = &[
    User { name: "root", uid: UID_ROOT, gecos: "Charlie &", home: "/root" },
    User { name: "user", uid: UID_USER, gecos: "MultiDat User", home: "/home/user" },
];

pub fn user_by_name(name: &str) -> Option<&'static User> {
    USERS.iter().find(|u| u.name == name)
}

pub fn user_name(uid: u16) -> &'static str {
    USERS.iter().find(|u| u.uid == uid).map(|u| u.name).unwrap_or("?")
}

/// uid текущего процесса.
pub fn curuid() -> u16 {
    with_kernel(|k| k.cur().uid)
}

/// `suser(9)`: текущий процесс — root?
pub fn suser() -> Result<(), i32> {
    if curuid() == UID_ROOT {
        Ok(())
    } else {
        Err(EPERM)
    }
}

/// Сменить uid текущего процесса (sudo/su — только из sh, ядро доверяет ему).
pub fn setuid_cur(uid: u16) {
    with_kernel(|k| {
        let i = k.curproc;
        k.procs[i].uid = uid;
    });
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = core::fmt::Write::write_fmt(&mut s, format_args!("{:02x}", x));
    }
    s
}

fn hash(salt: &str, pwd: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b"|");
    h.update(pwd.as_bytes());
    // Растяжение ключа: 2000 раундов — ощутимо для перебора, незаметно для входа.
    let mut d = h.finalize();
    for _ in 0..2000 {
        d = Sha256::digest(d);
    }
    hex(&d)
}

/// Проверить пароль пользователя (сравнение за постоянное время).
pub fn check_password(name: &str, pwd: &str) -> bool {
    let Some(stored) = kenv::getenv(&alloc::format!("passwd.{}", name)) else {
        return user_by_name(name).is_some() && pwd == DEFAULT_PASSWORD;
    };
    let Some((salt, want)) = stored.split_once('$') else { return false };
    let got = hash(salt, pwd);
    got.len() == want.len() && got.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

/// Задан ли пароль явно (иначе — пароль по умолчанию).
pub fn has_password(name: &str) -> bool {
    kenv::getenv(&alloc::format!("passwd.{}", name)).is_some()
}

pub fn set_password(name: &str, pwd: &str) -> Result<(), i32> {
    if user_by_name(name).is_none() {
        return Err(ENOENT);
    }
    let r = esp_hal::rng::Rng::new();
    let salt = alloc::format!("{:08x}{:08x}", r.random(), r.random());
    let v = alloc::format!("{}${}", salt, hash(&salt, pwd));
    kenv::setenv(&alloc::format!("passwd.{}", name), Some(&v))
}

// ---------------------------------------------------------------- права файлов

pub const S_IRUSR: u16 = 0o400;
pub const S_IWUSR: u16 = 0o200;
pub const S_IXUSR: u16 = 0o100;

#[derive(Clone, Copy)]
pub enum Access {
    Read,
    Write,
    Exec,
}

/// `vaccess(9)`: проверка прав к объекту владельца `uid` с режимом `mode`.
/// Групп нет: всё, кроме владельца, — «прочие».
pub fn vaccess(uid: u16, mode: u16, want: Access) -> Result<(), i32> {
    let me = curuid();
    if me == UID_ROOT {
        // root может всё, но исполнять — только если x есть хоть у кого-то.
        return match want {
            Access::Exec if mode & 0o111 == 0 => Err(EACCES),
            _ => Ok(()),
        };
    }
    let shift = if me == uid { 6 } else { 0 };
    let bit = match want {
        Access::Read => 4,
        Access::Write => 2,
        Access::Exec => 1,
    } << shift;
    if mode & bit != 0 {
        Ok(())
    } else {
        Err(EACCES)
    }
}

/// `-rwxr-xr-x` для ls -l.
pub fn mode_str(mode: u16, out: &mut [u8; 10]) {
    out[0] = b'-';
    let chars = *b"rwxrwxrwx";
    for i in 0..9 {
        out[1 + i] = if mode & (0o400 >> i) != 0 { chars[i] } else { b'-' };
    }
}

/// chmod: восьмеричный режим (`644`) или символьный (`u+x`, `go-w`, `a=r`, `+x`).
pub fn parse_mode(spec: &str, old: u16) -> Option<u16> {
    if !spec.is_empty() && spec.bytes().all(|c| (b'0'..=b'7').contains(&c)) {
        let m = u16::from_str_radix(spec, 8).ok()?;
        return (m <= 0o777).then_some(m);
    }
    let mut mode = old;
    for clause in spec.split(',') {
        let b = clause.as_bytes();
        let mut i = 0;
        let mut who = 0u16;
        while i < b.len() && matches!(b[i], b'u' | b'g' | b'o' | b'a') {
            who |= match b[i] {
                b'u' => 0o700,
                b'g' => 0o070,
                b'o' => 0o007,
                _ => 0o777,
            };
            i += 1;
        }
        if who == 0 {
            who = 0o777;
        }
        let op = *b.get(i)?;
        if !matches!(op, b'+' | b'-' | b'=') {
            return None;
        }
        i += 1;
        let mut perm = 0u16;
        for &c in &b[i..] {
            perm |= match c {
                b'r' => 0o444,
                b'w' => 0o222,
                b'x' => 0o111,
                _ => return None,
            };
        }
        let bits = perm & who;
        mode = match op {
            b'+' => mode | bits,
            b'-' => mode & !bits,
            _ => (mode & !who) | bits,
        };
    }
    Some(mode)
}
