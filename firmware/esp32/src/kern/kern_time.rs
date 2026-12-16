//! Время суток (`kern/kern_tc.c` в миниатюре): секунды Unix = момент загрузки
//! (узнаётся по SNTP или задаётся `date -s`) + время работы.

use super::with_kernel;
use core::sync::atomic::{AtomicU32, Ordering};

/// Unix-время момента загрузки; 0 — неизвестно.
static BOOTTIME: AtomicU32 = AtomicU32::new(0);
/// Часовой пояс, минуты к UTC (по умолчанию МСК).
static TZ_MIN: AtomicU32 = AtomicU32::new(180);

pub fn uptime_secs() -> u64 {
    with_kernel(|k| k.uptime_ms()) / 1000
}

/// Текущее Unix-время, если оно известно.
pub fn time_secs() -> Option<u64> {
    match BOOTTIME.load(Ordering::Relaxed) {
        0 => None,
        b => Some(b as u64 + uptime_secs()),
    }
}

/// Отметка для файлов: Unix-время или (если оно неизвестно) секунды с загрузки.
pub fn stamp() -> u32 {
    time_secs().unwrap_or_else(uptime_secs) as u32
}

pub fn settime(unix: u64) {
    BOOTTIME.store((unix - uptime_secs()) as u32, Ordering::Relaxed);
}

pub fn set_tz_minutes(m: i32) {
    TZ_MIN.store(m as u32, Ordering::Relaxed);
}

pub fn tz_minutes() -> i32 {
    TZ_MIN.load(Ordering::Relaxed) as i32
}

/// (год, месяц, день, час, минута, секунда) местного времени.
pub fn civil(unix: u64) -> (i32, u32, u32, u32, u32, u32) {
    let t = unix as i64 + tz_minutes() as i64 * 60;
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400) as u32;
    // Алгоритм Хиннанта days_from_civil, обратный.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + (m <= 2) as i64) as i32;
    (y, m, d, secs / 3600, secs / 60 % 60, secs % 60)
}

const MONTHS_RU: [&str; 12] = ["янв", "фев", "мар", "апр", "мая", "июн", "июл", "авг", "сен", "окт", "ноя", "дек"];

pub fn month(m: u32) -> &'static str {
    const MONTHS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let names = if mdat_lang::russian() { &MONTHS_RU } else { &MONTHS_EN };
    names[(m - 1) as usize]
}
