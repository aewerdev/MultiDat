//! Связь с платой по USB-Serial.
//!
//! Протокол MVP — построчный, поверх консоли sh (см. firmware/esp32/src/kern/loader.rs).
//! Позже его заменит мультиплексированный протокол mdat-proto из документа.

use mdat_lang::tr;
use crate::image::Image;
use anyhow::{bail, Context, Result};
use serialport::{SerialPort, SerialPortType};
use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

pub const BAUD: u32 = 115_200;

/// Известные USB-мосты и платы: CP210x, CH340, Raspberry Pi (RP2350), Espressif USB-JTAG.
const KNOWN_VIDS: &[u16] = &[0x10C4, 0x1A86, 0x2E8A, 0x303A];

pub fn list_ports() -> Result<Vec<String>> {
    let mut out = vec![];
    for p in serialport::available_ports()? {
        let desc = match &p.port_type {
            SerialPortType::UsbPort(u) => format!(
                "USB {:04x}:{:04x} {}",
                u.vid,
                u.pid,
                u.product.clone().unwrap_or_default()
            ),
            _ => tr!("non-USB", "не USB").into(),
        };
        out.push(format!("{:<32} {desc}", p.port_name));
    }
    Ok(out)
}

/// Имена портов, похожих на плату (cu.* на macOS), — для выбора в GUI.
/// Сначала известные USB-мосты.
pub fn port_names() -> Vec<String> {
    let mut v: Vec<(bool, String)> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.port_name.contains("/tty.") && !p.port_name.contains("Bluetooth"))
        .map(|p| (!matches!(&p.port_type, SerialPortType::UsbPort(u) if KNOWN_VIDS.contains(&u.vid)), p.port_name))
        .collect();
    v.sort();
    v.dedup();
    v.into_iter().map(|(_, n)| n).collect()
}

pub fn detect_port() -> Result<String> {
    let mut found: Vec<String> = serialport::available_ports()?
        .into_iter()
        .filter(|p| matches!(&p.port_type, SerialPortType::UsbPort(u) if KNOWN_VIDS.contains(&u.vid)))
        .map(|p| p.port_name)
        .collect();
    // На macOS у каждого устройства есть пара /dev/tty.* и /dev/cu.*; нужен cu.*.
    found.sort_by_key(|n| !n.contains("/cu."));
    found.dedup();
    found.into_iter().next().context(tr!("board not found. Connect it or specify -p PORT", "плата не найдена: подключите её или укажите -p PORT"))
}

#[derive(Debug, Clone)]
pub struct Slot {
    pub index: usize,
    pub state: String,
    pub text_base: u32,
    pub text_len: u32,
    pub data_base: u32,
    pub data_len: u32,
    /// Имя установленной программы (если есть).
    pub name: Option<String>,
}

pub struct Board {
    pub port: Box<dyn SerialPort>,
    rx: Vec<u8>,
}

impl Board {
    pub fn open(port: Option<&str>) -> Result<Self> {
        let name = match port {
            Some(p) => p.to_string(),
            None => detect_port()?,
        };
        let mut port = serialport::new(&name, BAUD)
            .timeout(Duration::from_millis(50))
            .open()
            .with_context(|| tr!(format, "could not open {name}", "не удалось открыть {name}"))?;
        // На ESP32-DevKit DTR/RTS управляют EN и IO0 через пару транзисторов:
        // EN тянется вниз (сброс), когда активен только RTS. Система при открытии
        // поднимает обе линии, поэтому снимаем сначала RTS, потом DTR — иначе
        // на мгновение останется один RTS, и плата перезагрузится (слоты в RAM
        // при этом теряются).
        let _ = port.write_request_to_send(false);
        let _ = port.write_data_terminal_ready(false);
        Ok(Self { port, rx: Vec::new() })
    }

    pub fn send_line(&mut self, s: &str) -> Result<()> {
        self.port.write_all(s.as_bytes())?;
        self.port.write_all(b"\r")?;
        self.port.flush()?;
        Ok(())
    }

