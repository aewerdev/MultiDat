//! Хост-инструмент для отладки RCC:
//!   rcch dis FILE.c          — скомпилировать и дизассемблировать (xtensa objdump)
//!   rcch run FILE.c [ARGS…]  — скомпилировать и выполнить в эмуляторе Xtensa
//!   rcch test DIR            — прогнать DIR/*.c, сравнить вывод с *.out (вход — *.in)

use mdat_lang::tr;
use rcc::emu::{self, Program};
use std::io::{Read, Write};

fn disasm(b: &Program) {
    let dir = std::env::temp_dir();
    let bin = dir.join("rcch.bin");
    std::fs::write(&bin, &b.text).unwrap();
    let objdump = std::env::var("XTENSA_OBJDUMP").unwrap_or_else(|_| "xtensa-esp32-elf-objdump".into());
    let st = std::process::Command::new(objdump)
        .args(["-D", "-b", "binary", "-m", "xtensa", &format!("--adjust-vma={:#x}", emu::TEXT), "--start-address", &format!("{:#x}", emu::TEXT + rcc::abi::POOL as u32)])
        .arg(&bin)
        .status();
    if st.is_err() {
        tr!(eprintln, "objdump not found (XTENSA_OBJDUMP)", "objdump не найден (XTENSA_OBJDUMP)");
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: rcch dis|run|test FILE [ARGS]");
        std::process::exit(2);
    }
    match a[1].as_str() {
        "dis" | "run" => {
            let src = std::fs::read(&a[2]).unwrap();
            let b = match emu::build(&src) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("{}:{}", a[2], emu::format_error(&e));
                    std::process::exit(1);
                }
            };
            tr!(eprintln,
                "[rcc] {} B code ({} literals), {} B data, {} functions",
                "[rcc] код {} Б (пул {} литералов), данные {} Б, функций {}",
                b.out.code_len,
                b.out.lits,
                b.out.data_len,
                b.out.funcs
            );
            if a[1] == "dis" {
                disasm(&b);
                return;
            }
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            let mut it = input.into_iter();
            let opts = emu::RunOpts {
                args: a[3..].join(" "),
                input: Box::new(move || it.next()),
                output: Box::new(|b| {
                    let _ = std::io::stdout().write_all(b);
                }),
                stop: Default::default(),
                max_steps: 3_000_000_000,
            };
            let r = emu::run(&b, opts);
            std::io::stdout().flush().unwrap();
            match r.status {
                Ok(c) => tr!(eprintln,
                    "[exit {c}] {} steps, depth {}, peak heap {} B, {} leaks",
                    "[exit {c}] шагов {} глубина {} куча пик {} утечки {}", r.steps, r.depth, r.heap_peak, r.leaks),
                Err(m) => tr!(eprintln, "[error] {m}", "[ошибка] {m}"),
            }
        }
        "test" => {
            let mut files: Vec<_> = std::fs::read_dir(&a[2]).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "c")).collect();
            files.sort();
            let mut bad = 0;
            for f in &files {
                let src = std::fs::read(f).unwrap();
                let ru = f.with_extension("ru.out");
                let expected = if mdat_lang::russian() && ru.exists() { ru } else { f.with_extension("out") };
                let exp = std::fs::read(&expected).ok();
                let input = std::fs::read(f.with_extension("in")).unwrap_or_default();
                let name = f.file_name().unwrap().to_string_lossy();
                let got: Vec<u8> = match emu::build(&src) {
                    Err(e) => format!("COMPILE ERROR {}\n", emu::format_error(&e)).into_bytes(),
                    Ok(b) => {
                        let (opts, out) = emu::RunOpts::buffered(input, "a b");
                        let r = emu::run(&b, opts);
                        let mut o = out.lock().unwrap().clone();
                        match r.status {
                            Ok(c) => o.extend(format!("[exit {c}]\n").bytes()),
                            Err(ref m) => o.extend(format!("[error {m}]\n").bytes()),
                        }
                        if r.leaks != 0 && r.status.is_ok() {
                            o.extend(format!("[LEAK {} blocks]\n", r.leaks).bytes());
                        }
                        o
                    }
                };
                match exp {
                    Some(e) if e == got => println!("ok   {name}"),
                    Some(_) => {
                        bad += 1;
                        println!("FAIL {name}");
                        std::fs::write(f.with_extension("got"), &got).unwrap();
                    }
                    None => {
                        tr!(println, "new  {name} (wrote .out)", "new  {name} (записан .out)");
                        std::fs::write(expected, &got).unwrap();
                    }
                }
            }
            tr!(println, "{} tests, {bad} failed", "{} тестов, провалено {bad}", files.len());
            if bad > 0 {
                std::process::exit(1);
            }
        }
        _ => tr!(eprintln, "unknown command", "неизвестная команда"),
    }
}
