//! Интерактивная консоль платы (вкладка «Терминал» в будущем GUI).

use mdat_lang::tr;
use mdat::board::Board;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;
use std::io::{ErrorKind, IsTerminal, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Подключает консоль. Если `until_exit`, выходит, когда sh напечатает «[exit N]»,
/// и возвращает N. Ctrl-] — выход в любой момент.
pub fn attach(b: &mut Board, until_exit: bool) -> Result<Option<i32>> {
    let mut reader = b.port.try_clone()?;
    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(AtomicI32::new(i32::MIN));
    // Без терминала (конвейер, CI): только вывод платы, stdin построчно.
    let interactive = std::io::stdin().is_terminal();
    if interactive {
        tr!(eprintln, "mdat: console connected. Press Ctrl-] to exit.\r", "mdat: консоль подключена, выход — Ctrl-]\r");
        terminal::enable_raw_mode()?;
    }

    let (stop_r, status_r) = (stop.clone(), status.clone());
    let rx = std::thread::spawn(move || {
        let mut out = std::io::stdout();
        let mut line = Vec::<u8>::new();
        let mut buf = [0u8; 512];
        while !stop_r.load(Ordering::Relaxed) {
            match reader.read(&mut buf) {
                Ok(n) => {
                    let _ = out.write_all(&buf[..n]);
                    let _ = out.flush();
                    for &c in &buf[..n] {
                        if c == b'\n' {
                            let s = String::from_utf8_lossy(&line);
                            if let Some(v) = s.trim().strip_prefix("[exit ").and_then(|r| r.strip_suffix(']')) {
                                if until_exit {
                                    status_r.store(v.parse().unwrap_or(1), Ordering::Relaxed);
                                    stop_r.store(true, Ordering::Relaxed);
                                }
                            }
                            line.clear();
                        } else if c != b'\r' {
                            line.push(c);
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::TimedOut => {}
                Err(_) => break,
            }
        }
    });

    let res = if !interactive {
        let mut writer = b.port.try_clone()?;
        let stop_w = stop.clone();
        // stdin читается в отдельном потоке: выход по [exit N] не ждёт ввода.
        std::thread::spawn(move || {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                if stop_w.load(Ordering::Relaxed) || writer.write_all(format!("{line}\r").as_bytes()).is_err() {
                    break;
                }
            }
            if !until_exit {
                stop_w.store(true, Ordering::Relaxed);
            }
        });
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    } else {
        (|| -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            if !event::poll(Duration::from_millis(50))? {
                continue;
            }
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Release {
                    continue;
                }
                if k.code == KeyCode::Char(']') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    break;
                }
                let bytes = key_bytes(k);
                if !bytes.is_empty() {
                    b.port.write_all(&bytes)?;
                }
            }
        }
        Ok(())
        })()
    };

    stop.store(true, Ordering::Relaxed);
    if interactive {
        terminal::disable_raw_mode()?;
    }
    let _ = rx.join();
    println!();
    res?;
    let s = status.load(Ordering::Relaxed);
    Ok(if s == i32::MIN { None } else { Some(s) })
}

fn key_bytes(k: KeyEvent) -> Vec<u8> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Char(c) if ctrl && c.is_ascii_alphabetic() => vec![(c.to_ascii_lowercase() as u8) & 0x1f],
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => b"\x1b[A".to_vec(),
        KeyCode::Down => b"\x1b[B".to_vec(),
        KeyCode::Right => b"\x1b[C".to_vec(),
        KeyCode::Left => b"\x1b[D".to_vec(),
        _ => vec![],
    }
}
