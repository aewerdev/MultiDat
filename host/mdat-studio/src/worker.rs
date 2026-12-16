//! Поток платы: единственный владелец последовательного порта.
//!
//! GUI шлёт сюда [`Cmd`] (std mpsc), поток отвечает [`Ev`] через
//! async-channel, который читает главный цикл GTK. Пока команд нет, всё,
//! что печатает плата, уходит в консоль как есть.

use mdat_lang::tr;
use mdat::board::Board;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    Ps,
    Slots,
    Ls,
    Vmstat,
    Uptime,
}

impl Query {
    fn cmd(self) -> &'static str {
        match self {
            Query::Ps => "ps",
            Query::Slots => "slots",
            Query::Ls => "ls",
            Query::Vmstat => "vmstat",
            Query::Uptime => "uptime",
        }
    }
}

pub enum Cmd {
    Connect(String),
    Disconnect,
    /// Строка в sh (или во ввод работающей программы).
    Line(String),
    /// Управляющие байты: ^C, ^D.
    Raw(Vec<u8>),
    Query(Query),
    /// Положить исходник в tmpfs, скомпилировать RCC на плате и запустить.
    RunSource { file: String, prog: String, src: Vec<u8>, args: String },
    Cat(String),
    Put { name: String, bytes: Vec<u8> },
    Flash { port: String, elf: PathBuf },
}

pub enum Ev {
    Connected(String),
    Disconnected(Option<String>),
    /// Текст с платы (консоль).
    Output(String),
    /// Программа переднего плана завершилась: `[exit N]`.
    Exit(i32),
    Busy(bool),
    QueryResult(Query, Vec<String>),
    File(String, String),
    Toast(String),
    FlashDone(bool),
}

struct W {
    rx: Receiver<Cmd>,
    tx: async_channel::Sender<Ev>,
    board: Option<Board>,
    port: String,
    /// Незавершённый UTF-8 и текущая строка (для поиска `[exit N]`).
    pending: Vec<u8>,
    line: String,
    busy: bool,
}

pub fn spawn(rx: Receiver<Cmd>, tx: async_channel::Sender<Ev>) {
    std::thread::Builder::new()
        .name("board".into())
        .spawn(move || {
            let mut w = W { rx, tx, board: None, port: String::new(), pending: vec![], line: String::new(), busy: false };
            w.main_loop();
        })
        .expect(tr!("board thread", "поток платы"));
}

impl W {
    fn send(&self, e: Ev) {
        let _ = self.tx.send_blocking(e);
    }

