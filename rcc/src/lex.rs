//! Лексер RCC. Понимает `#include` (пропускает), `#define ИМЯ значение`,
//! комментарии `//` и `/* */`, префикс `std::`, экранирование в литералах.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum K {
    Int, Char, Bool, Float, Double, Void, String, Vector,
    If, Else, While, Do, For, Break, Continue, Return,
    Switch, Case, Default, True, False, Const, Unsigned, Long, Short,
    Using, Namespace, Struct, Auto, Sizeof,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum P {
    LParen, RParen, LBrace, RBrace, LBrack, RBrack, Semi, Comma, Dot, Quest, Colon, ColonColon,
    Plus, Minus, Star, Slash, Percent, Amp, Pipe, Caret, Tilde, Bang, Assign,
    Lt, Gt, AndAnd, OrOr, EqEq, Ne, Le, Ge, Shl, Shr, Inc, Dec,
    PlusEq, MinusEq, StarEq, SlashEq, PercentEq, AmpEq, PipeEq, CaretEq, ShlEq, ShrEq,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum T {
    Eof,
    Id,
    Int,
    Flt,
    Chr,
    Str,
    Kw(K),
    P(P),
}

#[derive(Clone, Copy, Debug)]
pub struct Tok {
    pub t: T,
    pub start: u32,
    pub len: u32,
    pub line: u32,
    pub col: u32,
    /// Значение Int/Chr или биты Flt.
    pub v: i32,
}

impl Tok {
    pub const EOF: Tok = Tok { t: T::Eof, start: 0, len: 0, line: 0, col: 0, v: 0 };
}

use mdat_lang::tr;
const KEYWORDS: &[(&str, K)] = &[
    ("int", K::Int), ("char", K::Char), ("bool", K::Bool), ("float", K::Float), ("double", K::Double),
    ("void", K::Void), ("string", K::String), ("vector", K::Vector), ("if", K::If), ("else", K::Else),
    ("while", K::While), ("do", K::Do), ("for", K::For), ("break", K::Break), ("continue", K::Continue),
    ("return", K::Return), ("switch", K::Switch), ("case", K::Case), ("default", K::Default),
    ("true", K::True), ("false", K::False), ("const", K::Const), ("unsigned", K::Unsigned),
    ("long", K::Long), ("short", K::Short), ("using", K::Using), ("namespace", K::Namespace),
    ("struct", K::Struct), ("auto", K::Auto), ("sizeof", K::Sizeof),
];

pub const MAXDEF: usize = 32;

pub struct Lexer {
    pub pos: usize,
    pub line: u32,
    pub lstart: usize,
    pub bol: bool,
    defs: [(u32, u32, Tok); MAXDEF],
    ndefs: usize,
    /// Встретился `#include <mtools.h>`: доступны функции платы.
    pub mtools: bool,
}

pub type LexErr = (&'static str, u32, u32);

fn is_id0(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
fn is_id(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

impl Lexer {
    pub const fn new() -> Self {
        Lexer { pos: 0, line: 1, lstart: 0, bol: true, defs: [(0, 0, Tok::EOF); MAXDEF], ndefs: 0, mtools: false }
    }

    fn err(&self, msg: &'static str) -> LexErr {
        (msg, self.line, (self.pos - self.lstart + 1) as u32)
    }

    fn skip_ws(&mut self, s: &[u8]) -> Result<(), LexErr> {
        loop {
            let Some(&c) = s.get(self.pos) else { return Ok(()) };
            match c {
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                    self.lstart = self.pos;
                    self.bol = true;
                }
                b' ' | b'\t' | b'\r' | 0x0c => self.pos += 1,
                b'/' if s.get(self.pos + 1) == Some(&b'/') => {
                    while self.pos < s.len() && s[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                b'/' if s.get(self.pos + 1) == Some(&b'*') => {
                    self.pos += 2;
                    loop {
                        if self.pos + 1 >= s.len() {
                            return Err(self.err(tr!("unterminated /* comment", "незакрытый комментарий /*")));
                        }
                        if s[self.pos] == b'*' && s[self.pos + 1] == b'/' {
                            self.pos += 2;
                            break;
                        }
                        if s[self.pos] == b'\n' {
                            self.line += 1;
                            self.lstart = self.pos + 1;
                        }
                        self.pos += 1;
                    }
                }
                b'#' if self.bol => self.directive(s)?,
                _ => return Ok(()),
            }
        }
    }

    fn word<'s>(&mut self, s: &'s [u8]) -> &'s [u8] {
        let st = self.pos;
        while self.pos < s.len() && is_id(s[self.pos]) {
            self.pos += 1;
        }
        &s[st..self.pos]
    }

    fn directive(&mut self, s: &[u8]) -> Result<(), LexErr> {
        self.pos += 1;
        while self.pos < s.len() && (s[self.pos] == b' ' || s[self.pos] == b'\t') {
            self.pos += 1;
        }
        let w = self.word(s);
        match w {
            b"include" | b"pragma" => {
                let st = self.pos;
                while self.pos < s.len() && s[self.pos] != b'\n' {
                    self.pos += 1;
                }
                if w == b"include" && s[st..self.pos].windows(8).any(|x| x == b"mtools.h") {
                    self.mtools = true;
                }
                Ok(())
            }
            b"define" => {
                while self.pos < s.len() && (s[self.pos] == b' ' || s[self.pos] == b'\t') {
                    self.pos += 1;
                }
                let st = self.pos as u32;
                let name = self.word(s);
                if name.is_empty() {
                    return Err(self.err(tr!("#define requires a name", "#define: нужно имя")));
                }
                let nl = name.len() as u32;
                if s.get(self.pos) == Some(&b'(') {
                    return Err(self.err(tr!("#define with parameters is unsupported", "#define с параметрами не поддерживается")));
                }
                self.bol = false;
                let mut neg = false;
                let mut t = self.next(s)?;
                if t.t == T::P(P::Minus) {
                    neg = true;
                    t = self.next(s)?;
                }
                match t.t {
                    T::Int | T::Chr => {
                        if neg {
                            t.v = t.v.wrapping_neg();
                        }
                    }
                    T::Flt => {
                        if neg {
                            t.v ^= i32::MIN;
                        }
                    }
                    T::Str if !neg => {}
                    _ => return Err(((tr!("#define requires a numeric or string value", "#define: значение должно быть числом или строкой")), t.line, t.col)),
                }
                if self.ndefs == MAXDEF {
                    return Err(self.err(tr!("too many #define directives", "слишком много #define")));
                }
                self.defs[self.ndefs] = (st, nl, t);
                self.ndefs += 1;
                self.bol = true;
                Ok(())
            }
            _ => Err(self.err(tr!("unsupported preprocessor directive (use #include or #define)", "директива препроцессора не поддерживается (есть #include и #define)"))),
        }
    }

    pub fn next(&mut self, s: &[u8]) -> Result<Tok, LexErr> {
        self.skip_ws(s)?;
        self.bol = false;
        let start = self.pos;
        let col = (self.pos - self.lstart + 1) as u32;
        let mk = |t: T, len: usize, v: i32, line: u32| Tok { t, start: start as u32, len: len as u32, line, col, v };
        let Some(&c) = s.get(self.pos) else { return Ok(mk(T::Eof, 0, 0, self.line)) };
        if is_id0(c) {
            let w = self.word(s);
            // std:: — просто пропускаем.
            if w == b"std" && s.get(self.pos) == Some(&b':') && s.get(self.pos + 1) == Some(&b':') {
                self.pos += 2;
                return self.next(s);
            }
            for &(kw, k) in KEYWORDS {
                if kw.as_bytes() == w {
                    return Ok(mk(T::Kw(k), w.len(), 0, self.line));
                }
            }
            for i in 0..self.ndefs {
                let (ds, dl, dt) = self.defs[i];
                if &s[ds as usize..(ds + dl) as usize] == w {
                    let mut t = dt;
                    t.line = self.line;
                    t.col = col;
                    return Ok(t);
                }
            }
            return Ok(mk(T::Id, w.len(), 0, self.line));
        }
        if c.is_ascii_digit() || (c == b'.' && s.get(self.pos + 1).is_some_and(|d| d.is_ascii_digit())) {
            return self.number(s, start, col);
        }
        if c == b'\'' {
            self.pos += 1;
            let v = self.char_in_lit(s, b'\'')?;
            if s.get(self.pos) != Some(&b'\'') {
                return Err(self.err(tr!("expected closing quote ' in character literal", "символьный литерал: нужна закрывающая '")));
            }
            self.pos += 1;
            return Ok(mk(T::Chr, self.pos - start, v as i32, self.line));
        }
        if c == b'"' {
            self.pos += 1;
            loop {
                match s.get(self.pos) {
                    None | Some(b'\n') => return Err(self.err(tr!("unterminated string", "незакрытая строка"))),
                    Some(b'"') => break,
                    Some(b'\\') => self.pos += 2,
                    _ => self.pos += 1,
                }
            }
            self.pos += 1;
            return Ok(mk(T::Str, self.pos - start, 0, self.line));
        }
        let n1 = s.get(self.pos + 1).copied().unwrap_or(0);
        let n2 = s.get(self.pos + 2).copied().unwrap_or(0);
        let (p, l) = match (c, n1, n2) {
            (b'<', b'<', b'=') => (P::ShlEq, 3),
            (b'>', b'>', b'=') => (P::ShrEq, 3),
            (b'<', b'<', _) => (P::Shl, 2),
            (b'>', b'>', _) => (P::Shr, 2),
            (b'<', b'=', _) => (P::Le, 2),
            (b'>', b'=', _) => (P::Ge, 2),
            (b'=', b'=', _) => (P::EqEq, 2),
            (b'!', b'=', _) => (P::Ne, 2),
            (b'&', b'&', _) => (P::AndAnd, 2),
            (b'|', b'|', _) => (P::OrOr, 2),
            (b'+', b'+', _) => (P::Inc, 2),
            (b'-', b'-', _) => (P::Dec, 2),
            (b'+', b'=', _) => (P::PlusEq, 2),
            (b'-', b'=', _) => (P::MinusEq, 2),
            (b'*', b'=', _) => (P::StarEq, 2),
            (b'/', b'=', _) => (P::SlashEq, 2),
            (b'%', b'=', _) => (P::PercentEq, 2),
            (b'&', b'=', _) => (P::AmpEq, 2),
            (b'|', b'=', _) => (P::PipeEq, 2),
            (b'^', b'=', _) => (P::CaretEq, 2),
            (b':', b':', _) => (P::ColonColon, 2),
            (b'(', _, _) => (P::LParen, 1),
            (b')', _, _) => (P::RParen, 1),
            (b'{', _, _) => (P::LBrace, 1),
            (b'}', _, _) => (P::RBrace, 1),
            (b'[', _, _) => (P::LBrack, 1),
            (b']', _, _) => (P::RBrack, 1),
            (b';', _, _) => (P::Semi, 1),
            (b',', _, _) => (P::Comma, 1),
            (b'.', _, _) => (P::Dot, 1),
            (b'?', _, _) => (P::Quest, 1),
            (b':', _, _) => (P::Colon, 1),
            (b'+', _, _) => (P::Plus, 1),
            (b'-', _, _) => (P::Minus, 1),
            (b'*', _, _) => (P::Star, 1),
            (b'/', _, _) => (P::Slash, 1),
            (b'%', _, _) => (P::Percent, 1),
            (b'&', _, _) => (P::Amp, 1),
            (b'|', _, _) => (P::Pipe, 1),
            (b'^', _, _) => (P::Caret, 1),
            (b'~', _, _) => (P::Tilde, 1),
            (b'!', _, _) => (P::Bang, 1),
            (b'=', _, _) => (P::Assign, 1),
            (b'<', _, _) => (P::Lt, 1),
            (b'>', _, _) => (P::Gt, 1),
            _ => return Err(self.err(tr!("unexpected character", "неожиданный символ"))),
        };
        self.pos += l;
        Ok(mk(T::P(p), l, 0, self.line))
    }

    /// Один символ внутри литерала (с экранированием).
    fn char_in_lit(&mut self, s: &[u8], quote: u8) -> Result<u8, LexErr> {
        let Some(&c) = s.get(self.pos) else { return Err(self.err(tr!("unterminated literal", "незакрытый литерал"))) };
        if c == quote || c == b'\n' {
            return Err(self.err(tr!("empty character literal", "пустой символьный литерал")));
        }
        if c != b'\\' {
            self.pos += 1;
            return Ok(c);
        }
        let (v, adv) = unescape(&s[self.pos..]).ok_or(self.err(tr!("unknown escape sequence", "неизвестная escape-последовательность")))?;
        self.pos += adv;
        Ok(v)
    }

    fn number(&mut self, s: &[u8], start: usize, col: u32) -> Result<Tok, LexErr> {
        let line = self.line;
        let mk = |t: T, len: usize, v: i32| Tok { t, start: start as u32, len: len as u32, line, col, v };
        if s[self.pos] == b'0' && matches!(s.get(self.pos + 1), Some(b'x') | Some(b'X')) {
            self.pos += 2;
            let mut v: u32 = 0;
            let mut n = 0;
            while let Some(d) = s.get(self.pos).and_then(|c| (*c as char).to_digit(16)) {
                v = v.wrapping_mul(16).wrapping_add(d);
                self.pos += 1;
                n += 1;
            }
            if n == 0 {
                return Err(self.err(tr!("empty hexadecimal number", "пустое шестнадцатеричное число")));
            }
            self.suffix(s);
            return Ok(mk(T::Int, self.pos - start, v as i32));
        }
        let mut is_float = false;
        while self.pos < s.len() {
            let c = s[self.pos];
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == b'.' && !is_float {
                is_float = true;
                self.pos += 1;
            } else if (c == b'e' || c == b'E')
                && (s.get(self.pos + 1).is_some_and(|d| d.is_ascii_digit())
                    || (matches!(s.get(self.pos + 1), Some(b'+') | Some(b'-'))
                        && s.get(self.pos + 2).is_some_and(|d| d.is_ascii_digit())))
            {
                is_float = true;
                self.pos += 2;
            } else {
                break;
            }
        }
        let body = core::str::from_utf8(&s[start..self.pos]).unwrap_or("0");
        if matches!(s.get(self.pos), Some(b'f') | Some(b'F')) {
            is_float = true;
            self.pos += 1;
        }
        if is_float {
            let f: f32 = body.parse().map_err(|_| self.err(tr!("invalid floating-point number", "плохое число с точкой")))?;
            return Ok(mk(T::Flt, self.pos - start, f.to_bits() as i32));
        }
        // Восьмеричные (010) — как в C.
        let (digits, radix) = if body.len() > 1 && body.starts_with('0') { (&body[1..], 8) } else { (body, 10) };
        let mut v: u32 = 0;
        for ch in digits.chars() {
            let d = ch.to_digit(radix).ok_or(self.err(tr!("invalid digit in number", "плохая цифра в числе")))?;
            v = v.checked_mul(radix).and_then(|x| x.checked_add(d)).ok_or(self.err(tr!("number exceeds 32 bits", "число не помещается в 32 бита")))?;
        }
        self.suffix(s);
        Ok(mk(T::Int, self.pos - start, v as i32))
    }

    fn suffix(&mut self, s: &[u8]) {
        while matches!(s.get(self.pos), Some(b'u') | Some(b'U') | Some(b'l') | Some(b'L')) {
            self.pos += 1;
        }
    }
}

/// Разбор `\…` в начале `s`: (байт, длина последовательности).
pub fn unescape(s: &[u8]) -> Option<(u8, usize)> {
    let c = *s.get(1)?;
    Some(match c {
        b'n' => (b'\n', 2),
        b't' => (b'\t', 2),
        b'r' => (b'\r', 2),
        b'0' => (0, 2),
        b'a' => (7, 2),
        b'b' => (8, 2),
        b'e' => (0x1b, 2),
        b'\\' => (b'\\', 2),
        b'\'' => (b'\'', 2),
        b'"' => (b'"', 2),
        b'x' => {
            let mut v = 0u8;
            let mut n = 2;
            while n < 4 {
                match s.get(n).and_then(|c| (*c as char).to_digit(16)) {
                    Some(d) => v = v * 16 + d as u8,
                    None => break,
                }
                n += 1;
            }
            if n == 2 {
                return None;
            }
            (v, n)
        }
        _ => return None,
    })
}
