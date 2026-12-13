//! Куча пользовательских процессов (`kern/kern_malloc.c` в миниатюре).
//!
//! Одна статическая арена, first-fit, у каждого блока — владелец (PID).
//! При завершении процесса `exit1` освобождает все его блоки разом —
//! утечка в программе не переживает процесс. Лимит на процесс задаёт
//! `rctl -a user:0:memoryuse:deny=N`.
//!
//! Блок: заголовок 8 байт `{size | USED, owner}`, size кратен 8 и включает заголовок.

use super::param::HEAP_SIZE;
use core::cell::RefCell;
use critical_section::Mutex;

const USED: u32 = 1;
const HDR: usize = 8;

#[repr(C, align(8))]
struct Arena([u8; HEAP_SIZE]);
static mut ARENA: Arena = Arena([0; HEAP_SIZE]);

struct State {
    init: bool,
    allocs: u32,
    fails: u32,
}
static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State { init: false, allocs: 0, fails: 0 }));

fn base() -> *mut u8 {
    (&raw mut ARENA) as *mut u8
}

fn hdr(off: usize) -> (usize, bool, u16) {
    // SAFETY: off — начало блока внутри арены, выровнено на 8.
    unsafe {
        let p = base().add(off) as *const u32;
        let w = p.read();
        ((w & !7) as usize, w & USED != 0, p.add(1).read() as u16)
    }
}

fn set_hdr(off: usize, size: usize, used: bool, owner: u16) {
    // SAFETY: см. hdr.
    unsafe {
        let p = base().add(off) as *mut u32;
        p.write(size as u32 | used as u32);
        p.add(1).write(owner as u32);
    }
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    critical_section::with(|cs| {
        let mut s = STATE.borrow_ref_mut(cs);
        if !s.init {
            set_hdr(0, HEAP_SIZE, false, 0);
            s.init = true;
        }
        f(&mut s)
    })
}

/// Выделить `n` байт для процесса `pid` с лимитом `limit` байт на процесс.
/// Возвращает адрес (выровнен на 8).
pub fn alloc(n: u32, pid: u16, limit: u32) -> Option<u32> {
    let need = (n as usize).next_multiple_of(8) + HDR;
    if need > HEAP_SIZE {
        return None;
    }
    with(|s| {
        // Один проход: склеиваем соседние свободные, считаем расход процесса.
        let mut mine = 0usize;
        let mut found = None;
        let mut off = 0;
        while off < HEAP_SIZE {
            let (size, used, owner) = hdr(off);
            if used {
                if owner == pid {
                    mine += size;
                }
                off += size;
                continue;
            }
            let mut sz = size;
            while off + sz < HEAP_SIZE {
                let (s2, u2, _) = hdr(off + sz);
                if u2 {
                    break;
                }
                sz += s2;
            }
            if sz != size {
                set_hdr(off, sz, false, 0);
            }
            if found.is_none() && sz >= need {
                found = Some(off);
            }
            off += sz;
        }
        if limit != 0 && mine + need > limit as usize {
            s.fails += 1;
            return None;
        }
        let Some(off) = found else {
            s.fails += 1;
            return None;
        };
        let (size, _, _) = hdr(off);
        if size - need >= 16 {
            set_hdr(off + need, size - need, false, 0);
            set_hdr(off, need, true, pid);
        } else {
            set_hdr(off, size, true, pid);
        }
        s.allocs += 1;
        Some(base() as u32 + (off + HDR) as u32)
    })
}

/// Освободить блок. false — адрес не начало блока этого процесса.
pub fn free(addr: u32, pid: u16) -> bool {
    let b = base() as u32;
    if addr < b + HDR as u32 || addr >= b + HEAP_SIZE as u32 || (addr - b) % 8 != 0 {
        return false;
    }
    let off = (addr - b) as usize - HDR;
    with(|_| {
        // Проверяем, что off — действительно начало блока.
        let mut o = 0;
        while o < off {
            o += hdr(o).0;
        }
        if o != off {
            return false;
        }
        let (size, used, owner) = hdr(off);
        if !used || owner != pid {
            return false;
        }
        set_hdr(off, size, false, 0);
        true
    })
}

/// Освободить всё, что принадлежит процессу (из `exit1`).
pub fn free_all(pid: u16) -> usize {
    with(|_| {
        let mut n = 0;
        let mut off = 0;
        while off < HEAP_SIZE {
            let (size, used, owner) = hdr(off);
            if used && owner == pid {
                set_hdr(off, size, false, 0);
                n += size;
            }
            off += size;
        }
        n
    })
}

pub struct Stats {
    pub used: usize,
    pub free: usize,
    pub largest: usize,
    pub blocks: usize,
    pub allocs: u32,
    pub fails: u32,
}

pub fn stats() -> Stats {
    with(|s| {
        let mut st = Stats { used: 0, free: 0, largest: 0, blocks: 0, allocs: s.allocs, fails: s.fails };
        let mut off = 0;
        let mut run = 0;
        while off < HEAP_SIZE {
            let (size, used, _) = hdr(off);
            if used {
                st.used += size;
                st.blocks += 1;
                run = 0;
            } else {
                st.free += size;
                run += size;
                st.largest = st.largest.max(run);
            }
            off += size;
        }
        st.largest = st.largest.saturating_sub(HDR);
        st
    })
}

/// Сколько занимает процесс.
pub fn usage(pid: u16) -> usize {
    with(|_| {
        let mut n = 0;
        let mut off = 0;
        while off < HEAP_SIZE {
            let (size, used, owner) = hdr(off);
            if used && owner == pid {
                n += size;
            }
            off += size;
        }
        n
    })
}
