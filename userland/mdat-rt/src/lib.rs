//! Среда выполнения программ MultiDat — аналог crt0 + тонкой libc.
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//! mdat_rt::entry!(main);
//! fn main(args: &str) -> i32 {
//!     mdat_rt::println!("Привет, {}!", args);
//!     0
//! }
//! ```

#![no_std]

pub use mdat_abi as abi;
use core::fmt;
use core::sync::atomic::{AtomicPtr, Ordering};
use mdat_abi::SysTable;

static SYS: AtomicPtr<SysTable> = AtomicPtr::new(core::ptr::null_mut());

#[doc(hidden)]
pub fn __init(sys: &'static SysTable) {
    SYS.store(sys as *const _ as *mut _, Ordering::Relaxed);
}

#[inline]
pub fn sys() -> &'static SysTable {
    // SAFETY: устанавливается в _start до вызова main.
    unsafe { &*SYS.load(Ordering::Relaxed) }
}

/// Точка входа: `entry!(main)`, где `fn main(args: &str) -> i32`.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text._start")]
        pub extern "C" fn _start(sys: &'static $crate::abi::SysTable, args: *const u8, len: usize) -> i32 {
            $crate::__init(sys);
            if sys.abi_version != $crate::abi::ABI_VERSION {
                $crate::eprintln!("kernel ABI {} != {}", sys.abi_version, $crate::abi::ABI_VERSION);
                return 126;
            }
            let a = unsafe { core::slice::from_raw_parts(args, len) };
            let a = core::str::from_utf8(a).unwrap_or("");
            let f: fn(&str) -> i32 = $main;
            f(a)
        }
    };
}

pub fn write(fd: i32, b: &[u8]) -> isize {
    (sys().write)(fd, b.as_ptr(), b.len())
}

pub fn exit(status: i32) -> ! {
    (sys().exit)(status)
}

pub fn getpid() -> i32 {
    (sys().getpid)()
}

pub fn getppid() -> i32 {
    (sys().getppid)()
}

/// Сон в миллисекундах. Err(EINTR) — прерван сигналом.
pub fn sleep_ms(ms: u32) -> Result<(), i32> {
    match (sys().msleep)(ms) {
        0 => Ok(()),
        e => Err(-e),
    }
}

pub fn yield_now() {
    (sys().sched_yield)()
}

pub fn uptime_ms() -> u64 {
    (sys().uptime_ms)()
}

pub fn kill(pid: i32, sig: i32) -> Result<(), i32> {
    match (sys().kill)(pid, sig) {
        0 => Ok(()),
        e => Err(-e),
    }
}

/// Прочитать строку с консоли. Ok(None) — EOF (^D).
pub fn read_line(buf: &mut [u8]) -> Result<Option<&str>, i32> {
    let n = (sys().read)(0, buf.as_mut_ptr(), buf.len());
    if n < 0 {
        return Err(-n as i32);
    }
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(core::str::from_utf8(&buf[..n as usize]).unwrap_or("")))
}

/// sysctlbyname: значение строкой.
pub fn sysctl<'a>(name: &str, out: &'a mut [u8]) -> Result<&'a str, i32> {
    let n = (sys().sysctl)(name.as_ptr(), name.len(), out.as_mut_ptr(), out.len());
    if n < 0 {
        return Err(-n as i32);
    }
    Ok(core::str::from_utf8(&out[..n as usize]).unwrap_or("?"))
}

pub struct Stdout(pub i32);

impl fmt::Write for Stdout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write(self.0, s.as_bytes());
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($a:tt)*) => {{ let _ = core::fmt::Write::write_fmt(&mut $crate::Stdout(1), format_args!($($a)*)); }};
}
#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($a:tt)*) => {{ $crate::print!($($a)*); $crate::print!("\n"); }};
}
#[macro_export]
macro_rules! eprintln {
    ($($a:tt)*) => {{
        let _ = core::fmt::Write::write_fmt(&mut $crate::Stdout(2), format_args!($($a)*));
        let _ = core::fmt::Write::write_str(&mut $crate::Stdout(2), "\n");
    }};
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    eprintln!("panic: {}", info);
    exit(101)
}
