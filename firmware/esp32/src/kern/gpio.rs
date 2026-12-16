//! GPIO для программ (`pinMode`/`digitalWrite`/`digitalRead` из `<mtools.h>`).
//!
//! Вывод берётся у esp-hal по номеру (`AnyPin::steal`) и держится в таблице
//! как `Flex`: режим можно менять на лету, как в Arduino. Выводы консоли
//! (1, 3) и флеш-памяти (6..11) недоступны — их порча роняет систему.

use esp_hal::gpio::{AnyPin, Flex, InputConfig, Level, OutputConfig, Pull};
use mdat_abi::errno::{EINVAL, EPERM};

pub const NPINS: usize = 40;

pub const INPUT: i32 = 0;
pub const OUTPUT: i32 = 1;
pub const INPUT_PULLUP: i32 = 2;
pub const INPUT_PULLDOWN: i32 = 3;

static mut PINS: [Option<Flex<'static>>; NPINS] = [const { None }; NPINS];

/// Вывод существует и не занят системой.
pub fn usable(pin: i32) -> bool {
    (0..NPINS as i32).contains(&pin) && !matches!(pin, 1 | 3 | 6..=11 | 20 | 24 | 28..=31)
}

/// GPIO 34..39 у ESP32 — только вход.
fn input_only(pin: i32) -> bool {
    (34..=39).contains(&pin)
}

fn slot(pin: i32) -> &'static mut Option<Flex<'static>> {
    // SAFETY: одноядерная система; вызовы — из контекста процесса под
    // критической секцией (см. `with_pin`).
    unsafe { &mut (*(&raw mut PINS))[pin as usize] }
}

fn with_pin<R>(pin: i32, f: impl FnOnce(&mut Flex<'static>) -> R) -> Result<R, i32> {
    if !usable(pin) {
        return Err(EPERM);
    }
    critical_section::with(|_| {
        let s = slot(pin);
        if s.is_none() {
            // SAFETY: номер проверен; других владельцев у вывода нет.
            *s = Some(Flex::new(unsafe { AnyPin::steal(pin as u8) }));
        }
        Ok(f(s.as_mut().unwrap()))
    })
}

pub fn pin_mode(pin: i32, mode: i32) -> i32 {
    if mode == OUTPUT && input_only(pin) {
        return -EINVAL;
    }
    let r = with_pin(pin, |p| match mode {
        OUTPUT => {
            p.apply_output_config(&OutputConfig::default());
            p.set_input_enable(true);
            p.set_output_enable(true);
            0
        }
        INPUT | INPUT_PULLUP | INPUT_PULLDOWN => {
            let pull = match mode {
                INPUT_PULLUP => Pull::Up,
                INPUT_PULLDOWN => Pull::Down,
                _ => Pull::None,
            };
            p.set_output_enable(false);
            p.apply_input_config(&InputConfig::default().with_pull(pull));
            p.set_input_enable(true);
            0
        }
        _ => -EINVAL,
    });
    r.unwrap_or_else(|e| -e)
}

pub fn digital_write(pin: i32, v: i32) -> i32 {
    if input_only(pin) {
        return -EINVAL;
    }
    with_pin(pin, |p| {
        p.set_level(if v != 0 { Level::High } else { Level::Low });
        0
    })
    .unwrap_or_else(|e| -e)
}

pub fn digital_read(pin: i32) -> i32 {
    with_pin(pin, |p| p.is_high() as i32).unwrap_or_else(|e| -e)
}
