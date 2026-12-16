//! vi(1) — экранный редактор в духе nvi из BSD (подмножество).
//!
//! Режимы: командный, вставки и строки `:`. Умеет:
//! * движение: h j k l, стрелки, 0 ^ $, w b e, gg G, NG, ^F ^B, H M L;
//! * правку: i a I A o O, x X, dd D, cc C, cw dw, yy p P, J, r, ~, u (отмена), .;
//! * поиск: /текст ?текст n N;
//! * `:w [файл]`, `:q`, `:q!`, `:wq`, `:x`, `ZZ`, `:N` (строка), `:set nu`.
//! Счётчик перед командой (`5j`, `3dd`) работает для движений и d/y/x.
//!
//! Текст — строки UTF-8, курсор — номер символа. Файл живёт в куче ядра
//! и записывается в tmpfs целиком.

use mdat_lang::tr;
use crate::kern::{tmpfs, tty};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

const MAXFILE: usize = 12 * 1024;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    Insert,
}

struct Ed {
    lines: Vec<String>,
    file: String,
    ro: bool,
    cy: usize,
    cx: usize,
    top: usize,
    rows: usize,
    cols: usize,
    mode: Mode,
    dirty: bool,
    msg: String,
    yank: Vec<String>,
    yank_lines: bool,
    undo: Option<(Vec<String>, usize, usize)>,
    search: String,
    search_back: bool,
    number: bool,
    last_change: Vec<u8>,
    rec: Option<Vec<u8>>,
    quit: bool,
    out: String,
}

fn nchars(s: &str) -> usize {
    s.chars().count()
}

fn byte_at(s: &str, ci: usize) -> usize {
    s.char_indices().nth(ci).map(|(i, _)| i).unwrap_or(s.len())
}

