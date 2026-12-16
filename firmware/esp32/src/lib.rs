//! Ядро MultiDat для ESP32.
//!
//! Архитектура позаимствована у 4.4BSD → FreeBSD/NetBSD:
//! `struct proc` и таблица процессов, планировщик 4BSD (`sched_4bsd`),
//! `tsleep`/`wakeup`, `hardclock`/`schedcpu`, сигналы, `sysctl`, лимиты в духе
//! `rctl(8)`, `msgbuf`/`dmesg`, упорядоченная инициализация через SYSINIT.
//! Машинно-зависимая часть — в `kern::machdep` (Xtensa LX6).

#![no_std]
#![feature(asm_experimental_arch)]

extern crate alloc;

pub mod kern;
pub mod sh;