    fn main_loop(&mut self) {
        loop {
            let cmd = if self.board.is_some() {
                match self.rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                match self.rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(c) => Some(c),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                    Err(_) => return,
                }
            };
            match cmd {
                Some(c) => self.handle(c),
                None => self.pump(),
            }
        }
    }

    /// Чтение порта в консоль.
    fn pump(&mut self) {
        let Some(b) = self.board.as_mut() else { return };
        let mut buf = [0u8; 1024];
        match b.read_raw(&mut buf) {
            Ok(0) => {}
            Ok(n) => self.output(&buf[..n].to_vec()),
            Err(e) => self.lost(e.to_string()),
        }
    }

    fn lost(&mut self, why: String) {
        self.board = None;
        self.set_busy(false);
        self.send(Ev::Disconnected(Some(tr!(format, "connection lost: {why}", "связь потеряна: {why}"))));
    }

    fn set_busy(&mut self, b: bool) {
        if self.busy != b {
            self.busy = b;
            self.send(Ev::Busy(b));
        }
    }

    fn output(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(s) => s.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => self.pending.len(),
        };
        let chunk: Vec<u8> = self.pending.drain(..valid).collect();
        let text = String::from_utf8_lossy(&chunk).replace('\r', "");
        if text.is_empty() {
            return;
        }
        // Сначала текст, потом `Exit`: GUI обрезает вывод программы по `[exit`.
        let mut exits = vec![];
        for ch in text.chars() {
            if ch == '\n' {
                let l = std::mem::take(&mut self.line);
                if let Some(n) = l.trim().strip_prefix("[exit ").and_then(|r| r.strip_suffix(']')) {
                    if let Ok(code) = n.parse() {
                        exits.push(code);
                    }
                }
            } else if self.line.len() < 256 {
                self.line.push(ch);
            }
        }
        self.send(Ev::Output(text));
        for code in exits {
            self.send(Ev::Exit(code));
            self.set_busy(false);
        }
    }

    fn handle(&mut self, c: Cmd) {
        match c {
            Cmd::Connect(port) => self.connect(port),
            Cmd::Disconnect => {
                self.board = None;
                self.set_busy(false);
                self.send(Ev::Disconnected(None));
            }
            Cmd::Flash { port, elf } => self.flash(port, elf),
            c => {
                let Some(b) = self.board.as_mut() else {
                    self.send(Ev::Toast(tr!("Board Disconnected", "Плата не подключена").into()));
                    return;
                };
                let tx = self.tx.clone();
                let busy = self.busy;
                let mut started = false;
                let r: anyhow::Result<()> = (|| {
                    match c {
                        Cmd::Line(l) => b.send_line(&l)?,
                        Cmd::Raw(bytes) => {
                            use std::io::Write;
                            b.port.write_all(&bytes)?;
                        }
                        Cmd::Query(q) => {
                            if busy {
                                return Ok(());
                            }
                            let lines = b.query(q.cmd())?;
                            let _ = tx.send_blocking(Ev::QueryResult(q, lines));
                        }
                        Cmd::Cat(name) => {
                            let lines = b.query(&format!("cat {name}"))?;
                            let mut text = lines.join("\n");
                            text.push('\n');
                            let _ = tx.send_blocking(Ev::File(name, text));
                        }
                        Cmd::Put { name, bytes } => {
                            b.put(&name, &bytes)?;
                            let _ = tx.send_blocking(Ev::Toast(tr!(format, "{name} → board ({} B)", "{name} → плата ({} Б)", bytes.len())));
                        }
                        Cmd::RunSource { file, prog, src, args } => {
                            if busy {
                                tr!(anyhow::bail,
                                    "a program is running on the board. Click Stop first.",
                                    "на плате уже работает программа (нажмите «Стоп»)");
                            }
                            b.put(&file, &src)?;
                            let mut cmd = format!("rcc {file} -o {prog} -r");
                            if !args.trim().is_empty() {
                                cmd.push(' ');
                                cmd.push_str(args.trim());
                            }
                            b.send_line(&cmd)?;
                            started = true;
                        }
                        Cmd::Connect(_) | Cmd::Disconnect | Cmd::Flash { .. } => unreachable!(),
                    }
                    Ok(())
                })();
                if started {
                    self.set_busy(true);
                }
                if let Err(e) = r {
                    let msg = format!("{e:#}");
                    if msg.contains("Device not configured") || msg.contains("Broken pipe") {
                        self.lost(msg);
                    } else {
                        self.send(Ev::Toast(msg));
                    }
                }
            }
        }
    }

    fn connect(&mut self, port: String) {
        self.board = None;
        match Board::open(Some(&port)) {
            Ok(mut b) => {
                // Проверяем, что там MultiDat: sync отвечает только sh.
                match b.sync() {
                    Ok(()) => {
                        self.board = Some(b);
                        self.port = port.clone();
                        self.send(Ev::Connected(port));
                        let _ = self.board.as_mut().map(|b| b.send_line(""));
                    }
                    Err(e) => {
                        // Порт открыт, но sh молчит: оставляем подключение для консоли
                        // (например, плата только что перезагрузилась или не прошита).
                        self.board = Some(b);
                        self.port = port.clone();
                        self.send(Ev::Connected(port));
                        self.send(Ev::Toast(tr!(format, "Port opened, but MultiDat did not respond: {e:#}", "Порт открыт, но MultiDat не ответил: {e:#}")));
                    }
                }
            }
            Err(e) => self.send(Ev::Disconnected(Some(format!("{e:#}")))),
        }
    }

    fn flash(&mut self, port: String, elf: PathBuf) {
        self.board = None;
        self.set_busy(false);
        self.send(Ev::Disconnected(None));
        self.send(Ev::Output(format!("\n$ espflash flash --chip esp32 --port {port} {}\n", elf.display())));
        let child = std::process::Command::new(espflash())
            .args(["flash", "--chip", "esp32", "--non-interactive", "--port", &port])
            .arg(&elf)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        let ok = match child {
            Ok(mut ch) => {
                use std::io::BufRead;
                let err = ch.stderr.take().unwrap();
                let tx = self.tx.clone();
                let t = std::thread::spawn(move || {
                    for l in std::io::BufReader::new(err).lines().map_while(Result::ok) {
                        let _ = tx.send_blocking(Ev::Output(format!("{l}\n")));
                    }
                });
                for l in std::io::BufReader::new(ch.stdout.take().unwrap()).lines().map_while(Result::ok) {
                    self.send(Ev::Output(format!("{l}\n")));
                }
                let _ = t.join();
                ch.wait().map(|s| s.success()).unwrap_or(false)
            }
            Err(e) => {
                self.send(Ev::Output(tr!(format,
                    "could not start espflash: {e} (cargo install espflash)\n",
                    "не удалось запустить espflash: {e} (cargo install espflash)\n")));
                false
            }
        };
        self.send(Ev::FlashDone(ok));
        // Плата перезагружается — ждём и подключаемся снова.
        std::thread::sleep(Duration::from_millis(2500));
        self.connect(port);
    }
}

/// espflash из PATH, а если приложение запущено не из терминала — из ~/.cargo/bin.
fn espflash() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        let p = PathBuf::from(home).join(".cargo/bin/espflash");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("espflash")
}
