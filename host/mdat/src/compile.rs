//! Сборка программы в машинный код платы.
//!
//! Компилятор — rustc с бэкендом LLVM Xtensa (тулчейн `esp` от espup).
//! Программа связывается под адреса конкретного слота при установке:
//! так ядру не нужен перемещающий загрузчик ELF.

use mdat_lang::tr;
use crate::board::Slot;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET: &str = "xtensa-esp32-none-elf";

pub fn build(dir: &Path, slot: &Slot) -> Result<PathBuf> {
    let name = package_name(dir)?;
    let target_dir = dir.join("target").join(format!("slot{}", slot.index));
    std::fs::create_dir_all(&target_dir)?;
    let script = target_dir.join("mdat-slot.x");
    std::fs::write(&script, linker_script(slot))?;

    // Адреса слота — в RUSTFLAGS: cargo не следит за содержимым скрипта
    // компоновки, а смена флагов заставит его перекомпоновать программу,
    // когда слот переехал (новая версия ядра).
    let rustflags = format!(
        "-C link-arg=-T{} -C link-arg=-nostartfiles -C link-arg=-nostdlib -C link-arg=-Wl,--gc-sections \
         -C link-arg=-Wl,--defsym=__mdat_slot_text=0x{:08x} -C link-arg=-Wl,--defsym=__mdat_slot_data=0x{:08x}",
        script.display(),
        slot.text_base,
        slot.data_base
    );
    tr!(eprintln,
        "mdat: building {name} for slot {} (text 0x{:08x}, data 0x{:08x})",
        "mdat: сборка {name} под слот {} (text 0x{:08x}, data 0x{:08x})", slot.index, slot.text_base, slot.data_base);
    let mut cmd = Command::new("cargo");
    cmd.current_dir(dir)
        .args(["+esp", "build", "--release", "--target", TARGET])
        .arg("--target-dir")
        .arg(&target_dir)
        .env("RUSTFLAGS", rustflags);
    apply_esp_env(&mut cmd);
    let st = cmd.status().context(tr!("could not start cargo", "не удалось запустить cargo"))?;
    if !st.success() {
        tr!(bail, "build failed", "сборка не удалась");
    }
    Ok(target_dir.join(TARGET).join("release").join(name))
}

fn linker_script(s: &Slot) -> String {
    format!(
        r#"/* Сгенерировано mdat: программа для слота {idx}. */
ENTRY(_start)
MEMORY
{{
  ITEXT (RX) : ORIGIN = 0x{tb:08x}, LENGTH = {tl}
  DDATA (RW) : ORIGIN = 0x{db:08x}, LENGTH = {dl}
}}
SECTIONS
{{
  /* Литералы Xtensa (L32R) должны лежать до кода, который их читает. */
  .text : ALIGN(4)
  {{
    *(.literal .literal.*)
    KEEP(*(.text._start))
    *(.text .text.*)
    . = ALIGN(4);
  }} > ITEXT
  .rodata : ALIGN(4) {{ *(.rodata .rodata.*) . = ALIGN(4); }} > DDATA
  .data   : ALIGN(4) {{ *(.data .data.*) . = ALIGN(4); }} > DDATA
  .bss (NOLOAD) : ALIGN(4) {{ *(.bss .bss.* COMMON) . = ALIGN(4); }} > DDATA
  /DISCARD/ : {{ *(.eh_frame .eh_frame_hdr .comment .xtensa.info) }}
}}
"#,
        idx = s.index,
        tb = s.text_base,
        tl = s.text_len,
        db = s.data_base,
        dl = s.data_len
    )
}

pub fn package_name(dir: &Path) -> Result<String> {
    let toml = std::fs::read_to_string(dir.join("Cargo.toml")).context(tr!("no Cargo.toml in this directory", "в каталоге нет Cargo.toml"))?;
    for line in toml.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("name") {
            let v = rest.trim_start().strip_prefix('=').map(str::trim).unwrap_or("");
            return Ok(v.trim_matches('"').to_string());
        }
    }
    tr!(bail, "missing package name in Cargo.toml", "в Cargo.toml нет имени пакета")
}

/// espup пишет переменные окружения тулчейна в ~/export-esp.sh.
fn apply_esp_env(cmd: &mut Command) {
    let Some(home) = std::env::var_os("HOME") else { return };
    let Ok(text) = std::fs::read_to_string(Path::new(&home).join("export-esp.sh")) else { return };
    let path = std::env::var("PATH").unwrap_or_default();
    for line in text.lines() {
        if let Some((k, v)) = line.trim().strip_prefix("export ").and_then(|l| l.split_once('=')) {
            let v = v.trim().trim_matches('"').replace("$PATH", &path);
            cmd.env(k.trim(), v);
        }
    }
}
