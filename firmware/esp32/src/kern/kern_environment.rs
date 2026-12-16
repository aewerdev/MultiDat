//! Постоянное окружение ядра (`kenv(9)` + `/etc` в одном): пары `ключ=значение`
//! в секторе flash, который переживает перезагрузку и перепрошивку ядра.
//!
//! Сектор — 4 КБ по адресу `KENV_FLASH_OFFSET` (раздел `nvs` стандартной
//! таблицы разделов; IDF NVS мы не используем). Формат:
//! `"MDKV" | u32 длина | u32 crc32 | текст "ключ=значение\n"…`.
//! В RAM — копия в куче ядра; запись — стереть сектор и записать заново.

use mdat_lang::tr;
use super::kern_exec::crc32_update;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use critical_section::Mutex;
use embedded_storage::nor_flash::NorFlash;
use embedded_storage::ReadStorage;
use esp_storage::FlashStorage;
use mdat_abi::errno::*;

const KENV_FLASH_OFFSET: u32 = 0x9000;
const SECTOR: usize = 4096;
const HDR: usize = 12;
const MAGIC: &[u8; 4] = b"MDKV";

struct Kenv {
    flash: Option<FlashStorage<'static>>,
    vars: Vec<(String, String)>,
}

static KENV: Mutex<RefCell<Kenv>> = Mutex::new(RefCell::new(Kenv { flash: None, vars: Vec::new() }));

fn crc(b: &[u8]) -> u32 {
    !crc32_update(!0, b)
}

/// Подключить flash и прочитать окружение (SYSINIT после кучи ядра).
pub fn kenv_init(flash: esp_hal::peripherals::FLASH<'static>) {
    let mut fs = FlashStorage::new(flash);
    let mut hdr = [0u8; HDR];
    let mut vars = Vec::new();
    if fs.read(KENV_FLASH_OFFSET, &mut hdr).is_ok() && &hdr[..4] == MAGIC {
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let want = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        if len <= SECTOR - HDR {
            let mut body = alloc::vec![0u8; len.next_multiple_of(4)];
            if fs.read(KENV_FLASH_OFFSET + HDR as u32, &mut body).is_ok() && crc(&body[..len]) == want {
                if let Ok(text) = core::str::from_utf8(&body[..len]) {
                    for line in text.lines() {
                        if let Some((k, v)) = line.split_once('=') {
                            vars.push((String::from(k), unescape(v)));
                        }
                    }
                }
            } else {
                tr!(crate::kprintf,
                    "kenv: CRC mismatch, starting with an empty environment\n",
                    "kenv: повреждён (crc), начинаю с пустого\n");
            }
        }
    }
    mdat_lang::set_russian(vars.iter().any(|(k, v)| k == "lang" && v == "ru"));
    let n = vars.len();
    critical_section::with(|cs| {
        let mut k = KENV.borrow_ref_mut(cs);
        k.flash = Some(fs);
        k.vars = vars;
    });
    tr!(crate::kprintf, "kenv: {} variables in flash (0x{:x})\n", "kenv: {} переменных во flash (0x{:x})\n", n, KENV_FLASH_OFFSET);
}

fn escape(v: &str) -> String {
    let mut s = String::new();
    for c in v.chars() {
        match c {
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            c => s.push(c),
        }
    }
    s
}

fn unescape(v: &str) -> String {
    let mut s = String::new();
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => s.push('\n'),
                Some(x) => s.push(x),
                None => {}
            }
        } else {
            s.push(c);
        }
    }
    s
}

pub fn getenv(key: &str) -> Option<String> {
    critical_section::with(|cs| KENV.borrow_ref(cs).vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
}

/// Все переменные с префиксом.
pub fn list(prefix: &str) -> Vec<(String, String)> {
    critical_section::with(|cs| KENV.borrow_ref(cs).vars.iter().filter(|(k, _)| k.starts_with(prefix)).cloned().collect())
}

/// Установить (`Some`) или удалить (`None`) переменную и записать сектор.
pub fn setenv(key: &str, val: Option<&str>) -> Result<(), i32> {
    if key.is_empty() || key.contains('=') || key.contains('\n') {
        return Err(EINVAL);
    }
    // Готовим образ сектора вне критической секции.
    let mut vars = critical_section::with(|cs| KENV.borrow_ref(cs).vars.clone());
    vars.retain(|(k, _)| k != key);
    if let Some(v) = val {
        vars.push((String::from(key), String::from(v)));
    }
    let mut text = String::new();
    for (k, v) in &vars {
        text.push_str(k);
        text.push('=');
        text.push_str(&escape(v));
        text.push('\n');
    }
    if text.len() > SECTOR - HDR {
        return Err(ENOSPC);
    }
    let mut img = Vec::with_capacity((HDR + text.len()).next_multiple_of(4));
    img.extend_from_slice(MAGIC);
    img.extend_from_slice(&(text.len() as u32).to_le_bytes());
    img.extend_from_slice(&crc(text.as_bytes()).to_le_bytes());
    img.extend_from_slice(text.as_bytes());
    while img.len() % 4 != 0 {
        img.push(0xff);
    }
    // Стереть сектор и записать образ (без 4-КБ буфера на стеке, как у Storage::write).
    let mut fs = critical_section::with(|cs| KENV.borrow_ref_mut(cs).flash.take()).ok_or(EIO)?;
    let r = NorFlash::erase(&mut fs, KENV_FLASH_OFFSET, KENV_FLASH_OFFSET + SECTOR as u32)
        .and_then(|_| NorFlash::write(&mut fs, KENV_FLASH_OFFSET, &img))
        .map_err(|_| EIO);
    critical_section::with(|cs| {
        let mut k = KENV.borrow_ref_mut(cs);
        k.flash = Some(fs);
        if r.is_ok() {
            k.vars = vars;
        }
    });
    r
}
