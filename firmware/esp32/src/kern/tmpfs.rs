//! tmpfs — файлы в оперативной памяти (идея `fs/tmpfs` из NetBSD/FreeBSD).
//!
//! Плоский каталог, файлы лежат подряд в одном пуле; удаление сдвигает
//! остальные (компактификация). Дописывать можно только последний созданный
//! файл — этого хватает для `cat > f` и приёма файла с хоста (`put`).
//! Пока компилятор читает исходник, пул заблокирован (EBUSY на изменения).
//! Содержимое теряется при перезагрузке.
//!
//! У файла есть владелец, режим (`rwxr-xr-x`) и время изменения; права
//! проверяются здесь же (`vaccess`). Поверх — встроенные файлы только для
//! чтения из прошивки (romfs: `mtools.h`, примеры), владелец root.

use super::kern_prot::{self, vaccess, Access, UID_ROOT};
use super::param::{TMPFS_NFILES, TMPFS_SIZE};
use super::romfs;
use core::cell::RefCell;
use critical_section::Mutex;
use mdat_abi::errno::*;

pub const NAMELEN: usize = 24;

#[derive(Clone, Copy)]
struct Ent {
    name: [u8; NAMELEN],
    nlen: u8,
    off: u32,
    len: u32,
    uid: u16,
    mode: u16,
    mtime: u32,
}

const ENT0: Ent = Ent { name: [0; NAMELEN], nlen: 0, off: 0, len: 0, uid: 0, mode: 0o644, mtime: 0 };

/// Права нового файла: 0666 & ~umask(022).
const DEFMODE: u16 = 0o644;
pub const EROFS: i32 = 30;

fn rom(name: &str) -> Option<&'static [u8]> {
    romfs::files().iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
}

#[derive(Clone, Copy)]
pub struct Stat {
    pub uid: u16,
    pub mode: u16,
    pub mtime: u32,
    pub len: usize,
    pub rom: bool,
}

struct Fs {
    ents: [Ent; TMPFS_NFILES],
    n: usize,
    used: usize,
    locked: bool,
}

static FS: Mutex<RefCell<Fs>> = Mutex::new(RefCell::new(Fs { ents: [ENT0; TMPFS_NFILES], n: 0, used: 0, locked: false }));

#[repr(C, align(4))]
struct Pool([u8; TMPFS_SIZE]);
/// Пул — в dram2 (NOLOAD: содержимое до первой записи не важно, учёт — в `Fs`).
#[unsafe(link_section = ".dram2_uninit")]
static mut POOL: core::mem::MaybeUninit<Pool> = core::mem::MaybeUninit::uninit();

fn pool() -> *mut u8 {
    (&raw mut POOL) as *mut u8
}

fn with<R>(f: impl FnOnce(&mut Fs) -> R) -> R {
    critical_section::with(|cs| f(&mut FS.borrow_ref_mut(cs)))
}

impl Fs {
    fn find(&self, name: &str) -> Option<usize> {
        (0..self.n).find(|&i| &self.ents[i].name[..self.ents[i].nlen as usize] == name.as_bytes())
    }

