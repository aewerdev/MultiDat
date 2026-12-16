//! Образ программы для слота: машинный код, данные, размер bss, точка входа.

use mdat_lang::tr;
use crate::board::Slot;
use anyhow::{bail, Context, Result};
use object::{Object, ObjectSection, SectionFlags, SectionKind};
use std::path::Path;

pub struct Image {
    pub name: String,
    pub entry: u32,
    /// Код (IRAM). Длина кратна 4: в IRAM ESP32 пишут только 32-битными словами.
    pub text: Vec<u8>,
    /// Инициализированные данные (.rodata + .data) в DRAM.
    pub data: Vec<u8>,
    pub bss_len: u32,
}

impl Image {
    pub fn from_elf(path: &Path, slot: &Slot) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| tr!(format, "file not found: {}", "нет файла {}", path.display()))?;
        let elf = object::File::parse(&*bytes).context(tr!("not an ELF file", "не ELF"))?;
        let in_text = |a: u64| a >= slot.text_base as u64 && a < (slot.text_base + slot.text_len) as u64;
        let in_data = |a: u64| a >= slot.data_base as u64 && a < (slot.data_base + slot.data_len) as u64;

        let mut text = vec![];
        let mut data = vec![];
        let mut data_mem_end = 0u64;
        // Берём размещаемые секции (SHF_ALLOC), а не PT_LOAD: компоновщик
        // выравнивает сегменты по странице 4 КБ, и их адреса вылезают за слот.
        for sec in elf.sections() {
            let SectionFlags::Elf { sh_flags } = sec.flags() else { continue };
            if sh_flags & object::elf::SHF_ALLOC as u64 == 0 || sec.size() == 0 {
                continue;
            }
            let (addr, memsz) = (sec.address(), sec.size());
            let nobits = sec.kind() == SectionKind::UninitializedData;
            let name = sec.name().unwrap_or("?").to_string();
            let (buf, base) = if in_text(addr) {
                if nobits {
                    tr!(bail, "section {name}: NOBITS in code region", "секция {name}: NOBITS в области кода");
                }
                (&mut text, slot.text_base as u64)
            } else if in_data(addr) {
                data_mem_end = data_mem_end.max(addr + memsz - slot.data_base as u64);
                if nobits {
                    continue;
                }
                (&mut data, slot.data_base as u64)
            } else {
                tr!(bail,
                    "section {name} at 0x{addr:x} is outside the slot. Rebuild the program for this slot.",
                    "секция {name} по адресу 0x{addr:x} вне слота — программа собрана не под этот слот");
            };
            let file = sec.data()?;
            let off = (addr - base) as usize;
            if buf.len() < off + file.len() {
                buf.resize(off + file.len(), 0);
            }
            buf[off..off + file.len()].copy_from_slice(file);
        }
        while text.len() % 4 != 0 {
            text.push(0);
        }
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let entry = elf.entry() as u32;
        if !in_text(entry as u64) {
            tr!(bail, "entry point 0x{entry:x} is outside the slot code region", "точка входа 0x{entry:x} вне кода слота");
        }
        if text.len() > slot.text_len as usize || data_mem_end > slot.data_len as u64 {
            tr!(bail,
                "program exceeds slot capacity: {} of {} B code, {} of {} B data",
                "программа не помещается в слот: код {} из {} Б, данные {} из {} Б",
                text.len(),
                slot.text_len,
                data_mem_end,
                slot.data_len
            );
        }
        let bss_len = (data_mem_end as usize).saturating_sub(data.len()) as u32;
        let name = path.file_name().unwrap().to_string_lossy().chars().take(15).collect();
        Ok(Self { name, entry, text, data, bss_len })
    }

    pub fn summary(&self) -> String {
        tr!(format,
            "{}: {} B code, {} B data, {} B bss, entry 0x{:08x}",
            "{}: код {} Б, данные {} Б, bss {} Б, вход 0x{:08x}",
            self.name,
            self.text.len(),
            self.data.len(),
            self.bss_len,
            self.entry
        )
    }

    /// CRC-32 (IEEE) по коду и данным — та же функция есть в ядре.
    pub fn crc32(&self) -> u32 {
        let mut c = !0u32;
        for &b in self.text.iter().chain(self.data.iter()) {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }
}