    /// Читает одну строку (без \r\n). None — истёк таймаут.
    pub fn read_line(&mut self, timeout: Duration) -> Result<Option<String>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(pos) = self.rx.iter().position(|&c| c == b'\n') {
                let line: Vec<u8> = self.rx.drain(..=pos).collect();
                let s = String::from_utf8_lossy(&line);
                return Ok(Some(s.trim_end_matches(['\r', '\n']).trim_start_matches("# ").trim_start_matches("$ ").to_string()));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let mut buf = [0u8; 256];
            match self.port.read(&mut buf) {
                Ok(n) => self.rx.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::TimedOut => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Ждёт строку, удовлетворяющую `pred`. Строки, начинающиеся с "ERR", — ошибка.
    pub fn expect(&mut self, what: &str, timeout: Duration, pred: impl Fn(&str) -> bool) -> Result<String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(l) = self.read_line(deadline - Instant::now())? {
                if l.starts_with("ERR") {
                    tr!(bail, "board replied: {l}", "плата ответила: {l}");
                }
                if pred(&l) {
                    return Ok(l);
                }
            }
        }
        tr!(bail,
            "no response from the board (waiting for {what}). Is MultiDat installed? Try mdat console.",
            "нет ответа от платы (ждали {what}). Прошита ли MultiDat? Попробуйте `mdat console`.")
    }

    /// Сырые байты с порта (сначала — уже принятые). 0 — ничего за таймаут порта.
    pub fn read_raw(&mut self, buf: &mut [u8]) -> Result<usize> {
        if !self.rx.is_empty() {
            let n = self.rx.len().min(buf.len());
            buf[..n].copy_from_slice(&self.rx[..n]);
            self.rx.drain(..n);
            return Ok(n);
        }
        match self.port.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == ErrorKind::TimedOut => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    /// Выполнить встроенную команду sh и вернуть её вывод построчно
    /// (без эха команды). Конец вывода — приглашение `# `, после которого
    /// плата замолкает.
    pub fn query(&mut self, cmd: &str) -> Result<Vec<String>> {
        self.sync()?;
        self.send_line(cmd)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut quiet_since = Instant::now();
        let mut buf = [0u8; 512];
        loop {
            let n = match self.port.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::TimedOut => 0,
                Err(e) => return Err(e.into()),
            };
            if n > 0 {
                self.rx.extend_from_slice(&buf[..n]);
                quiet_since = Instant::now();
            }
            // Приглашение: `# ` у root, `$ ` у обычного пользователя.
            let at_prompt = [b"\n# ", b"\n$ "].iter().any(|p| self.rx.ends_with(*p));
            if at_prompt && quiet_since.elapsed() > Duration::from_millis(60) {
                break;
            }
            if Instant::now() > deadline {
                tr!(bail, "board did not finish command '{cmd}'", "плата не закончила вывод команды «{cmd}»");
            }
        }
        let text = String::from_utf8_lossy(&self.rx).replace('\r', "");
        self.rx.clear();
        let mut lines: Vec<String> = text.lines().map(|l| l.trim_start_matches("# ").trim_start_matches("$ ").to_string()).collect();
        // Эхо команды — первая строка; приглашение — последняя.
        if let Some(i) = lines.iter().position(|l| l.trim() == cmd) {
            lines.drain(..=i);
        }
        while lines.last().is_some_and(|l| l.trim().is_empty() || l.trim() == "#" || l.trim() == "$") {
            lines.pop();
        }
        Ok(lines)
    }

    /// Синхронизация с sh: дожидаемся отклика на уникальный маркер.
    pub fn sync(&mut self) -> Result<()> {
        // Сбрасываем недонабранную строку и всё, что накопилось.
        self.port.write_all(b"\x15")?; // Ctrl-U
        std::thread::sleep(Duration::from_millis(50));
        let _ = self.port.clear(serialport::ClearBuffer::Input);
        self.rx.clear();
        for _ in 0..3 {
            self.send_line("echo __MDAT_SYNC__")?;
            if self
                .expect(tr!("synchronization", "синхронизации"), Duration::from_millis(1500), |l| l == "__MDAT_SYNC__")
                .is_ok()
            {
                return Ok(());
            }
        }
        tr!(bail,
            "board not responding. Is MultiDat installed? Check mdat console.",
            "плата не отвечает. Прошита ли MultiDat? Проверьте `mdat console`.")
    }

