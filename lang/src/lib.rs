//! Общий язык интерфейса MultiDat. На плате выбор не требует памяти в куче.
#![cfg_attr(not(feature = "host"), no_std)]

#[cfg(not(feature = "host"))]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(feature = "host"))]
static RUSSIAN: AtomicBool = AtomicBool::new(false);

#[cfg(not(feature = "host"))]
pub fn set_russian(enabled: bool) {
    RUSSIAN.store(enabled, Ordering::Relaxed);
}

#[cfg(not(feature = "host"))]
pub fn russian() -> bool {
    RUSSIAN.load(Ordering::Relaxed)
}

#[cfg(feature = "host")]
pub fn russian() -> bool {
    use std::sync::LazyLock;
    static RUSSIAN: LazyLock<bool> = LazyLock::new(|| {
        let lang = std::env::var("MDAT_LANG").unwrap_or_default();
        lang.split(['_', '-', '.']).next().is_some_and(|code| code.eq_ignore_ascii_case("ru"))
    });
    *RUSSIAN
}

pub fn code() -> &'static str {
    if russian() { "ru" } else { "en" }
}

/// Выбрать строку или вызвать макрос с локализованным литералом формата.
/// Компилятор проверяет аргументы обоих вариантов. Вычисляется только выбранный.
#[macro_export]
macro_rules! tr {
    ($en:literal, $ru:literal $(,)?) => {
        if $crate::russian() { $ru } else { $en }
    };
    ($($mac:ident)::+, $en:literal, $ru:literal $($args:tt)*) => {{
        if $crate::russian() {
            $($mac)::+!($ru $($args)*)
        } else {
            $($mac)::+!($en $($args)*)
        }
    }};
}
