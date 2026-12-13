//! mdat — хост-утилита MultiDat.
//!
//! Собирает программы под слот памяти платы (связывание при установке),
//! загружает их по USB-Serial, запускает и подключает консоль.

mod console;

use mdat::{board, compile, image};

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

const USAGE: &str = "\
mdat — хост-утилита MultiDat

Использование:
  mdat ports                       список последовательных портов
  mdat console   [-p PORT]         консоль платы (выход: Ctrl-])
  mdat slots     [-p PORT]         слоты программ на плате
  mdat build DIR --slot N [-p PORT] собрать программу под слот N
  mdat run   DIR [ARGS...] [-p PORT] [--slot N] [--detach]
                                   собрать, загрузить и запустить
  mdat put FILE [NAME] [-p PORT]   положить файл в tmpfs платы
  mdat cc  FILE.c [ARGS...] [-p PORT] [--detach]
                                   передать исходник, скомпилировать на плате
                                   компилятором RCC и запустить
  mdat flash [-p PORT] [ELF]       прошить ядро MultiDat (через espflash)
";

struct Args {
    cmd: String,
    port: Option<String>,
    slot: Option<usize>,
    detach: bool,
    positional: Vec<String>,
}

fn parse_args() -> Result<Args> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().unwrap_or_default();
    let mut a = Args { cmd, port: None, slot: None, detach: false, positional: vec![] };
    while let Some(s) = it.next() {
        match s.as_str() {
            "-p" | "--port" => a.port = Some(it.next().context("после -p нужен порт")?),
            "--slot" => a.slot = Some(it.next().context("после --slot нужен номер")?.parse()?),
            "--detach" => a.detach = true,
            _ => a.positional.push(s),
        }
    }
    Ok(a)
}

fn main() {
    if let Err(e) = real_main() {
        eprintln!("mdat: ошибка: {e:#}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<()> {
    let a = parse_args()?;
    match a.cmd.as_str() {
        "ports" => {
            for p in board::list_ports()? {
                println!("{p}");
            }
            Ok(())
        }
        "console" => {
            let mut b = board::Board::open(a.port.as_deref())?;
            console::attach(&mut b, false).map(|_| ())
        }
        "slots" => {
            let mut b = board::Board::open(a.port.as_deref())?;
            for s in b.slots()? {
                println!(
                    "слот {}: {:<5} text 0x{:08x} ({} Б)  data 0x{:08x} ({} Б)",
                    s.index, s.state, s.text_base, s.text_len, s.data_base, s.data_len
                );
            }
            Ok(())
        }
        "build" => {
            let dir = dir_arg(&a)?;
            let n = a.slot.context("укажите --slot N")?;
            let mut b = board::Board::open(a.port.as_deref())?;
            let slot = b.slots()?.into_iter().find(|s| s.index == n).context("нет такого слота")?;
            let elf = compile::build(&dir, &slot)?;
            let img = image::Image::from_elf(&elf, &slot)?;
            println!("{}", img.summary());
            Ok(())
        }
        "run" => {
            let dir = dir_arg(&a)?;
            let mut b = board::Board::open(a.port.as_deref())?;
            let slots = b.slots()?;
            let slot = match a.slot {
                Some(n) => slots.into_iter().find(|s| s.index == n).context("нет такого слота")?,
                None => pick_slot(slots, &compile::package_name(&dir)?)?,
            };
            let elf = compile::build(&dir, &slot)?;
            let img = image::Image::from_elf(&elf, &slot)?;
            eprintln!("mdat: {}", img.summary());
            b.load(slot.index, &img)?;
            eprintln!("mdat: загружено в слот {}, запуск…", slot.index);
            b.exec(slot.index, &a.positional[1..])?;
            if a.detach {
                return Ok(());
            }
            let status = console::attach(&mut b, true)?;
            if let Some(s) = status {
                std::process::exit(s);
            }
            Ok(())
        }
        "put" | "cc" => {
            let file = PathBuf::from(a.positional.first().context("укажите файл")?);
            let bytes = std::fs::read(&file).with_context(|| format!("не прочитать {}", file.display()))?;
            let base = file.file_name().and_then(|n| n.to_str()).context("имя файла")?.to_string();
            let name = if a.cmd == "put" { a.positional.get(1).cloned().unwrap_or(base) } else { base };
            let mut b = board::Board::open(a.port.as_deref())?;
            b.put(&name, &bytes)?;
            eprintln!("mdat: {} → tmpfs:{} ({} Б)", file.display(), name, bytes.len());
            if a.cmd == "put" {
                return Ok(());
            }
            let mut cmd = format!("rcc {name} -r");
            for x in &a.positional[1..] {
                cmd.push(' ');
                cmd.push_str(x);
            }
            b.send_line(&cmd)?;
            if a.detach {
                return Ok(());
            }
            let status = console::attach(&mut b, true)?;
            if let Some(s) = status {
                std::process::exit(s);
            }
            Ok(())
        }
        "sh" => {
            let mut b = board::Board::open(a.port.as_deref())?;
            for l in b.query(&a.positional.join(" "))? {
                println!("{l}");
            }
            Ok(())
        }
        "flash" => {
            let elf = a.positional.first().map(PathBuf::from).unwrap_or_else(default_firmware);
            let port = match a.port {
                Some(p) => p,
                None => board::detect_port()?,
            };
            let st = std::process::Command::new("espflash")
                .args(["flash", "--chip", "esp32", "--port", &port])
                .arg(&elf)
                .status()
                .context("не удалось запустить espflash (cargo install espflash)")?;
            if !st.success() {
                bail!("espflash завершился с ошибкой");
            }
            Ok(())
        }
        _ => {
            eprint!("{USAGE}");
            if a.cmd.is_empty() || a.cmd == "help" || a.cmd == "-h" {
                Ok(())
            } else {
                bail!("неизвестная команда «{}»", a.cmd)
            }
        }
    }
}

fn dir_arg(a: &Args) -> Result<PathBuf> {
    let d = a.positional.first().context("укажите каталог проекта программы")?;
    let p = Path::new(d).canonicalize().with_context(|| format!("нет каталога {d}"))?;
    Ok(p)
}

fn default_firmware() -> PathBuf {
    // host/mdat/ -> ../../firmware/esp32/...
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../firmware/esp32/target/xtensa-esp32-none-elf/release/multidat")
}

/// Слот для `run`: тот, где уже стоит эта программа, иначе свободный, иначе
/// любой не занятый процессом (его содержимое будет заменено).
fn pick_slot(slots: Vec<board::Slot>, name: &str) -> Result<board::Slot> {
    let short: String = name.chars().take(15).collect();
    let same = slots.iter().position(|s| s.state != "busy" && s.name.as_deref() == Some(short.as_str()));
    let free = slots.iter().position(|s| s.state == "free");
    let ready = slots.iter().position(|s| s.state == "ready");
    let i = same.or(free).or(ready).context("все слоты заняты работающими программами (ps, kill)")?;
    Ok(slots.into_iter().nth(i).unwrap())
}
