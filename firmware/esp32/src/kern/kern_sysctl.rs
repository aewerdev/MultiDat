//! sysctl(3)/sysctl(8) (`kern/kern_sysctl.c`): дерево параметров ядра по
//! именам `kern.*`, `vm.*`, `hw.*`. Здесь — плоская таблица узлов.

use mdat_lang::tr;
use super::param::*;
use super::proc::Kernel;
use super::subr_prf::StrBuf;
use super::with_kernel;
use core::fmt::Write;
use mdat_abi::errno::{EINVAL, ENOENT, EPERM};

pub type Val = StrBuf<64>;

struct Node {
    name: &'static str,
    descr: fn() -> &'static str,
    get: fn(&Kernel, &mut Val),
    set: Option<fn(&mut Kernel, &str) -> Result<(), i32>>,
}

fn fmt_load(v: &mut Val, l: u32) {
    let _ = write!(v, "{}.{:02}", l / FSCALE, (l % FSCALE) * 100 / FSCALE);
}

static NODES: &[Node] = &[
    Node {
        name: "kern.language",
        descr: || tr!("Board language", "Язык платы"),
        get: |_, v| { let _ = v.write_str(mdat_lang::code()); },
        set: None,
    },
    Node { name: "kern.ostype", descr: || tr!("OS type", "Тип ОС"), get: |_, v| { let _ = v.write_str(OSTYPE); }, set: None },
    Node { name: "kern.osrelease", descr: || tr!("OS release", "Версия ОС"), get: |_, v| { let _ = v.write_str(OSRELEASE); }, set: None },
    Node {
        name: "kern.version",
        descr: || tr!("Kernel version string", "Строка версии ядра"),
        get: |_, v| { let _ = write!(v, "{} {} (4BSD sched, xtensa)", OSTYPE, OSRELEASE); },
        set: None,
    },
    Node {
        name: "kern.hostname",
        descr: || tr!("Hostname", "Имя узла"),
        get: |k, v| { let _ = v.write_str(k.hostname.as_str()); },
        set: Some(|k, s| {
            if s.is_empty() || s.len() > 31 {
                return Err(EINVAL);
            }
            k.hostname.clear();
            let _ = k.hostname.write_str(s);
            Ok(())
        }),
    },
    Node { name: "kern.hz", descr: || tr!("Clock ticks per second", "Частота тиков"), get: |_, v| { let _ = write!(v, "{}", HZ); }, set: None },
    Node { name: "kern.maxproc", descr: || tr!("Process limit (hard)", "Максимум процессов (жёсткий)"), get: |_, v| { let _ = write!(v, "{}", MAXPROC); }, set: None },
    Node {
        name: "kern.maxprocperuid",
        descr: || tr!("Process limit per user", "Максимум процессов пользователя"),
        get: |k, v| { let _ = write!(v, "{}", k.rctl.maxprocperuid); },
        set: Some(|k, s| {
            let n: u32 = s.parse().map_err(|_| EINVAL)?;
            if n == 0 || n as usize > NUSTACK {
                return Err(EINVAL);
            }
            k.rctl.maxprocperuid = n;
            Ok(())
        }),
    },
    Node { name: "kern.nprocs", descr: || tr!("Current process count", "Процессов сейчас"), get: |k, v| { let _ = write!(v, "{}", k.nprocs()); }, set: None },
    Node { name: "kern.lastpid", descr: || tr!("Last PID assigned", "Последний выданный PID"), get: |k, v| { let _ = write!(v, "{}", k.lastpid); }, set: None },
    Node { name: "kern.forks", descr: || tr!("Processes created", "Создано процессов"), get: |k, v| { let _ = write!(v, "{}", k.nforks); }, set: None },
    Node { name: "kern.sched.name", descr: || tr!("Scheduler", "Планировщик"), get: |_, v| { let _ = v.write_str("4BSD"); }, set: None },
    Node {
        name: "kern.sched.quantum",
        descr: || tr!("Time slice in ticks", "Квант, тиков"),
        get: |k, v| { let _ = write!(v, "{}", k.quantum); },
        set: Some(|k, s| {
            let n: u32 = s.parse().map_err(|_| EINVAL)?;
            if !(1..=HZ).contains(&n) {
                return Err(EINVAL);
            }
            k.quantum = n;
            Ok(())
        }),
    },
    Node { name: "kern.sched.switches", descr: || tr!("Context switches", "Переключений контекста"), get: |k, v| { let _ = write!(v, "{}", k.nswitch); }, set: None },
    Node { name: "kern.sched.runq", descr: || tr!("Runnable processes in queue", "Готовых процессов в очереди"), get: |k, v| { let _ = write!(v, "{}", k.runq.count()); }, set: None },
    Node {
        name: "kern.boottime",
        descr: || tr!("Uptime in seconds", "Аптайм, с"),
        get: |k, v| { let _ = write!(v, "{}", k.ticks / HZ as u64); },
        set: None,
    },
    Node {
        name: "kern.stack_overflows",
        descr: || tr!("Processes killed for stack overflow", "Убито за переполнение стека"),
        get: |k, v| { let _ = write!(v, "{}", k.stack_overflows); },
        set: None,
    },
    Node {
        name: "vm.loadavg",
        descr: || tr!("Load averages", "Средняя загрузка"),
        get: |k, v| {
            let _ = v.write_str("{ ");
            for l in k.loadav {
                fmt_load(v, l);
                let _ = v.write_str(" ");
            }
            let _ = v.write_str("}");
        },
        set: None,
    },
    Node { name: "vm.slots", descr: || tr!("Program slots", "Слотов программ"), get: |_, v| { let _ = write!(v, "{}", NSLOTS); }, set: None },
    Node { name: "vm.slot_text", descr: || tr!("Code per slot in bytes (IRAM)", "Код слота, байт (IRAM)"), get: |_, v| { let _ = write!(v, "{}", SLOT_TEXT); }, set: None },
    Node { name: "vm.slot_data", descr: || tr!("Data per slot in bytes (DRAM)", "Данные слота, байт (DRAM)"), get: |_, v| { let _ = write!(v, "{}", SLOT_DATA); }, set: None },
    Node { name: "vm.ustack", descr: || tr!("Stack per process in bytes", "Стек процесса, байт"), get: |_, v| { let _ = write!(v, "{}", USTACK_SIZE); }, set: None },
    Node { name: "hw.machine", descr: || tr!("Architecture", "Архитектура"), get: |_, v| { let _ = v.write_str("xtensa"); }, set: None },
    Node { name: "hw.model", descr: || tr!("Model", "Модель"), get: |_, v| { let _ = v.write_str("ESP32 (Xtensa LX6)"); }, set: None },
    Node { name: "hw.ncpu", descr: || tr!("Processors in use", "Процессоров (используется)"), get: |_, v| { let _ = v.write_str("1"); }, set: None },
    Node { name: "hw.clockrate", descr: || tr!("CPU clock speed in MHz", "Частота ЦП, МГц"), get: |_, v| { let _ = write!(v, "{}", CPU_HZ / 1_000_000); }, set: None },
    Node { name: "hw.physmem", descr: || tr!("On-chip SRAM in bytes", "Встроенная SRAM, байт"), get: |_, v| { let _ = v.write_str("532480"); }, set: None },
];

pub fn sysctl_get(name: &str) -> Result<Val, i32> {
    let n = NODES.iter().find(|n| n.name == name).ok_or(ENOENT)?;
    let mut v = Val::new();
    with_kernel(|k| (n.get)(k, &mut v));
    Ok(v)
}

pub fn sysctl_set(name: &str, val: &str) -> Result<(), i32> {
    let n = NODES.iter().find(|n| n.name == name).ok_or(ENOENT)?;
    let set = n.set.ok_or(EPERM)?;
    with_kernel(|k| set(k, val))
}

/// Перебор узлов с префиксом (`sysctl kern`, `sysctl -a`).
pub fn sysctl_walk(prefix: &str, mut f: impl FnMut(&str, &str, &str)) -> usize {
    let mut count = 0;
    for n in NODES {
        let matches = prefix.is_empty()
            || n.name == prefix
            || (n.name.starts_with(prefix) && n.name.as_bytes().get(prefix.len()) == Some(&b'.'));
        if matches {
            let mut v = Val::new();
            with_kernel(|k| (n.get)(k, &mut v));
            f(n.name, v.as_str(), (n.descr)());
            count += 1;
        }
    }
    count
}