fn cls(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// Прочитать байт (сырой режим). None — ^C/сигнал.
fn getb() -> Option<u8> {
    if let Some(b) = REPLAY.with(|r| if r.is_empty() { None } else { Some(r.remove(0)) }) {
        return Some(b);
    }
    loop {
        match tty::ttgetc(0) {
            Ok(Some(b)) => return Some(b),
            Ok(None) if tty::remote() && crate::kern::sshd::hung_up() => return None,
            Ok(None) => continue,
            Err(_) => {
                crate::kern::with_kernel(|k| {
                    let i = k.curproc;
                    k.procs[i].siglist = 0;
                });
                return Some(0x03);
            }
        }
    }
}

/// Размер терминала: курсор в угол и запрос позиции (ESC[6n).
fn term_size() -> (usize, usize) {
    tty::tty_write(b"\x1b[999;999H\x1b[6n");
    let mut buf = [0u8; 16];
    let mut n = 0;
    while n < buf.len() {
        match tty::ttgetc(crate::kern::param::HZ / 3) {
            Ok(Some(b)) => {
                buf[n] = b;
                n += 1;
                if b == b'R' {
                    break;
                }
            }
            _ => break,
        }
    }
    let s = core::str::from_utf8(&buf[..n]).unwrap_or("");
    if let Some(rest) = s.strip_prefix("\x1b[") {
        if let Some((r, c)) = rest.trim_end_matches('R').split_once(';') {
            if let (Ok(r), Ok(c)) = (r.parse::<usize>(), c.parse::<usize>()) {
                if r >= 5 && c >= 20 {
                    return (r.min(60), c.min(200));
                }
            }
        }
    }
    (24, 80)
}

pub fn vi(args: &[&str]) {
    let Some(&name) = args.first() else { return tr!(crate::printf, "usage: vi FILE\n", "usage: vi файл\n") };
    if !tmpfs::valid_name(name) {
        return tr!(crate::printf, "vi: invalid file name\n", "vi: недопустимое имя файла\n");
    }
    let mut text = Vec::new();
    let mut ro = false;
    let mut is_new = true;
    if let Ok(st) = tmpfs::stat(name) {
        is_new = false;
        ro = st.rom;
        if let Err(e) = tmpfs::read(name, |b| text.extend_from_slice(b)) {
            return crate::printf!("vi: {}: {}\n", name, super::users::strerr_fs(e));
        }
    }
    let text = String::from_utf8_lossy(&text);
    let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
    if lines.len() > 1 && lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    tty::with_tty(|t| {
        t.echo = false;
        t.set_raw(true);
    });
    let (rows, cols) = term_size();
    let mut ed = Ed {
        lines,
        file: String::from(name),
        ro,
        cy: 0,
        cx: 0,
        top: 0,
        rows,
        cols,
        mode: Mode::Normal,
        dirty: false,
        msg: String::new(),
        yank: Vec::new(),
        yank_lines: false,
        undo: None,
        search: String::new(),
        search_back: false,
        number: false,
        last_change: Vec::new(),
        rec: None,
        quit: false,
        out: String::new(),
    };
    let nl = ed.lines.len();
    let nb: usize = ed.lines.iter().map(|l| l.len() + 1).sum();
    ed.msg = if is_new {
        tr!(alloc::format, "\"{}\" [new file]", "\"{}\" [новый файл]", name)
    } else {
        alloc::format!("\"{}\"{} {}L, {}B", name, if ro { tr!(" [read-only]", " [только чтение]") } else { "" }, nl, nb)
    };
    ed.out.push_str("\x1b[?1049h");
    while !ed.quit {
        ed.render();
        let Some(b) = getb() else { break };
        ed.key(b);
    }
    ed.out.clear();
    ed.out.push_str("\x1b[2J\x1b[H\x1b[?1049l");
    ed.flush();
    tty::with_tty(|t| {
        t.set_raw(false);
        t.echo = true;
    });
}

impl Ed {
    fn flush(&mut self) {
        tty::tty_write(self.out.as_bytes());
        self.out.clear();
    }

    fn text_rows(&self) -> usize {
        self.rows - 1
    }

    fn gutter(&self) -> usize {
        if self.number {
            8
        } else {
            0
        }
    }

    fn cur(&self) -> &String {
        &self.lines[self.cy]
    }

    fn line_len(&self) -> usize {
        nchars(self.cur())
    }

    fn clamp(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cy = self.cy.min(self.lines.len() - 1);
        let len = self.line_len();
        let max = if self.mode == Mode::Insert { len } else { len.saturating_sub(1) };
        self.cx = self.cx.min(max);
        if self.cy < self.top {
            self.top = self.cy;
        }
        if self.cy >= self.top + self.text_rows() {
            self.top = self.cy + 1 - self.text_rows();
        }
    }

    fn render(&mut self) {
        self.clamp();
        let w = self.cols - self.gutter();
        self.out.push_str("\x1b[?25l\x1b[H");
        for r in 0..self.text_rows() {
            let ln = self.top + r;
            if ln < self.lines.len() {
                if self.number {
                    let _ = write!(self.out, "\x1b[33m{:6}\x1b[0m  ", ln + 1);
                }
                let mut col = 0;
                for c in self.lines[ln].chars() {
                    if col >= w {
                        break;
                    }
                    if c == '\t' {
                        let n = (4 - col % 4).min(w - col);
                        for _ in 0..n {
                            self.out.push(' ');
                        }
                        col += n;
                    } else if (c as u32) < 32 {
                        self.out.push('^');
                        self.out.push((b'@' + c as u8) as char);
                        col += 2;
                    } else {
                        self.out.push(c);
                        col += 1;
                    }
                }
            } else {
                self.out.push_str("\x1b[34m~\x1b[0m");
            }
            self.out.push_str("\x1b[K\r\n");
        }
        // Строка состояния.
        let mode = if self.mode == Mode::Insert { tr!("-- INSERT --", "-- ВСТАВКА --") } else { "" };
        let right = alloc::format!("{},{}", self.cy + 1, self.cx + 1);
        let left = if self.msg.is_empty() { String::from(mode) } else { self.msg.clone() };
        let _ = write!(self.out, "{}\x1b[K", left);
        let used = nchars(&left);
        if used + right.len() + 2 < self.cols {
            let _ = write!(self.out, "\x1b[{}G{}", self.cols - right.len() - 1, right);
        }
        // Курсор: экранная колонка с учётом табуляций.
        let mut col = 0;
        for c in self.cur().chars().take(self.cx) {
            col += if c == '\t' { 4 - col % 4 } else { 1 };
        }
        let _ = write!(self.out, "\x1b[{};{}H\x1b[?25h", self.cy - self.top + 1, (col + self.gutter()).min(self.cols - 1) + 1);
        self.flush();
    }

    fn save_undo(&mut self) {
        self.undo = Some((self.lines.clone(), self.cy, self.cx));
    }

    fn insert_char(&mut self, c: char) {
        let b = byte_at(self.cur(), self.cx);
        self.lines[self.cy].insert(b, c);
        self.cx += 1;
        self.dirty = true;
    }

    fn newline(&mut self) {
        let b = byte_at(self.cur(), self.cx);
        let rest = self.lines[self.cy].split_off(b);
        // Автоотступ — как у предыдущей строки.
        let indent: String = self.lines[self.cy].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let n = nchars(&indent);
        self.lines.insert(self.cy + 1, indent + rest.trim_start_matches([' ', '\t']));
        self.cy += 1;
        self.cx = n;
        self.dirty = true;
    }

    fn backspace(&mut self) {
        if self.cx > 0 {
            self.cx -= 1;
            let b = byte_at(self.cur(), self.cx);
            self.lines[self.cy].remove(b);
            self.dirty = true;
        } else if self.cy > 0 {
            let line = self.lines.remove(self.cy);
            self.cy -= 1;
            self.cx = self.line_len();
            self.lines[self.cy].push_str(&line);
            self.dirty = true;
        }
    }

    /// Ввод ESC-последовательности стрелки: возвращает h/j/k/l или 0.
    fn arrow(&mut self) -> u8 {
        if getb() != Some(b'[') {
            return 0;
        }
        match getb() {
            Some(b'A') => b'k',
            Some(b'B') => b'j',
            Some(b'C') => b'l',
            Some(b'D') => b'h',
            Some(b'H') => b'0',
            Some(b'F') => b'$',
            Some(b'3') => {
                let _ = getb();
                b'x'
            }
            _ => 0,
        }
    }

    /// Следующий байт, с записью для повтора `.`.
    fn next(&mut self) -> u8 {
        let b = getb().unwrap_or(0x1b);
        if let Some(r) = self.rec.as_mut() {
            r.push(b);
        }
        b
    }

    /// Один UTF-8 символ, начинающийся с байта `b0`.
    fn read_char(&mut self, b0: u8) -> char {
        let n = match b0 {
            0xC0..=0xDF => 1,
            0xE0..=0xEF => 2,
            0xF0..=0xF7 => 3,
            _ => 0,
        };
        let mut buf = [b0, 0, 0, 0];
        for i in 0..n {
            buf[1 + i] = self.next();
        }
        core::str::from_utf8(&buf[..=n]).ok().and_then(|s| s.chars().next()).unwrap_or('?')
    }

    fn insert_mode(&mut self) {
        self.mode = Mode::Insert;
        self.msg.clear();
        loop {
            self.render();
            let b = self.next();
            match b {
                0x1b => {
                    // ESC: стрелка или выход из вставки.
                    let a = if tty::with_tty(|t| t.has_line()) { self.arrow() } else { 0 };
                    match a {
                        0 => break,
                        b'h' => self.cx = self.cx.saturating_sub(1),
                        b'l' => self.cx += 1,
                        b'k' => self.cy = self.cy.saturating_sub(1),
                        b'j' => self.cy += 1,
                        _ => {}
                    }
                    self.clamp();
                }
                0x03 => break,
                b'\r' | b'\n' => self.newline(),
                0x08 | 0x7f => self.backspace(),
                b'\t' => self.insert_char('\t'),
                c if c >= 0x20 => {
                    let ch = self.read_char(c);
                    self.insert_char(ch);
                }
                _ => {}
            }
        }
        self.mode = Mode::Normal;
        self.cx = self.cx.saturating_sub(1);
    }

    fn word_fwd(&mut self) {
        let chars: Vec<char> = self.cur().chars().collect();
        let mut i = self.cx;
        if i < chars.len() {
            let k = cls(chars[i]);
            while i < chars.len() && cls(chars[i]) == k && k != 0 {
                i += 1;
            }
            while i < chars.len() && cls(chars[i]) == 0 {
                i += 1;
            }
        }
        if i >= chars.len() && self.cy + 1 < self.lines.len() {
            self.cy += 1;
            self.cx = self.cur().chars().take_while(|c| c.is_whitespace()).count();
        } else {
            self.cx = i;
        }
    }

    fn word_back(&mut self) {
        if self.cx == 0 {
            if self.cy > 0 {
                self.cy -= 1;
                self.cx = self.line_len();
            }
            return;
        }
        let chars: Vec<char> = self.cur().chars().collect();
        let mut i = self.cx.min(chars.len());
        while i > 0 && cls(chars[i - 1]) == 0 {
            i -= 1;
        }
        if i > 0 {
            let k = cls(chars[i - 1]);
            while i > 0 && cls(chars[i - 1]) == k {
                i -= 1;
            }
        }
        self.cx = i;
    }

    fn word_end(&mut self) {
        let chars: Vec<char> = self.cur().chars().collect();
        let mut i = self.cx + 1;
        while i < chars.len() && cls(chars[i]) == 0 {
            i += 1;
        }
        if i < chars.len() {
            let k = cls(chars[i]);
            while i + 1 < chars.len() && cls(chars[i + 1]) == k {
                i += 1;
            }
        }
        self.cx = i.min(chars.len().saturating_sub(1));
    }

    /// Удалить символы [a, b) текущей строки (в регистр).
    fn cut_chars(&mut self, a: usize, b: usize) {
        let (ba, bb) = (byte_at(self.cur(), a), byte_at(self.cur(), b));
        if ba >= bb {
            return;
        }
        let s: String = self.lines[self.cy].drain(ba..bb).collect();
        self.yank = alloc::vec![s];
        self.yank_lines = false;
        self.dirty = true;
    }

    fn delete_lines(&mut self, n: usize) {
        let end = (self.cy + n).min(self.lines.len());
        self.yank = self.lines.drain(self.cy..end).collect();
        self.yank_lines = true;
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cx = 0;
        self.dirty = true;
    }

    fn find(&mut self, back: bool) -> bool {
        if self.search.is_empty() {
            self.msg = String::from(tr!("No previous search pattern", "Нет образца для поиска"));
            return false;
        }
        let n = self.lines.len();
        for step in 1..=n {
            let ln = if back { (self.cy + n * 2 - step) % n } else { (self.cy + step) % n };
            let line = &self.lines[ln];
            let pos = if ln == self.cy && step == n {
                // Та же строка: ищем после/до курсора.
                let b = byte_at(line, self.cx + 1);
                if back {
                    line[..byte_at(line, self.cx)].rfind(self.search.as_str())
                } else {
                    line[b.min(line.len())..].find(self.search.as_str()).map(|p| p + b)
                }
            } else if back {
                line.rfind(self.search.as_str())
            } else {
                line.find(self.search.as_str())
            };
            if let Some(p) = pos {
                self.cy = ln;
                self.cx = nchars(&line[..p]);
                return true;
            }
        }
        self.msg = tr!(alloc::format, "Pattern not found: {}", "Образец не найден: {}", self.search);
        false
    }

    /// Строка в нижней строке экрана (для `:` и `/`).
    fn prompt(&mut self, lead: char) -> Option<String> {
        let mut s = String::new();
        loop {
            let _ = write!(self.out, "\x1b[{};1H{}{}\x1b[K", self.rows, lead, s);
            self.flush();
            let b = getb()?;
            match b {
                b'\r' | b'\n' => return Some(s),
                0x1b | 0x03 => return None,
                0x08 | 0x7f => {
                    if s.pop().is_none() {
                        return None;
                    }
                }
                c if c >= 0x20 => {
                    let ch = self.read_char(c);
                    s.push(ch);
                }
                _ => {}
            }
        }
    }

    fn write_file(&mut self, name: &str) -> bool {
        let total: usize = self.lines.iter().map(|l| l.len() + 1).sum();
        if total > MAXFILE {
            self.msg = String::from(tr!("File exceeds tmpfs capacity. Changes were not saved.", "Файл больше tmpfs — не записан"));
            return false;
        }
        let r = tmpfs::create(name).and_then(|_| {
            for l in &self.lines {
                tmpfs::append(name, l.as_bytes())?;
                tmpfs::append(name, b"\n")?;
            }
            Ok(())
        });
        match r {
            Ok(()) => {
                self.msg = tr!(alloc::format, "\"{}\" {}L, {}B written", "\"{}\" {}L, {}B записано", name, self.lines.len(), total);
                if name == self.file {
                    self.dirty = false;
                }
                true
            }
            Err(e) => {
                self.msg = alloc::format!("{}: {}", name, super::users::strerr_fs(e));
                false
            }
        }
    }

    fn ex(&mut self, cmd: &str) {
        let cmd = cmd.trim();
        if let Ok(n) = cmd.parse::<usize>() {
            self.cy = n.saturating_sub(1);
            self.cx = 0;
            return;
        }
        let (c, arg) = match cmd.split_once(' ') {
            Some((a, b)) => (a, b.trim()),
            None => (cmd, ""),
        };
        match c {
            "w" | "w!" => {
                let name = if arg.is_empty() { self.file.clone() } else { String::from(arg) };
                self.write_file(&name);
            }
            "wq" | "x" => {
                let name = self.file.clone();
                if (c == "x" && !self.dirty) || self.write_file(&name) {
                    self.quit = true;
                }
            }
            "q" => {
                if self.dirty {
                    self.msg = String::from(tr!("Unsaved changes. Use :q! to discard or :wq to save.", "Есть несохранённые изменения (:q! — выйти без записи, :wq — записать)"));
                } else {
                    self.quit = true;
                }
            }
            "q!" => self.quit = true,
            "set" => match arg {
                "nu" | "number" => self.number = true,
                "nonu" | "nonumber" => self.number = false,
                _ => self.msg = String::from(tr!("set: only nu and nonu are supported", "set: известно только nu/nonu")),
            },
            "$" => self.cy = self.lines.len() - 1,
            "" => {}
            _ => self.msg = tr!(alloc::format, "Unknown command: {}", "Неизвестная команда: {}", c),
        }
    }

    fn key(&mut self, b0: u8) {
        self.msg.clear();
        // Счётчик.
        let mut count = 0usize;
        let mut b = b0;
        while b.is_ascii_digit() && !(b == b'0' && count == 0) {
            count = count * 10 + (b - b'0') as usize;
            b = getb().unwrap_or(0x1b);
        }
        let n = count.max(1);
        if b == 0x1b {
            if tty::with_tty(|t| t.has_line()) {
                b = self.arrow();
            } else {
                return;
            }
        }
        // Команды, меняющие текст, записываем для `.`.
        let changes = matches!(b, b'i' | b'a' | b'I' | b'A' | b'o' | b'O' | b'x' | b'X' | b'd' | b'D' | b'c' | b'C' | b'p' | b'P' | b'J' | b'r' | b'~' | b's');
        if changes {
            if self.ro {
                self.msg = String::from(tr!("Read-only file. Use :w NEW_NAME to save a copy.", "Файл только для чтения (встроенный) — :w другое_имя"));
            }
            self.save_undo();
            self.rec = Some(alloc::vec![b]);
        }
        for _ in 0..if matches!(b, b'h' | b'j' | b'k' | b'l' | b'w' | b'b' | b'e' | b'x' | b'X' | b'~' | b'n' | b'N') { n } else { 1 } {
            self.cmd(b, n, count);
        }
        if changes {
            if let Some(r) = self.rec.take() {
                let mut r = r;
                if count > 0 {
                    let mut pre = alloc::format!("{}", count).into_bytes();
                    pre.append(&mut r);
                    r = pre;
                }
                self.last_change = r;
            }
        }
        self.clamp();
    }

    fn cmd(&mut self, b: u8, n: usize, count: usize) {
        match b {
            b'h' => self.cx = self.cx.saturating_sub(1),
            b'l' => {
                if self.cx + 1 < self.line_len() {
                    self.cx += 1
                }
            }
            b'k' => self.cy = self.cy.saturating_sub(1),
            b'j' => self.cy = (self.cy + 1).min(self.lines.len() - 1),
            b'0' => self.cx = 0,
            b'^' => self.cx = self.cur().chars().take_while(|c| c.is_whitespace()).count(),
            b'$' => self.cx = self.line_len().saturating_sub(1),
            b'w' => self.word_fwd(),
            b'b' => self.word_back(),
            b'e' => self.word_end(),
            b'G' => self.cy = if count > 0 { count - 1 } else { self.lines.len() - 1 },
            b'g' => {
                if getb() == Some(b'g') {
                    self.cy = if count > 0 { count - 1 } else { 0 };
                }
            }
            b'H' => self.cy = self.top,
            b'L' => self.cy = (self.top + self.text_rows() - 1).min(self.lines.len() - 1),
            b'M' => self.cy = (self.top + self.text_rows() / 2).min(self.lines.len() - 1),
            0x06 => {
                self.cy = (self.cy + self.text_rows()).min(self.lines.len() - 1);
                self.top = self.cy;
            }
            0x02 => {
                self.cy = self.cy.saturating_sub(self.text_rows());
                self.top = self.top.saturating_sub(self.text_rows());
            }
            0x0c => self.out.push_str("\x1b[2J"),
            b'i' => self.insert_mode(),
            b'a' => {
                if !self.cur().is_empty() {
                    self.cx += 1;
                }
                self.insert_mode();
            }
            b'I' => {
                self.cx = self.cur().chars().take_while(|c| c.is_whitespace()).count();
                self.insert_mode();
            }
            b'A' => {
                self.cx = self.line_len();
                self.insert_mode();
            }
            b'o' | b'O' => {
                let indent: String = self.cur().chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                let at = if b == b'o' { self.cy + 1 } else { self.cy };
                self.cx = nchars(&indent);
                self.lines.insert(at, indent);
                self.cy = at;
                self.dirty = true;
                self.insert_mode();
            }
            b'x' => {
                if self.line_len() > 0 {
                    self.cut_chars(self.cx, self.cx + 1);
                }
            }
            b'X' => {
                if self.cx > 0 {
                    self.cut_chars(self.cx - 1, self.cx);
                    self.cx -= 1;
                }
            }
            b's' => {
                if self.line_len() > 0 {
                    self.cut_chars(self.cx, self.cx + n);
                }
                self.insert_mode();
            }
            b'~' => {
                let chars: Vec<char> = self.cur().chars().collect();
                if let Some(&c) = chars.get(self.cx) {
                    let t: String = if c.is_lowercase() { c.to_uppercase().collect() } else { c.to_lowercase().collect() };
                    let (a, z) = (byte_at(self.cur(), self.cx), byte_at(self.cur(), self.cx + 1));
                    self.lines[self.cy].replace_range(a..z, &t);
                    self.cx += 1;
                    self.dirty = true;
                }
            }
            b'r' => {
                let c = self.next();
                if c >= 0x20 && self.line_len() > 0 {
                    let ch = self.read_char(c);
                    let (a, z) = (byte_at(self.cur(), self.cx), byte_at(self.cur(), self.cx + 1));
                    self.lines[self.cy].replace_range(a..z, ch.encode_utf8(&mut [0; 4]));
                    self.dirty = true;
                }
            }
            b'D' | b'C' => {
                let len = self.line_len();
                self.cut_chars(self.cx, len);
                if b == b'C' {
                    self.insert_mode();
                }
            }
            b'd' | b'c' | b'y' => {
                let m = self.next();
                match (b, m) {
                    (b'd', b'd') => self.delete_lines(n),
                    (b'c', b'c') => {
                        let indent: String = self.cur().chars().take_while(|c| c.is_whitespace()).collect();
                        self.delete_lines(n);
                        self.lines.insert(self.cy.min(self.lines.len()), String::new());
                        self.cy = self.cy.min(self.lines.len() - 1);
                        self.lines[self.cy] = indent;
                        self.cx = self.line_len();
                        self.insert_mode();
                    }
                    (b'y', b'y') => {
                        let end = (self.cy + n).min(self.lines.len());
                        self.yank = self.lines[self.cy..end].to_vec();
                        self.yank_lines = true;
                        self.msg = tr!(alloc::format, "{} lines copied", "{} строк скопировано", end - self.cy);
                    }
                    (_, b'w' | b'e' | b'$' | b'b') => {
                        let start = self.cx;
                        for _ in 0..n {
                            match m {
                                b'w' => self.word_fwd_line(),
                                b'e' => {
                                    self.word_end();
                                    self.cx += 1;
                                }
                                b'b' => self.word_back(),
                                _ => self.cx = self.line_len(),
                            }
                        }
                        let (a, z) = (start.min(self.cx), start.max(self.cx));
                        if b == b'y' {
                            let (ba, bz) = (byte_at(self.cur(), a), byte_at(self.cur(), z));
                            self.yank = alloc::vec![String::from(&self.cur()[ba..bz])];
                            self.yank_lines = false;
                            self.cx = start;
                        } else {
                            self.cut_chars(a, z);
                            self.cx = a;
                            if b == b'c' {
                                self.insert_mode();
                            }
                        }
                    }
                    _ => {}
                }
            }
            b'p' | b'P' => {
                if self.yank_lines {
                    let at = if b == b'p' { self.cy + 1 } else { self.cy };
                    for (i, l) in self.yank.clone().into_iter().enumerate() {
                        self.lines.insert(at + i, l);
                    }
                    self.cy = at;
                    self.cx = 0;
                } else if let Some(s) = self.yank.first().cloned() {
                    let at = if b == b'p' && !self.cur().is_empty() { self.cx + 1 } else { self.cx };
                    let bi = byte_at(self.cur(), at);
                    self.lines[self.cy].insert_str(bi, &s);
                    self.cx = at + nchars(&s).saturating_sub(1);
                }
                self.dirty = true;
            }
            b'J' => {
                if self.cy + 1 < self.lines.len() {
                    let next = self.lines.remove(self.cy + 1);
                    let l = &mut self.lines[self.cy];
                    let pos = nchars(l);
                    if !l.is_empty() {
                        l.push(' ');
                    }
                    l.push_str(next.trim_start());
                    self.cx = pos;
                    self.dirty = true;
                }
            }
            b'u' => match self.undo.take() {
                Some((l, y, x)) => {
                    let cur = (core::mem::replace(&mut self.lines, l), self.cy, self.cx);
                    self.cy = y;
                    self.cx = x;
                    self.undo = Some(cur);
                    self.dirty = true;
                }
                None => self.msg = String::from(tr!("Nothing to undo", "Нечего отменять")),
            },
            b'.' => {
                let keys = self.last_change.clone();
                if keys.is_empty() {
                    return;
                }
                self.replay(&keys);
            }
            b'/' | b'?' => {
                if let Some(s) = self.prompt(b as char) {
                    if !s.is_empty() {
                        self.search = s;
                    }
                    self.search_back = b == b'?';
                    let back = self.search_back;
                    self.find(back);
                }
            }
            b'n' => {
                let back = self.search_back;
                self.find(back);
            }
            b'N' => {
                let back = !self.search_back;
                self.find(back);
            }
            b':' => {
                if let Some(c) = self.prompt(':') {
                    self.ex(&c);
                }
            }
            b'Z' => {
                if getb() == Some(b'Z') {
                    self.ex("x");
                }
            }
            0x03 => self.msg = String::from(tr!("Use :q to quit or :q! to discard changes", "Выход — :q (или :q! без записи)")),
            _ => {}
        }
    }

    /// `dw`: до начала следующего слова, не переходя строку.
    fn word_fwd_line(&mut self) {
        let chars: Vec<char> = self.cur().chars().collect();
        let mut i = self.cx;
        if i < chars.len() {
            let k = cls(chars[i]);
            while i < chars.len() && cls(chars[i]) == k && k != 0 {
                i += 1;
            }
            while i < chars.len() && cls(chars[i]) == 0 {
                i += 1;
            }
        }
        self.cx = i;
    }

    /// Повтор `.`: подменяем источник клавиш записанной последовательностью.
    fn replay(&mut self, keys: &[u8]) {
        REPLAY.with(|r| {
            r.clear();
            r.extend_from_slice(&keys[1..]);
        });
        self.key(keys[0]);
        REPLAY.with(|r| r.clear());
    }
}

/// Очередь клавиш для повтора `.` (читается раньше терминала).
struct Replay;
static mut REPLAY_BUF: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
impl Replay {
    fn with<R>(&self, f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
        // SAFETY: на каждом терминале работает только одна оболочка.
        f(unsafe { &mut (*(&raw mut REPLAY_BUF))[tty::remote() as usize] })
    }
}
static REPLAY: Replay = Replay;
