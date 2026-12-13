//! Системные вызовы (`kern/sys_generic.c`, `kern/init_sysent.c`).
//! Таблица `SYSENT` передаётся программе первым аргументом `_start`.

use super::kern_synch::{pause_ms, yield_cpu};
use super::{kern_exit, kern_sysctl, tty, with_kernel};
use mdat_abi::errno::*;
use mdat_abi::{SysTable, ABI_VERSION};

pub static SYSENT: SysTable = SysTable {
    abi_version: ABI_VERSION,
    write: sys_write,
    read: sys_read,
    exit: sys_exit,
    getpid: sys_getpid,
    getppid: sys_getppid,
    msleep: sys_msleep,
    sched_yield: sys_sched_yield,
    uptime_ms: sys_uptime_ms,
    sysctl: sys_sysctl,
    kill: sys_kill,
};

/// Проверка указателя пользователя: в DRAM/IRAM ESP32 (защиты памяти пока нет —
/// это «copyin» без MMU: отсекаем хотя бы явный мусор).
fn useracc(ptr: usize, len: usize) -> bool {
    let end = match ptr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    let dram = 0x3FFA_E000..=0x4000_0000;
    let drom = 0x3F40_0000..=0x3F80_0000;
    (dram.contains(&ptr) && dram.contains(&end)) || (drom.contains(&ptr) && drom.contains(&end)) || len == 0
}

extern "C" fn sys_write(fd: i32, buf: *const u8, len: usize) -> isize {
    if fd != 1 && fd != 2 {
        return -(EBADF as isize);
    }
    if !useracc(buf as usize, len) {
        return -(EINVAL as isize);
    }
    // SAFETY: диапазон проверен выше.
    let s = unsafe { core::slice::from_raw_parts(buf, len) };
    tty::tty_write(s);
    len as isize
}

extern "C" fn sys_read(fd: i32, buf: *mut u8, len: usize) -> isize {
    if fd != 0 {
        return -(EBADF as isize);
    }
    if !useracc(buf as usize, len) {
        return -(EINVAL as isize);
    }
    // SAFETY: диапазон проверен выше.
    let out = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    match tty::ttread(out, 0) {
        Ok(Some(n)) => n as isize,
        Ok(None) => 0,
        Err(e) => -(e as isize),
    }
}

extern "C" fn sys_exit(status: i32) -> ! {
    kern_exit::exit(status)
}

extern "C" fn sys_getpid() -> i32 {
    with_kernel(|k| k.cur().pid as i32)
}

extern "C" fn sys_getppid() -> i32 {
    with_kernel(|k| k.cur().ppid as i32)
}

extern "C" fn sys_msleep(ms: u32) -> i32 {
    -pause_ms(ms, true)
}

extern "C" fn sys_sched_yield() {
    yield_cpu()
}

extern "C" fn sys_uptime_ms() -> u64 {
    with_kernel(|k| k.uptime_ms())
}

extern "C" fn sys_sysctl(name: *const u8, name_len: usize, out: *mut u8, out_len: usize) -> isize {
    if !useracc(name as usize, name_len) || !useracc(out as usize, out_len) {
        return -(EINVAL as isize);
    }
    let name = unsafe { core::slice::from_raw_parts(name, name_len) };
    let Ok(name) = core::str::from_utf8(name) else { return -(EINVAL as isize) };
    let out = unsafe { core::slice::from_raw_parts_mut(out, out_len) };
    match kern_sysctl::sysctl_get(name) {
        Ok(v) => {
            let b = v.as_bytes();
            let n = b.len().min(out.len());
            out[..n].copy_from_slice(&b[..n]);
            n as isize
        }
        Err(e) => -(e as isize),
    }
}

extern "C" fn sys_kill(pid: i32, sig: i32) -> i32 {
    match with_kernel(|k| k.kill(pid, sig)) {
        Ok(()) => 0,
        Err(e) => -e,
    }
}