    pub fn slots(&mut self) -> Result<Vec<Slot>> {
        self.sync()?;
        self.send_line("slots")?;
        let mut out = vec![];
        loop {
            let l = self.expect(tr!("slot list", "списка слотов"), Duration::from_secs(2), |l| l.starts_with("SLOT") || l == "END")?;
            if l == "END" {
                break;
            }
            out.push(parse_slot(&l).with_context(|| tr!(format, "could not parse '{l}'", "не разобрать строку «{l}»"))?);
        }
        Ok(out)
    }

    pub fn load(&mut self, slot: usize, img: &Image) -> Result<()> {
        self.sync()?;
        self.send_line(&format!("load {slot}"))?;
        self.expect("READY", Duration::from_secs(2), |l| l.starts_with("READY"))?;
        for (tag, bytes) in [("T", &img.text), ("D", &img.data)] {
            for (i, chunk) in bytes.chunks(64).enumerate() {
                let hex: String = chunk.iter().map(|b| format!("{b:02x}")).collect();
                self.send_line(&format!("{tag} {:x} {hex}", i * 64))?;
                self.expect(tr!("block acknowledgement", "подтверждения блока"), Duration::from_secs(2), |l| l == "K")?;
            }
        }
        self.send_line(&format!(
            "E {:x} {} {} {} {:08x} {}",
            img.entry,
            img.text.len(),
            img.data.len(),
            img.bss_len,
            img.crc32(),
            img.name
        ))?;
        self.expect("OK", Duration::from_secs(3), |l| l.starts_with("OK"))?;
        Ok(())
    }

    /// Передать файл в tmpfs платы (`put`).
    pub fn put(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        self.sync()?;
        self.send_line(&format!("put {name}"))?;
        let l = self.expect("READY", Duration::from_secs(2), |l| l.starts_with("READY") || l.starts_with("ERR"))?;
        if l.starts_with("ERR") {
            tr!(anyhow::bail, "board: {l}", "плата: {l}");
        }
        for chunk in bytes.chunks(96) {
            let hex: String = chunk.iter().map(|b| format!("{b:02x}")).collect();
            self.send_line(&format!("H {hex}"))?;
            let l = self.expect(tr!("block acknowledgement", "подтверждения блока"), Duration::from_secs(2), |l| l == "K" || l.starts_with("ERR"))?;
            if l.starts_with("ERR") {
                tr!(anyhow::bail, "board: {l}", "плата: {l}");
            }
        }
        self.send_line(&format!("E {} {:08x}", bytes.len(), crc32(bytes)))?;
        let l = self.expect("OK", Duration::from_secs(3), |l| l.starts_with("OK") || l.starts_with("ERR"))?;
        if l.starts_with("ERR") {
            tr!(anyhow::bail, "board: {l}", "плата: {l}");
        }
        Ok(())
    }

    pub fn exec(&mut self, slot: usize, args: &[String]) -> Result<()> {
        let mut cmd = format!("exec {slot}");
        for a in args {
            cmd.push(' ');
            cmd.push_str(a);
        }
        self.send_line(&cmd)
    }
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = !0u32;
    for &x in b {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

fn parse_slot(l: &str) -> Option<Slot> {
    // SLOT 0 free text=0x40090000/8192 data=0x3ffc0000/8192
    let mut it = l.split_whitespace();
    it.next()?;
    let index = it.next()?.parse().ok()?;
    let state = it.next()?.to_string();
    let (text_base, text_len) = parse_range(it.next()?.strip_prefix("text=")?)?;
    let (data_base, data_len) = parse_range(it.next()?.strip_prefix("data=")?)?;
    let name = it.next().map(str::to_string);
    Some(Slot { index, state, text_base, text_len, data_base, data_len, name })
}

fn parse_range(s: &str) -> Option<(u32, u32)> {
    let (a, l) = s.split_once('/')?;
    Some((u32::from_str_radix(a.strip_prefix("0x")?, 16).ok()?, l.parse().ok()?))
}
