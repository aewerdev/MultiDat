//! tmpfs — файлы в оперативной памяти (идея `fs/tmpfs` из NetBSD/FreeBSD).
//!
//! Плоский каталог, файлы лежат подряд в одном пуле; удаление сдвигает
//! остальные (компактификация). Дописывать можно только последний созданный
//! файл — этого хватает для `cat > f` и приёма файла с хоста (`put`).
//! Пока компилятор читает исходник, пул заблокирован (EBUSY на изменения).
//! Содержимое теряется при перезагрузке.

use super::param::{TMPFS_NFILES, TMPFS_SIZE};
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
}

const ENT0: Ent = Ent { name: [0; NAMELEN], nlen: 0, off: 0, len: 0 };

struct Fs {
    ents: [Ent; TMPFS_NFILES],
    n: usize,
    used: usize,
    locked: bool,
}

static FS: Mutex<RefCell<Fs>> = Mutex::new(RefCell::new(Fs { ents: [ENT0; TMPFS_NFILES], n: 0, used: 0, locked: false }));

#[repr(C, align(4))]
struct Pool([u8; TMPFS_SIZE]);
static mut POOL: Pool = Pool([0; TMPFS_SIZE]);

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
    with(|fs| {
        if fs.locked {
            return Err(EBUSY);
        }
        if let Some(i) = fs.find(name) {
            fs.remove_at(i);
        }
        if fs.n == TMPFS_NFILES {
            return Err(ENOSPC);
        }
        let mut e = ENT0;
        e.name[..name.len()].copy_from_slice(name.as_bytes());
        e.nlen = name.len() as u8;
        e.off = fs.used as u32;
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
        Ok(())
    })
}

pub fn remove(name: &str) -> Result<(), i32> {
    with(|fs| {
        if fs.locked {
            return Err(EBUSY);
        }
        let i = fs.find(name).ok_or(ENOENT)?;
        fs.remove_at(i);
        Ok(())
    })
}

/// Прочитать файл кусками (без замка на время обработки: копия по 64 байта).
pub fn read(name: &str, mut f: impl FnMut(&[u8])) -> Result<usize, i32> {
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
    with(|fs| fs.find(name).is_some())
}

/// Обход каталога: (имя, размер).
pub fn list(mut f: impl FnMut(&str, usize)) {
    for i in 0..TMPFS_NFILES {
        let mut nm = [0u8; NAMELEN];
        let r = with(|fs| {
            if i >= fs.n {
                return None;
            }
            let e = fs.ents[i];
            nm[..e.nlen as usize].copy_from_slice(&e.name[..e.nlen as usize]);
            Some((e.nlen as usize, e.len as usize))
        });
        let Some((nl, len)) = r else { break };
        f(core::str::from_utf8(&nm[..nl]).unwrap_or("?"), len);
    }
}

/// (занято, всего, файлов).
pub fn usage() -> (usize, usize, usize) {
    with(|fs| (fs.used, TMPFS_SIZE, fs.n))
}
