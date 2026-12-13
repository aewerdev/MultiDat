//! Машинно-зависимая часть для Xtensa LX6 (`xtensa/xtensa/machdep.c`,
//! `cpu_switch`, `cpu_fork`, `cpu_initclocks`).
//!
//! Переключение контекста опирается на обработчик прерываний xtensa-lx-rt:
//! при входе в прерывание уровня 1 он сбрасывает все регистровые окна в стек
//! (SPILL) и кладёт полный кадр `Context` на стек прерванного потока, а на
//! выходе восстанавливает регистры из этого кадра, включая SP (A1), и
//! выполняет `rfe`. Значит, подменив содержимое кадра кадром другого
//! процесса, мы вернёмся из прерывания уже в другой процесс — это и есть
//! `cpu_switch`. Таймер — CCOMPARE0 (CPU int 6, уровень 1), добровольное
//! переключение — программное прерывание (CPU int 7, уровень 1).

use super::param::*;
use super::proc::Proc;
use super::{tty, with_kernel};
use esp_hal::xtensa_lx;
use esp_hal::xtensa_lx_rt::exception::Context;

const TIMER0_INT: u32 = 6;
const SOFTWARE0_INT: u32 = 7;
const TICK_CYCLES: u32 = CPU_HZ / HZ;

/// PS нового потока: UM | EXCM | WOE | CALLINC=1, INTLEVEL=0.
/// CALLINC=1 означает «вызван через call4»: первая инструкция `entry`
/// повернёт окно на 4 регистра, и аргумент из A6 окажется в a2 функции.
const PS_NEW_THREAD: u32 = 0x20 | 0x10 | 0x0004_0000 | (1 << 16);

/// `cpu_fork`: начальный кадр потока — функция `entry(arg)` на стеке `[base, base+size)`.
pub fn cpu_fork(entry: extern "C" fn(u32) -> !, arg: u32, base: usize, size: usize) -> Context {
    // Маркер на дне стека для обнаружения переполнения.
    unsafe {
        (base as *mut u32).write_volatile(STACK_CANARY);
        ((base + 4) as *mut u32).write_volatile(STACK_CANARY);
    }
    // SAFETY: Context — набор u32.
    let mut c: Context = unsafe { core::mem::zeroed() };
    let top = (base + size) & !15;
    c.PC = entry as usize as u32;
    c.PS = PS_NEW_THREAD;
    // 32 байта над SP — область сохранения a0–a3 «вызывающего» (её требует ABI окон).
    c.A1 = (top - 32) as u32;
    // a4 «вызывающего» станет a0 (адресом возврата) функции: 0 — возврата нет.
    c.A4 = 0;
    c.A5 = (top - 32) as u32;
    c.A6 = arg;
    c
}

pub fn stack_ok(p: &Proc) -> bool {
    if p.stack_base == 0 {
        return true;
    }
    unsafe { (p.stack_base as *const u32).read_volatile() == STACK_CANARY }
}

/// Сколько байт стека не трогали (по маркерам «высокой воды» нет — оценка по канарейке).
pub fn stack_unused(p: &Proc) -> usize {
    if p.stack_base == 0 {
        return 0;
    }
    // Стек заполнен нулями при старте; ищем первое ненулевое слово снизу (после канареек).
    let words = p.stack_size / 4;
    let base = p.stack_base as *const u32;
    for i in 2..words {
        if unsafe { base.add(i).read_volatile() } != 0 {
            return (i - 2) * 4;
        }
    }
    p.stack_size
}

/// Запросить переключение (программное прерывание; сработает сразу,
/// как только INTLEVEL позволит).
#[inline]
pub fn cpu_yield() {
    unsafe { xtensa_lx::interrupt::set(1 << SOFTWARE0_INT) };
}

/// `cpu_initclocks`: запустить системный таймер и разрешить прерывания переключения.
pub fn cpu_initclocks() {
    let now = xtensa_lx::timer::get_cycle_count();
    xtensa_lx::timer::set_ccompare0(now.wrapping_add(TICK_CYCLES));
    unsafe { xtensa_lx::interrupt::enable_mask((1 << TIMER0_INT) | (1 << SOFTWARE0_INT)) };
}

/// `cpu_idle`: спать до прерывания.
#[inline]
pub fn cpu_idle() {
    unsafe { core::arch::asm!("waiti 0") };
}

#[unsafe(no_mangle)]
#[esp_hal::ram]
extern "C" fn Timer0(frame: &mut Context) {
    // Перевзвод CCOMPARE0 (запись заодно снимает запрос прерывания).
    let mut next = xtensa_lx::timer::get_ccompare0().wrapping_add(TICK_CYCLES);
    let now = xtensa_lx::timer::get_cycle_count();
    if (next.wrapping_sub(now) as i32) <= 0 {
        // Отстали (долгая критическая секция) — тики не догоняем.
        next = now.wrapping_add(TICK_CYCLES);
    }
    xtensa_lx::timer::set_ccompare0(next);

    let ev = tty::tty_poll();
    with_kernel(|k| {
        k.hardclock();
        if ev.lines {
            k.wakeup(super::proc::CHAN_TTYIN);
        }
        if ev.intr {
            let target = if ev.fg_pid != 0 { k.pfind(ev.fg_pid) } else { None };
            // Нет процесса переднего плана — ^C получает sh (прервёт ввод).
            let target = target.or_else(|| k.pfind(2));
            if let Some(i) = target {
                k.psignal(i, mdat_abi::sig::SIGINT);
            }
        }
        if k.need_resched {
            k.mi_switch(frame);
        }
    });
}

#[unsafe(no_mangle)]
#[esp_hal::ram]
extern "C" fn Software0(frame: &mut Context) {
    with_kernel(|k| k.mi_switch(frame));
}