    fn remove_at(&mut self, i: usize) {
        let e = self.ents[i];
        let (off, len) = (e.off as usize, e.len as usize);
        // SAFETY: диапазоны внутри пула.
        unsafe { core::ptr::copy(pool().add(off + len), pool().add(off), self.used - off - len) };
        self.used -= len;
        for k in 0..self.n {
            if self.ents[k].off as usize > off {
                self.ents[k].off -= len as u32;
            }
        }
        self.ents.copy_within(i + 1..self.n, i);
        self.n -= 1;
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAMELEN
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// Создать (или обнулить) файл; он становится последним — в него можно дописывать.
pub fn create(name: &str) -> Result<(), i32> {
    if !valid_name(name) {
        return Err(EINVAL);
    }
    if rom(name).is_some() {
        return Err(EROFS);
    }
    let me = kern_prot::curuid();
    let now = super::kern_time::stamp();
    with(|fs| {
        if fs.locked {
            return Err(EBUSY);
        }
        let mut keep = (me, DEFMODE);
        if let Some(i) = fs.find(name) {
            let e = fs.ents[i];
            vaccess(e.uid, e.mode, Access::Write)?;
            keep = (e.uid, e.mode);
            fs.remove_at(i);
        }
        if fs.n == TMPFS_NFILES {
            return Err(ENOSPC);
        }
        let mut e = ENT0;
        e.name[..name.len()].copy_from_slice(name.as_bytes());
        e.nlen = name.len() as u8;
        e.off = fs.used as u32;
        e.uid = keep.0;
        e.mode = keep.1;
        e.mtime = now;
        let n = fs.n;
        fs.ents[n] = e;
        fs.n += 1;
        Ok(())
    })
}

/// Дописать в файл (только в последний созданный).
pub fn append(name: &str, data: &[u8]) -> Result<(), i32> {
    with(|fs| {
        if fs.locked {
            return Err(EBUSY);
        }
        let i = fs.find(name).ok_or(ENOENT)?;
        let e = fs.ents[i];
        if (e.off + e.len) as usize != fs.used {
            return Err(EBUSY);
        }
        if fs.used + data.len() > TMPFS_SIZE {
            return Err(ENOSPC);
        }
        // SAFETY: в пределах пула.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), pool().add(fs.used), data.len()) };
        fs.used += data.len();
        fs.ents[i].len += data.len() as u32;
        fs.ents[i].mtime = super::kern_time::stamp();
        Ok(())
    })
}

pub fn remove(name: &str) -> Result<(), i32> {
    if rom(name).is_some() {
        return Err(EROFS);
    }
    let me = kern_prot::curuid();
    with(|fs| {
        if fs.locked {
            return Err(EBUSY);
        }
        let i = fs.find(name).ok_or(ENOENT)?;
        // Каталог общий, как /tmp с битом sticky: удаляет владелец или root.
        if me != UID_ROOT && fs.ents[i].uid != me {
            return Err(EPERM);
        }
        fs.remove_at(i);
        Ok(())
    })
}

/// Прочитать файл кусками (без замка на время обработки: копия по 64 байта).
pub fn read(name: &str, mut f: impl FnMut(&[u8])) -> Result<usize, i32> {
    if let Some(b) = rom(name) {
        for c in b.chunks(64) {
            f(c);
        }
        return Ok(b.len());
    }
    let st = stat(name)?;
    vaccess(st.uid, st.mode, Access::Read)?;
    let (off, len) = with(|fs| fs.find(name).map(|i| (fs.ents[i].off as usize, fs.ents[i].len as usize))).ok_or(ENOENT)?;
    let mut buf = [0u8; 64];
    let mut k = 0;
    while k < len {
        let n = (len - k).min(64);
        let ok = with(|fs| {
            // Файл мог сдвинуться/исчезнуть между кусками — проверяем.
            match fs.find(name) {
                Some(i) if fs.ents[i].off as usize == off && fs.ents[i].len as usize == len => {
                    // SAFETY: в пределах пула.
                    unsafe { core::ptr::copy_nonoverlapping(pool().add(off + k), buf.as_mut_ptr(), n) };
                    true
                }
                _ => false,
            }
        });
        if !ok {
            return Err(EIO);
        }
        f(&buf[..n]);
        k += n;
    }
    Ok(len)
}

/// Заблокировать пул и получить содержимое файла на время чтения (компилятор).
pub fn lock(name: &str) -> Result<&'static [u8], i32> {
    if let Some(b) = rom(name) {
        with(|fs| fs.locked = true);
        return Ok(b);
    }
    let st = stat(name)?;
    vaccess(st.uid, st.mode, Access::Read)?;
    with(|fs| {
        if fs.locked {
            return Err(EBUSY);
        }
        let i = fs.find(name).ok_or(ENOENT)?;
        fs.locked = true;
        let e = fs.ents[i];
        // SAFETY: пока locked, пул не меняется.
        Ok(unsafe { core::slice::from_raw_parts(pool().add(e.off as usize), e.len as usize) })
    })
}

pub fn unlock() {
    with(|fs| fs.locked = false);
}

pub fn exists(name: &str) -> bool {
    rom(name).is_some() || with(|fs| fs.find(name).is_some())
}

pub fn stat(name: &str) -> Result<Stat, i32> {
    if let Some(b) = rom(name) {
        return Ok(Stat { uid: UID_ROOT, mode: 0o444, mtime: 0, len: b.len(), rom: true });
    }
    with(|fs| {
        let e = fs.ents[fs.find(name).ok_or(ENOENT)?];
        Ok(Stat { uid: e.uid, mode: e.mode, mtime: e.mtime, len: e.len as usize, rom: false })
    })
}

/// chmod(2): владелец или root.
pub fn chmod(name: &str, mode: u16) -> Result<(), i32> {
    if rom(name).is_some() {
        return Err(EROFS);
    }
    let me = kern_prot::curuid();
    with(|fs| {
        let i = fs.find(name).ok_or(ENOENT)?;
        if me != UID_ROOT && fs.ents[i].uid != me {
            return Err(EPERM);
        }
        fs.ents[i].mode = mode & 0o777;
        Ok(())
    })
}

/// chown(2): только root.
pub fn chown(name: &str, uid: u16) -> Result<(), i32> {
    if rom(name).is_some() {
        return Err(EROFS);
    }
    kern_prot::suser()?;
    with(|fs| {
        let i = fs.find(name).ok_or(ENOENT)?;
        fs.ents[i].uid = uid;
        Ok(())
    })
}

/// touch(1): обновить время изменения или создать пустой файл.
pub fn touch(name: &str) -> Result<(), i32> {
    if rom(name).is_some() {
        return Err(EROFS);
    }
    let now = super::kern_time::stamp();
    let me = kern_prot::curuid();
    let r = with(|fs| {
        let i = fs.find(name)?;
        let e = fs.ents[i];
        Some(if me == e.uid || vaccess(e.uid, e.mode, Access::Write).is_ok() {
            fs.ents[i].mtime = now;
            Ok(())
        } else {
            Err(EACCES)
        })
    });
    match r {
        Some(r) => r,
        None => create(name),
    }
}

/// Обход каталога: (имя, сведения). Сначала встроенные файлы.
pub fn list_stat(mut f: impl FnMut(&str, Stat)) {
    for (n, b) in romfs::files() {
        f(n, Stat { uid: UID_ROOT, mode: 0o444, mtime: 0, len: b.len(), rom: true });
    }
    for i in 0..TMPFS_NFILES {
        let mut nm = [0u8; NAMELEN];
        let r = with(|fs| {
            if i >= fs.n {
                return None;
            }
            let e = fs.ents[i];
            nm[..e.nlen as usize].copy_from_slice(&e.name[..e.nlen as usize]);
            Some((e.nlen as usize, Stat { uid: e.uid, mode: e.mode, mtime: e.mtime, len: e.len as usize, rom: false }))
        });
        let Some((nl, st)) = r else { break };
        f(core::str::from_utf8(&nm[..nl]).unwrap_or("?"), st);
    }
}

/// Обход каталога: (имя, размер).
pub fn list(mut f: impl FnMut(&str, usize)) {
    list_stat(|n, st| f(n, st.len))
}

/// (занято, всего, файлов).
pub fn usage() -> (usize, usize, usize) {
    with(|fs| (fs.used, TMPFS_SIZE, fs.n))
}
