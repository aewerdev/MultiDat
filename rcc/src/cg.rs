//! Однопроходный разбор и генерация кода Xtensa.
//!
//! Модель кода:
//! * оконный ABI Xtensa (`entry`/`retw`, вызовы `call8`/`callx8`), совместимый
//!   с Rust/C — поэтому среда выполнения написана на Rust и вызывается напрямую;
//! * вычисление выражений на «стеке регистров» a2..a7 (сохраняются при call8);
//!   a8/a9 — временные, a10..a15 — аргументы вызова;
//! * локальные переменные — в кадре: [sp+0, sp+N-32), верхние 32 байта кадра
//!   зарезервированы ABI под сохранение окон;
//! * пул литералов (L32R) — в начале слота, код — за ним.

use mdat_lang::tr;
use crate::abi::{err, fop, kind, math, spec, Rt, POOL, RT_COUNT};
use crate::lex::{unescape, Lexer, Tok, K, P, T};
use crate::xt::*;

/// Куда писать машинный код (на плате — IRAM, где допустимы только
/// 32-битные записи: реализация сама делает чтение-изменение-запись).
pub trait CodeSink {
    fn put(&mut self, off: usize, b: u8);
}

pub struct Target<'a> {
    /// Адрес начала слота кода (выровнен на 16).
    pub text_base: u32,
    /// Ёмкость слота кода (вместе с пулом литералов и копией данных).
    pub text_cap: usize,
    /// Адрес области данных слота.
    pub data_base: u32,
    /// Адреса функций среды выполнения.
    pub rt: &'a [u32; RT_COUNT],
}

#[derive(Clone, Copy, Debug)]
pub struct Output {
    /// Длина кода вместе с пулом литералов, кратна 4.
    pub text_len: usize,
    /// Длина образа данных, кратна 4.
    pub data_len: usize,
    pub entry: u32,
    pub funcs: usize,
    pub code_len: usize,
    pub lits: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct CompileError {
    pub line: u32,
    pub col: u32,
    pub msg: &'static str,
    detail: [u8; 24],
    dlen: u8,
}

impl CompileError {
    /// Текст лексемы, на которой произошла ошибка (может быть пустым).
    pub fn detail(&self) -> &str {
        core::str::from_utf8(&self.detail[..self.dlen as usize]).unwrap_or("")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum El {
    Int,
    Char,
    Bool,
    Float,
    Str,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ty {
    Void,
    Int,
    Char,
    Bool,
    Float,
    Str,
    Vec(El),
}

impl Ty {
    fn is_num(self) -> bool {
        matches!(self, Ty::Int | Ty::Char | Ty::Bool | Ty::Float)
    }
    fn is_intlike(self) -> bool {
        matches!(self, Ty::Int | Ty::Char | Ty::Bool)
    }
    fn is_obj(self) -> bool {
        matches!(self, Ty::Str | Ty::Vec(_))
    }
}

fn el_ty(e: El) -> Ty {
    match e {
        El::Int => Ty::Int,
        El::Char => Ty::Char,
        El::Bool => Ty::Bool,
        El::Float => Ty::Float,
        El::Str => Ty::Str,
    }
}

fn el_kind(e: El) -> i32 {
    match e {
        El::Float => kind::FLOAT,
        El::Str => kind::STR,
        El::Char | El::Bool => kind::CHAR,
        El::Int => kind::INT,
    }
}

/// Место элемента vector: байтовое для char/bool.
fn vec_lv(e: El) -> Lv {
    if matches!(e, El::Char | El::Bool) {
        Lv::VecElC
    } else {
        Lv::VecEl
    }
}

const MAXLOC: usize = 128;
const MAXGLOB: usize = 64;
const MAXFN: usize = 48;
const MAXLAB: usize = 1024;
const MAXJFIX: usize = 1024;
const MAXCFIX: usize = 256;
const MAXLIT: usize = POOL / 4;
const MAXCASE: usize = 128;
const MAXLOOP: usize = 24;
const MAXSCOPE: usize = 48;
const MAXGINIT: usize = 64;
const MAXPARAM: usize = 6;
const UNSET: u16 = u16::MAX;

#[derive(Clone, Copy)]
struct Var {
    ns: u32,
    nl: u32,
    ty: Ty,
    glob: bool,
    off: u32,
    /// Число элементов массива (0 — не массив).
    arr: u32,
    /// Параметр-ссылка (`int&`, `string&`).
    rf: bool,
    /// Владеет объектом string/vector: освободить при выходе из области.
    owned: bool,
    /// Значение константы (`const int N = 10;`).
    cval: Option<i32>,
}

const VAR0: Var = Var { ns: 0, nl: 0, ty: Ty::Void, glob: false, off: 0, arr: 0, rf: false, owned: false, cval: None };

#[derive(Clone, Copy)]
struct Func {
    ns: u32,
    nl: u32,
    ret: Ty,
    pt: [Ty; MAXPARAM],
    pr: [bool; MAXPARAM],
    np: u8,
    /// Смещение в коде; u32::MAX — только прототип.
    addr: u32,
}

const FUNC0: Func = Func { ns: 0, nl: 0, ret: Ty::Void, pt: [Ty::Void; MAXPARAM], pr: [false; MAXPARAM], np: 0, addr: u32::MAX };

#[derive(Clone, Copy)]
struct Loop {
    brk: u16,
    cont: u16,
    nloc: u16,
    sw: bool,
    case_base: u16,
    def: u16,
}

const LOOP0: Loop = Loop { brk: 0, cont: UNSET, nloc: 0, sw: false, case_base: 0, def: UNSET };

#[derive(Clone, Copy)]
enum GInit {
    None,
    SLit { off: u32, lit: u32, len: u32 },
    SNew { off: u32 },
    VNew { off: u32, kind: i32 },
    VArr { off: u32, kind: i32, arr: u32, n: u32 },
}

/// Вся рабочая память компилятора (~17 КБ), без кучи.
pub struct Workspace {
    loc: [Var; MAXLOC],
    nloc: usize,
    glob: [Var; MAXGLOB],
    nglob: usize,
    fns: [Func; MAXFN],
    nfn: usize,
    labels: [u16; MAXLAB],
    nlab: usize,
    jfix: [(u16, u16); MAXJFIX],
    njfix: usize,
    cfix: [(u16, u8); MAXCFIX],
    ncfix: usize,
    lits: [u32; MAXLIT],
    nlit: usize,
    cases: [(i32, u16); MAXCASE],
    ncase: usize,
    loops: [Loop; MAXLOOP],
    nloop: usize,
    scopes: [u16; MAXSCOPE],
    nscope: usize,
    ginit: [GInit; MAXGINIT],
    nginit: usize,
    lx: Lexer,
}

impl Workspace {
    pub const fn new() -> Self {
        Workspace {
            loc: [VAR0; MAXLOC],
            nloc: 0,
            glob: [VAR0; MAXGLOB],
            nglob: 0,
            fns: [FUNC0; MAXFN],
            nfn: 0,
            labels: [UNSET; MAXLAB],
            nlab: 0,
            jfix: [(0, 0); MAXJFIX],
            njfix: 0,
            cfix: [(0, 0); MAXCFIX],
            ncfix: 0,
            lits: [0; MAXLIT],
            nlit: 0,
            cases: [(0, 0); MAXCASE],
            ncase: 0,
            loops: [LOOP0; MAXLOOP],
            nloop: 0,
            scopes: [0; MAXSCOPE],
            nscope: 0,
            ginit: [GInit::None; MAXGINIT],
            nginit: 0,
            lx: Lexer::new(),
        }
    }

    fn reset(&mut self) {
        self.nloc = 0;
        self.nglob = 0;
        self.nfn = 0;
        self.nlab = 0;
        self.njfix = 0;
        self.ncfix = 0;
        self.nlit = 0;
        self.ncase = 0;
        self.nloop = 0;
        self.nscope = 0;
        self.nginit = 0;
        self.lx = Lexer::new();
    }
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

/// Место значения.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lv {
    /// Слово в кадре.
    Loc(u32),
    /// Слово в данных.
    Glob(u32),
    /// В кадре лежит адрес скаляра (параметр-ссылка).
    RefLoc(u32),
    /// Адрес слова — в верхнем регистре.
    Mem,
    /// Адрес байта — в верхнем регистре.
    MemC,
    /// Элемент vector: [handle, index] в двух верхних регистрах.
    VecEl,
    /// Элемент vector<char>/vector<bool> (байтовый).
    VecElC,
    /// Символ string: [handle, index].
    StrCh,
    /// Массив целиком (только для индексирования).
    Arr { glob: bool, off: u32, n: u32 },
}

impl Lv {
    fn nregs(self) -> u32 {
        match self {
            Lv::Mem | Lv::MemC => 1,
            Lv::VecEl | Lv::VecElC | Lv::StrCh => 2,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kd {
    /// Значение в верхнем регистре; для string/vector — владеем ли им.
    R(bool),
    L(Lv),
    Void,
}

#[derive(Clone, Copy, Debug)]
struct V {
    ty: Ty,
    k: Kd,
}

impl V {
    const VOID: V = V { ty: Ty::Void, k: Kd::Void };
    fn r(ty: Ty, owned: bool) -> V {
        V { ty, k: Kd::R(owned) }
    }
}

type R<T> = Result<T, ()>;

const RBASE: u32 = 2;
const MAXDEPTH: u32 = 6;

struct Ps<'a, 't> {
    s: &'a [u8],
    ws: &'a mut Workspace,
    tg: &'a Target<'t>,
    out: &'a mut dyn CodeSink,
    data: &'a mut [u8],
    dlen: usize,
    tok: Tok,
    prev: Tok,
    code: usize,
    depth: u32,
    frame: u32,
    fn_ret: Ty,
    /// Код, только что загрузивший целую константу: (начало, конец, значение, регистр).
    lastk: Option<(usize, usize, i32, u32)>,
    /// Уровень областей видимости тела switch (там нельзя объявлять string/vector).
    sw_scope: usize,
    e: CompileError,
}

pub fn compile(src: &[u8], tg: &Target, ws: &mut Workspace, out: &mut dyn CodeSink, data: &mut [u8]) -> Result<Output, CompileError> {
    ws.reset();
    for b in data.iter_mut() {
        *b = 0;
    }
    for i in 0..POOL {
        out.put(i, 0);
    }
    let mut p = Ps {
        s: src,
        ws,
        tg,
        out,
        data,
        dlen: 4, // слово 0 — граница стека (пишет ядро при запуске)
        tok: Tok::EOF,
        prev: Tok::EOF,
        code: 0,
        depth: 0,
        frame: 0,
        fn_ret: Ty::Void,
        lastk: None,
        sw_scope: usize::MAX,
        e: CompileError { line: 0, col: 0, msg: "", detail: [0; 24], dlen: 0 },
    };
    match p.program() {
        Ok(o) => Ok(o),
        Err(()) => Err(p.e),
    }
}

impl<'a, 't> Ps<'a, 't> {
    // ------------------------------------------------------------ ошибки

    fn err_at(&mut self, t: Tok, msg: &'static str) {
        if !self.e.msg.is_empty() {
            return;
        }
        self.e.line = t.line;
        self.e.col = t.col;
        self.e.msg = msg;
        let st = t.start as usize;
        let txt = &self.s[st..(st + t.len as usize).min(self.s.len())];
        let n = txt.len().min(24);
        self.e.detail[..n].copy_from_slice(&txt[..n]);
        // Не режем UTF-8 посередине.
        let mut n = n;
        while n > 0 && core::str::from_utf8(&self.e.detail[..n]).is_err() {
            n -= 1;
        }
        self.e.dlen = n as u8;
    }

    fn fail<T>(&mut self, msg: &'static str) -> R<T> {
        let t = self.tok;
        self.err_at(t, msg);
        Err(())
    }

    fn fail_at<T>(&mut self, t: Tok, msg: &'static str) -> R<T> {
        self.err_at(t, msg);
        Err(())
    }

    // ------------------------------------------------------------ лексемы

    fn adv(&mut self) -> R<()> {
        match self.ws.lx.next(self.s) {
            Ok(t) => {
                self.prev = self.tok;
                self.tok = t;
                Ok(())
            }
            Err((m, line, col)) => {
                if self.e.msg.is_empty() {
                    self.e.msg = m;
                    self.e.line = line;
                    self.e.col = col;
                }
                Err(())
            }
        }
    }

    fn peek(&mut self) -> R<Tok> {
        let lx = &self.ws.lx;
        let saved = (lx.pos, lx.line, lx.lstart, lx.bol);
        let r = self.ws.lx.next(self.s);
        let lx = &mut self.ws.lx;
        (lx.pos, lx.line, lx.lstart, lx.bol) = saved;
        match r {
            Ok(t) => Ok(t),
            Err((m, line, col)) => {
                if self.e.msg.is_empty() {
                    self.e.msg = m;
                    self.e.line = line;
                    self.e.col = col;
                }
                Err(())
            }
        }
    }

    fn is_p(&self, p: P) -> bool {
        self.tok.t == T::P(p)
    }

    fn is_kw(&self, k: K) -> bool {
        self.tok.t == T::Kw(k)
    }

    fn eat_p(&mut self, p: P) -> R<bool> {
        if self.is_p(p) {
            self.adv()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect_p(&mut self, p: P, msg: &'static str) -> R<()> {
        if self.is_p(p) {
            self.adv()
        } else if matches!(p, P::Semi | P::RParen | P::RBrack) && self.prev.t != T::Eof && self.prev.line < self.tok.line {
            // Как gcc: пропущенный разделитель — в конце предыдущей строки.
            let mut t = self.prev;
            t.col += t.len;
            t.start += t.len;
            t.len = 0;
            self.fail_at(t, msg)
        } else {
            self.fail(msg)
        }
    }

    fn text(&self, t: &Tok) -> &'a [u8] {
        &self.s[t.start as usize..(t.start + t.len) as usize]
    }

    fn is_id(&self, name: &[u8]) -> bool {
        self.tok.t == T::Id && self.text(&self.tok) == name
    }

    fn ident(&mut self, msg: &'static str) -> R<Tok> {
        if self.tok.t != T::Id {
            return self.fail(msg);
        }
        let t = self.tok;
        self.adv()?;
        Ok(t)
    }

    // ------------------------------------------------------------ код

    fn put(&mut self, off: usize, b: u8) {
        self.out.put(off, b);
    }

    fn emit(&mut self, w: u32) -> R<()> {
        let o = POOL + self.code;
        if o + 3 > self.tg.text_cap {
            return self.fail(tr!("program exceeds slot capacity (too much code)", "программа не помещается в слот (слишком много кода)"));
        }
        self.put(o, w as u8);
        self.put(o + 1, (w >> 8) as u8);
        self.put(o + 2, (w >> 16) as u8);
        self.code += 3;
        Ok(())
    }

    fn patch(&mut self, at: usize, w: u32) {
        let o = POOL + at;
        self.put(o, w as u8);
        self.put(o + 1, (w >> 8) as u8);
        self.put(o + 2, (w >> 16) as u8);
    }

    fn align4(&mut self) -> R<()> {
        while self.code % 4 != 0 {
            if POOL + self.code + 1 > self.tg.text_cap {
                return self.fail(tr!("program exceeds slot capacity", "программа не помещается в слот"));
            }
            let o = POOL + self.code;
            self.put(o, 0);
            self.code += 1;
        }
        Ok(())
    }

    fn pc(&self) -> u32 {
        self.tg.text_base + (POOL + self.code) as u32
    }

    fn lit(&mut self, v: u32) -> R<u32> {
        let n = self.ws.nlit;
        let i = match self.ws.lits[..n].iter().position(|&x| x == v) {
            Some(i) => i,
            None => {
                if n == MAXLIT {
                    return self.fail(tr!("too many 32-bit constants (maximum 256)", "слишком много 32-битных констант (больше 256)"));
                }
                self.ws.lits[n] = v;
                self.ws.nlit += 1;
                for (k, b) in v.to_le_bytes().into_iter().enumerate() {
                    self.put(4 * n + k, b);
                }
                n
            }
        };
        Ok(self.tg.text_base + 4 * i as u32)
    }

    fn l32r(&mut self, r: u32, v: u32) -> R<()> {
        let a = self.lit(v)?;
        let base = (self.pc() + 3) & !3;
        let d = (a as i32 - base as i32) >> 2;
        if !(-65536..0).contains(&d) {
            return self.fail(tr!("constant out of L32R range", "константа вне досягаемости L32R"));
        }
        self.emit(l32r(r, d as u32 & 0xffff))
    }

    fn li(&mut self, r: u32, v: i32) -> R<()> {
        if (-2048..=2047).contains(&v) {
            self.emit(movi(r, v))
        } else {
            self.l32r(r, v as u32)
        }
    }

    fn reg(&self, d: u32) -> u32 {
        RBASE + d
    }

    fn top(&self) -> u32 {
        RBASE + self.depth - 1
    }

    fn push(&mut self) -> R<u32> {
        if self.depth == MAXDEPTH {
            return self.fail(tr!("expression too complex. Split it into temporary variables", "выражение слишком сложное: разбейте его временными переменными"));
        }
        self.depth += 1;
        Ok(self.top())
    }

    fn pop(&mut self) {
        self.depth -= 1;
    }

    fn ld_frame(&mut self, r: u32, off: u32) -> R<()> {
        if off <= 1020 {
            self.emit(l32i(r, 1, off))
        } else {
            self.li(8, off as i32)?;
            self.emit(add(8, 8, 1))?;
            self.emit(l32i(r, 8, 0))
        }
    }

    fn st_frame(&mut self, r: u32, off: u32) -> R<()> {
        if off <= 1020 {
            self.emit(s32i(r, 1, off))
        } else {
            self.li(8, off as i32)?;
            self.emit(add(8, 8, 1))?;
            self.emit(s32i(r, 8, 0))
        }
    }

    fn frame_addr(&mut self, r: u32, off: u32) -> R<()> {
        if off < 128 {
            self.emit(addi(r, 1, off as i32))
        } else {
            self.li(r, off as i32)?;
            self.emit(add(r, r, 1))
        }
    }

    fn glob_addr(&mut self, r: u32, off: u32) -> R<()> {
        let a = self.tg.data_base + off;
        self.l32r(r, a)
    }

    /// Вызов функции среды: `regs` → a10.., затем константы `extras`.
    fn call_rt(&mut self, f: Rt, regs: &[u32], extras: &[i32], ret: Option<u32>) -> R<()> {
        let mut k = 10;
        for &r in regs {
            if r != k {
                self.emit(mov(k, r))?;
            }
            k += 1;
        }
        for &e in extras {
            self.li(k, e)?;
            k += 1;
        }
        let addr = self.tg.rt[f as usize];
        self.l32r(8, addr)?;
        self.emit(callx8(8))?;
        if let Some(r) = ret {
            self.emit(mov(r, 10))?;
        }
        self.lastk = None;
        Ok(())
    }

    /// Вызов с аргументами из `n` верхних регистров (они снимаются со стека).
    fn rt_top(&mut self, f: Rt, n: u32, extras: &[i32], ret: bool) -> R<()> {
        let mut regs = [0u32; 6];
        for i in 0..n {
            regs[i as usize] = self.reg(self.depth - n + i);
        }
        self.depth -= n;
        let r = if ret { Some(self.push()?) } else { None };
        self.call_rt(f, &regs[..n as usize], extras, r)
    }

    fn line(&self) -> i32 {
        self.tok.line as i32
    }

    fn fail_block(&mut self, code: i32, a: Option<u32>, b: Option<u32>) -> R<()> {
        match a {
            Some(a) => self.emit(mov(12, a))?,
            None => self.li(12, 0)?,
        }
        match b {
            Some(b) => self.emit(mov(13, b))?,
            None => self.li(13, 0)?,
        }
        self.li(10, code)?;
        let l = self.line();
        self.li(11, l)?;
        let addr = self.tg.rt[Rt::Fail as usize];
        self.l32r(8, addr)?;
        self.emit(callx8(8))
    }

    /// Если условие `cond(s, t)` ложно — ошибка выполнения `code`.
    fn guard_bcc(&mut self, cond: u32, s: u32, t: u32, code: i32, a: Option<u32>, b: Option<u32>) -> R<()> {
        let at = self.code;
        self.emit(bcc(cond, s, t, 0))?;
        self.fail_block(code, a, b)?;
        let d = self.code as i32 - (at as i32 + 4);
        if d > 127 {
            return self.fail(tr!("internal error: check block too long", "внутренняя ошибка: длинный блок проверки"));
        }
        self.patch(at, bcc(cond, s, t, d));
        Ok(())
    }

    fn guard_nz(&mut self, s: u32, code: i32) -> R<()> {
        let at = self.code;
        self.emit(bnez(s, 0))?;
        self.fail_block(code, None, None)?;
        let d = self.code as i32 - (at as i32 + 4);
        self.patch(at, bnez(s, d));
        Ok(())
    }

    // ------------------------------------------------------------ метки

    fn new_label(&mut self) -> R<u16> {
        if self.ws.nlab == MAXLAB {
            return self.fail(tr!("too many jumps in program", "слишком много переходов в программе"));
        }
        let l = self.ws.nlab;
        self.ws.labels[l] = UNSET;
        self.ws.nlab += 1;
        Ok(l as u16)
    }

    fn place(&mut self, l: u16) {
        self.ws.labels[l as usize] = self.code as u16;
        self.lastk = None;
    }

    fn jmp(&mut self, l: u16) -> R<()> {
        let tgt = self.ws.labels[l as usize];
        if tgt != UNSET {
            let d = tgt as i32 - (self.code as i32 + 4);
            return self.emit(j(d));
        }
        if self.ws.njfix == MAXJFIX {
            return self.fail(tr!("too many jumps in program", "слишком много переходов в программе"));
        }
        self.ws.jfix[self.ws.njfix] = (self.code as u16, l);
        self.ws.njfix += 1;
        self.emit(j(0))
    }

    /// Переход на `l`, если r == 0.
    fn jz(&mut self, r: u32, l: u16) -> R<()> {
        self.emit(bnez(r, 2))?;
        self.jmp(l)
    }

    /// Переход на `l`, если r != 0.
    fn jnz(&mut self, r: u32, l: u16) -> R<()> {
        self.emit(beqz(r, 2))?;
        self.jmp(l)
    }

    // ------------------------------------------------------------ данные

    fn dalloc(&mut self, size: usize, align: usize) -> R<u32> {
        let off = self.dlen.next_multiple_of(align);
        if off + size > self.data.len() {
            return self.fail(tr!("slot data exhausted by globals and strings", "не хватает памяти данных слота (глобальные переменные и строки)"));
        }
        self.dlen = off + size;
        Ok(off as u32)
    }

    /// Строковый литерал (и склеенные соседние) → данные. Возвращает (смещение, длина).
    fn str_lit(&mut self) -> R<(u32, u32)> {
        let start = self.dlen;
        let mut n = 0usize;
        while self.tok.t == T::Str {
            let t = self.tok;
            let raw = &self.s[t.start as usize + 1..(t.start + t.len) as usize - 1];
            let mut i = 0;
            while i < raw.len() {
                let (b, adv) = if raw[i] == b'\\' {
                    match unescape(&raw[i..]) {
                        Some(x) => x,
                        None => return self.fail_at(t, tr!("unknown escape sequence", "неизвестная escape-последовательность")),
                    }
                } else {
                    (raw[i], 1)
                };
                if start + n >= self.data.len() {
                    return self.fail(tr!("insufficient slot data for strings", "не хватает памяти данных слота для строк"));
                }
                self.data[start + n] = b;
                n += 1;
                i += adv;
            }
            self.adv()?;
        }
        self.dlen = start + n;
        Ok((start as u32, n as u32))
    }

    // ------------------------------------------------------------ переменные

    fn find_var(&self, t: &Tok) -> Option<Var> {
        let name = self.text(t);
        for i in (0..self.ws.nloc).rev() {
            let v = self.ws.loc[i];
            if &self.s[v.ns as usize..(v.ns + v.nl) as usize] == name {
                return Some(v);
            }
        }
        for i in 0..self.ws.nglob {
            let v = self.ws.glob[i];
            if &self.s[v.ns as usize..(v.ns + v.nl) as usize] == name {
                return Some(v);
            }
        }
        None
    }

    fn find_fn(&self, t: &Tok) -> Option<usize> {
        let name = self.text(t);
        (0..self.ws.nfn).find(|&i| {
            let f = &self.ws.fns[i];
            &self.s[f.ns as usize..(f.ns + f.nl) as usize] == name
        })
    }

    fn alloc_local(&mut self, size: u32) -> R<u32> {
        let off = self.frame;
        self.frame += size.next_multiple_of(4);
        if self.frame > 32000 {
            return self.fail(tr!("too many local variables in function (frame exceeds 32 KiB)", "слишком много локальных переменных в функции (кадр > 32 КБ)"));
        }
        Ok(off)
    }

    fn add_local(&mut self, name: Tok, v: Var) -> R<()> {
        // Повторное объявление в той же области — ошибка.
        let scope_start = if self.ws.nscope > 0 { self.ws.scopes[self.ws.nscope - 1] as usize } else { 0 };
        let nm = self.text(&name);
        for i in scope_start..self.ws.nloc {
            let o = self.ws.loc[i];
            if &self.s[o.ns as usize..(o.ns + o.nl) as usize] == nm {
                return self.fail_at(name, tr!("variable already declared in this scope", "переменная уже объявлена в этой области"));
            }
        }
        if self.ws.nloc == MAXLOC {
            return self.fail_at(name, tr!("too many local variables", "слишком много локальных переменных"));
        }
        let mut v = v;
        v.ns = name.start;
        v.nl = name.len;
        self.ws.loc[self.ws.nloc] = v;
        self.ws.nloc += 1;
        Ok(())
    }

    fn open_scope(&mut self) -> R<()> {
        if self.ws.nscope == MAXSCOPE {
            return self.fail(tr!("block nesting too deep", "слишком глубокая вложенность блоков"));
        }
        self.ws.scopes[self.ws.nscope] = self.ws.nloc as u16;
        self.ws.nscope += 1;
        Ok(())
    }

    fn emit_free(&mut self, v: Var) -> R<()> {
        self.ld_frame(10, v.off)?;
        let f = if v.ty == Ty::Str { Rt::SFree } else { Rt::VFree };
        let addr = self.tg.rt[f as usize];
        self.l32r(8, addr)?;
        self.emit(callx8(8))?;
        self.lastk = None;
        Ok(())
    }

    /// Освободить владеемые объекты локальных переменных `from..nloc`.
    fn free_locals(&mut self, from: usize) -> R<()> {
        for i in (from..self.ws.nloc).rev() {
            let v = self.ws.loc[i];
            if v.owned {
                self.emit_free(v)?;
            }
        }
        Ok(())
    }

    fn close_scope(&mut self, emit: bool) -> R<()> {
        self.ws.nscope -= 1;
        let from = self.ws.scopes[self.ws.nscope] as usize;
        if emit {
            self.free_locals(from)?;
        }
        self.ws.nloc = from;
        Ok(())
    }

    // ------------------------------------------------------------ значения

    fn rvalue(&mut self, v: V) -> R<V> {
        match v.k {
            Kd::R(_) => Ok(v),
            Kd::Void => self.fail(tr!("expected a value, found a void expression", "здесь нужно значение, а выражение имеет тип void")),
            Kd::L(lv) => {
                self.lv_load(lv)?;
                Ok(V::r(v.ty, false))
            }
        }
    }

    fn lv_load(&mut self, lv: Lv) -> R<()> {
        match lv {
            Lv::Loc(off) => {
                let r = self.push()?;
                self.ld_frame(r, off)?;
            }
            Lv::Glob(off) => {
                let r = self.push()?;
                self.glob_addr(8, off)?;
                self.emit(l32i(r, 8, 0))?;
            }
            Lv::RefLoc(off) => {
                let r = self.push()?;
                self.ld_frame(r, off)?;
                self.emit(l32i(r, r, 0))?;
            }
            Lv::Mem => {
                let r = self.top();
                self.emit(l32i(r, r, 0))?;
            }
            Lv::MemC => {
                let r = self.top();
                self.emit(l8ui(r, r, 0))?;
            }
            Lv::VecEl | Lv::VecElC | Lv::StrCh => {
                let h = self.reg(self.depth - 2);
                let i = self.reg(self.depth - 1);
                let f = if lv == Lv::StrCh { Rt::SPtr } else { Rt::VPtr };
                let l = self.line();
                self.call_rt(f, &[h, i], &[l], Some(h))?;
                self.pop();
                if lv == Lv::VecEl {
                    self.emit(l32i(h, h, 0))?;
                } else {
                    self.emit(l8ui(h, h, 0))?;
                }
            }
            Lv::Arr { .. } => return self.fail(tr!("array requires an index", "массив нельзя использовать как значение — нужен индекс")),
        }
        self.lastk = None;
        Ok(())
    }

    /// Скопировать регистры места (для составного присваивания).
    fn lv_dup(&mut self, lv: Lv) -> R<()> {
        let n = lv.nregs();
        let base = self.depth - n;
        for k in 0..n {
            let r = self.push()?;
            let src = self.reg(base + k);
            self.emit(mov(r, src))?;
        }
        Ok(())
    }

    /// Адрес места → верхний регистр. Возвращает true, если место — байт.
    fn lv_addr(&mut self, lv: Lv) -> R<bool> {
        match lv {
            Lv::Loc(off) => {
                let r = self.push()?;
                self.frame_addr(r, off)?;
                Ok(false)
            }
            Lv::Glob(off) => {
                let r = self.push()?;
                self.glob_addr(r, off)?;
                Ok(false)
            }
            Lv::RefLoc(off) => {
                let r = self.push()?;
                self.ld_frame(r, off)?;
                Ok(false)
            }
            Lv::Mem => Ok(false),
            Lv::MemC => Ok(true),
            Lv::VecEl | Lv::VecElC | Lv::StrCh => {
                let h = self.reg(self.depth - 2);
                let i = self.reg(self.depth - 1);
                let f = if lv == Lv::StrCh { Rt::SPtr } else { Rt::VPtr };
                let l = self.line();
                self.call_rt(f, &[h, i], &[l], Some(h))?;
                self.pop();
                Ok(lv != Lv::VecEl)
            }
            Lv::Arr { .. } => self.fail(tr!("cannot pass or modify an entire array", "массив целиком нельзя передать или изменить")),
        }
    }

    /// Запись скаляра: стек [регистры места…, значение]. keep — оставить значение результатом.
    fn store_scalar(&mut self, lv: Lv, ty: Ty, keep: bool) -> R<V> {
        let v = self.top();
        match lv {
            Lv::Loc(off) => {
                self.st_frame(v, off)?;
                if !keep {
                    self.pop();
                }
            }
            Lv::Glob(off) => {
                self.glob_addr(8, off)?;
                self.emit(s32i(v, 8, 0))?;
                if !keep {
                    self.pop();
                }
            }
            Lv::RefLoc(off) => {
                self.ld_frame(8, off)?;
                self.emit(s32i(v, 8, 0))?;
                if !keep {
                    self.pop();
                }
            }
            Lv::Mem | Lv::MemC => {
                let p = self.reg(self.depth - 2);
                if lv == Lv::Mem {
                    self.emit(s32i(v, p, 0))?;
                } else {
                    self.emit(s8i(v, p, 0))?;
                }
                if keep {
                    self.emit(mov(p, v))?;
                    self.pop();
                } else {
                    self.depth -= 2;
                }
            }
            Lv::VecEl | Lv::VecElC | Lv::StrCh => {
                let h = self.reg(self.depth - 3);
                let i = self.reg(self.depth - 2);
                let f = if lv == Lv::StrCh { Rt::SPtr } else { Rt::VPtr };
                let l = self.line();
                self.call_rt(f, &[h, i], &[l], Some(h))?;
                if lv == Lv::VecEl {
                    self.emit(s32i(v, h, 0))?;
                } else {
                    self.emit(s8i(v, h, 0))?;
                }
                if keep {
                    self.emit(mov(h, v))?;
                    self.depth -= 2;
                } else {
                    self.depth -= 3;
                }
            }
            Lv::Arr { .. } => return self.fail(tr!("cannot assign to an entire array", "массиву целиком нельзя присвоить значение")),
        }
        self.lastk = None;
        Ok(if keep { V::r(ty, false) } else { V::VOID })
    }

    /// Запись string/vector: стек [регистры места…, источник].
    fn store_obj(&mut self, lv: Lv, ty: Ty, owned: bool) -> R<()> {
        let f = if ty == Ty::Str { Rt::SAssign } else { Rt::VAssign };
        let src = self.top();
        match lv {
            Lv::Loc(off) | Lv::Glob(off) => {
                let d = self.push()?;
                if let Lv::Loc(_) = lv {
                    self.ld_frame(d, off)?;
                } else {
                    self.glob_addr(8, off)?;
                    self.emit(l32i(d, 8, 0))?;
                }
                self.call_rt(f, &[d, src], &[owned as i32], None)?;
                self.depth -= 2;
            }
            Lv::VecEl => {
                let h = self.reg(self.depth - 3);
                let i = self.reg(self.depth - 2);
                let l = self.line();
                self.call_rt(Rt::VPtr, &[h, i], &[l], Some(h))?;
                self.emit(l32i(i, h, 0))?;
                self.call_rt(f, &[i, src], &[owned as i32], None)?;
                self.depth -= 3;
            }
            _ => return self.fail(tr!("cannot assign a string or vector here", "сюда нельзя присвоить string/vector")),
        }
        Ok(())
    }

    /// Освободить верхнее значение, если это владеемый объект; иначе просто снять.
    fn discard(&mut self, v: V) -> R<()> {
        match v.k {
            Kd::Void => Ok(()),
            Kd::L(lv) => {
                self.depth -= lv.nregs();
                Ok(())
            }
            Kd::R(owned) => {
                if owned && v.ty.is_obj() {
                    let f = if v.ty == Ty::Str { Rt::SFree } else { Rt::VFree };
                    self.rt_top(f, 1, &[], false)
                } else {
                    self.pop();
                    Ok(())
                }
            }
        }
    }

    /// Сделать верхний объект владеемым (клонировать заимствованный).
    fn own(&mut self, v: V) -> R<V> {
        if v.ty.is_obj() && v.k == Kd::R(false) {
            let f = if v.ty == Ty::Str { Rt::SClone } else { Rt::VClone };
            let r = self.top();
            self.call_rt(f, &[r], &[], Some(r))?;
        }
        Ok(V::r(v.ty, v.ty.is_obj()))
    }

    fn bool_norm(&mut self, r: u32) -> R<()> {
        self.emit(movi(8, 0))?;
        self.emit(beqz(r, 2))?;
        self.emit(movi(8, 1))?;
        self.emit(mov(r, 8))
    }

    /// Преобразование значения в регистре r.
    fn conv_reg(&mut self, r: u32, from: Ty, to: Ty) -> R<()> {
        if from == to {
            return Ok(());
        }
        match (from, to) {
            (Ty::Char | Ty::Bool, Ty::Int) => Ok(()),
            (Ty::Int | Ty::Bool, Ty::Char) => {
                if from == Ty::Int {
                    self.li(8, 255)?;
                    self.emit(and(r, r, 8))?;
                }
                Ok(())
            }
            (Ty::Int | Ty::Char, Ty::Bool) => self.bool_norm(r),
            (Ty::Int | Ty::Char | Ty::Bool, Ty::Float) => {
                // Только что загруженная константа — переписываем на месте.
                if let Some((st, end, val, kr)) = self.lastk {
                    if end == self.code && kr == r {
                        self.code = st;
                        self.lastk = None;
                        return self.li(r, (val as f32).to_bits() as i32);
                    }
                }
                self.call_rt(Rt::FConv, &[r], &[0], Some(r))
            }
            (Ty::Float, Ty::Int) => self.call_rt(Rt::FConv, &[r], &[1], Some(r)),
            (Ty::Float, Ty::Char) => {
                self.call_rt(Rt::FConv, &[r], &[1], Some(r))?;
                self.li(8, 255)?;
                self.emit(and(r, r, 8))
            }
            (Ty::Float, Ty::Bool) => self.call_rt(Rt::FRel, &[r], &[0, fop::TRUTH], Some(r)),
            (Ty::Str, _) | (_, Ty::Str) => self.fail(tr!("cannot convert between strings and numbers implicitly. Use to_string or stoi", "нельзя неявно преобразовать string в число и обратно (to_string, stoi)")),
            _ => self.fail(tr!("incompatible types", "несовместимые типы")),
        }
    }

    fn conv_top(&mut self, v: V, to: Ty) -> R<V> {
        if v.ty == to {
            return Ok(v);
        }
        if v.ty.is_obj() || to.is_obj() {
            return self.fail(match (v.ty, to) {
                (Ty::Str, t) if t.is_num() => tr!("cannot convert string to number implicitly. Use stoi() or stof()", "string не превращается в число неявно: используйте stoi()/stof()"),
                (f, Ty::Str) if f.is_num() => tr!("cannot convert number to string implicitly. Use to_string()", "число не превращается в string неявно: используйте to_string()"),
                (Ty::Vec(_), _) | (_, Ty::Vec(_)) => tr!("incompatible types: unexpected vector", "несовместимые типы: vector здесь не подходит"),
                _ => tr!("incompatible types", "несовместимые типы"),
            });
        }
        let r = self.top();
        self.conv_reg(r, v.ty, to)?;
        Ok(V::r(to, false))
    }

    /// Логическая истинность верхнего значения → 0/≠0 (целое).
    fn truth(&mut self, v: V) -> R<()> {
        match v.ty {
            Ty::Int | Ty::Char | Ty::Bool => Ok(()),
            Ty::Float => {
                let r = self.top();
                self.call_rt(Rt::FRel, &[r], &[0, fop::TRUTH], Some(r))
            }
            _ => self.fail(tr!("condition must be numeric. Use .empty() for strings", "условие должно быть числом (для string используйте .empty())")),
        }
    }

    fn push_int(&mut self, v: i32, ty: Ty) -> R<V> {
        let r = self.push()?;
        let st = self.code;
        self.li(r, v)?;
        self.lastk = Some((st, self.code, v, r));
        Ok(V::r(ty, false))
    }

    // ------------------------------------------------------------ программа

    fn program(&mut self) -> R<Output> {
        self.adv()?;
        while self.tok.t != T::Eof {
            self.top_decl()?;
        }
        // Проверки и стартовая заглушка.
        let main_tok = self.tok;
        let mut main = None;
        for i in 0..self.ws.nfn {
            let f = self.ws.fns[i];
            if &self.s[f.ns as usize..(f.ns + f.nl) as usize] == b"main" {
                main = Some(i);
            }
        }
        let Some(mi) = main else { return self.fail_at(main_tok, tr!("missing main()", "нет функции main()")) };
        let mf = self.ws.fns[mi];
        if mf.addr == u32::MAX {
            return self.fail_at(main_tok, tr!("main() declared but not defined", "main() объявлена, но не определена"));
        }
        for k in 0..self.ws.ncfix {
            let (_, fi) = self.ws.cfix[k];
            let f = self.ws.fns[fi as usize];
            if f.addr == u32::MAX {
                let t = Tok { t: T::Id, start: f.ns, len: f.nl, line: 0, col: 0, v: 0 };
                return self.fail_at(t, tr!("function declared and called but not defined", "функция объявлена и вызвана, но не определена"));
            }
        }
        self.align4()?;
        let entry_off = self.code;
        self.emit(entry(1, 32))?;
        for k in 0..self.ws.nginit {
            match self.ws.ginit[k] {
                GInit::None => {}
                GInit::SLit { off, lit, len } => {
                    let a = (self.tg.data_base + lit) as i32;
                    self.call_rt(Rt::SLit, &[], &[a, len as i32], Some(2))?;
                    self.glob_addr(8, off)?;
                    self.emit(s32i(2, 8, 0))?;
                }
                GInit::SNew { off } => {
                    self.call_rt(Rt::SNew, &[], &[], Some(2))?;
                    self.glob_addr(8, off)?;
                    self.emit(s32i(2, 8, 0))?;
                }
                GInit::VNew { off, kind } => {
                    self.call_rt(Rt::VNew, &[], &[kind], Some(2))?;
                    self.glob_addr(8, off)?;
                    self.emit(s32i(2, 8, 0))?;
                }
                GInit::VArr { off, kind, arr, n } => {
                    let a = (self.tg.data_base + arr) as i32;
                    self.call_rt(Rt::VFromArr, &[], &[kind, a, n as i32], Some(2))?;
                    self.glob_addr(8, off)?;
                    self.emit(s32i(2, 8, 0))?;
                }
            }
        }
        let d = mf.addr as i32 - ((self.code as i32 & !3) + 4);
        self.emit(call8(d >> 2))?;
        if mf.ret == Ty::Void {
            self.emit(movi(3, 0))?;
        } else {
            self.emit(mov(3, 10))?;
        }
        for k in 0..self.ws.nginit {
            let (off, f) = match self.ws.ginit[k] {
                GInit::None => continue,
                GInit::SLit { off, .. } | GInit::SNew { off } => (off, Rt::SFree),
                GInit::VNew { off, .. } | GInit::VArr { off, .. } => (off, Rt::VFree),
            };
            self.glob_addr(8, off)?;
            self.emit(l32i(2, 8, 0))?;
            self.call_rt(f, &[2], &[], None)?;
        }
        self.emit(mov(2, 3))?;
        self.emit(RETW)?;

        // Переходы и вызовы.
        for k in 0..self.ws.njfix {
            let (at, l) = self.ws.jfix[k];
            let tgt = self.ws.labels[l as usize];
            if tgt == UNSET {
                return self.fail(tr!("internal error: unresolved label", "внутренняя ошибка: метка без места"));
            }
            let d = tgt as i32 - (at as i32 + 4);
            self.patch(at as usize, j(d));
        }
        for k in 0..self.ws.ncfix {
            let (at, fi) = self.ws.cfix[k];
            let f = self.ws.fns[fi as usize];
            let d = f.addr as i32 - ((at as i32 & !3) + 4);
            self.patch(at as usize, call8(d >> 2));
        }
        self.align4()?;
        let text_len = POOL + self.code;
        let data_len = self.dlen.next_multiple_of(4);
        if text_len + data_len > self.tg.text_cap {
            return self.fail(tr!("program exceeds slot capacity (code + data)", "программа не помещается в слот (код + данные)"));
        }
        Ok(Output {
            text_len,
            data_len,
            entry: self.tg.text_base + (POOL + entry_off) as u32,
            funcs: self.ws.nfn,
            code_len: self.code,
            lits: self.ws.nlit,
        })
    }

    fn is_type_start(&mut self) -> R<bool> {
        Ok(match self.tok.t {
            T::Kw(
                K::Int | K::Char | K::Bool | K::Float | K::Double | K::Void | K::Vector | K::Const | K::Unsigned
                | K::Long | K::Short | K::Auto | K::Struct,
            ) => true,
            T::Kw(K::String) => !matches!(self.peek()?.t, T::P(P::ColonColon | P::LParen)),
            _ => false,
        })
    }

    /// Тип: возвращает (тип, const).
    fn parse_type(&mut self) -> R<(Ty, bool)> {
        let mut cst = false;
        while self.is_kw(K::Const) {
            cst = true;
            self.adv()?;
        }
        let t = match self.tok.t {
            T::Kw(K::Unsigned | K::Long | K::Short) => {
                let mut ty = Ty::Int;
                while matches!(self.tok.t, T::Kw(K::Unsigned | K::Long | K::Short)) {
                    self.adv()?;
                }
                if self.is_kw(K::Int) {
                    self.adv()?;
                } else if self.is_kw(K::Char) {
                    self.adv()?;
                    ty = Ty::Char;
                } else if self.is_kw(K::Double) {
                    self.adv()?;
                    ty = Ty::Float;
                }
                return Ok((ty, cst));
            }
            T::Kw(K::Int) => Ty::Int,
            T::Kw(K::Char) => Ty::Char,
            T::Kw(K::Bool) => Ty::Bool,
            T::Kw(K::Float | K::Double) => Ty::Float,
            T::Kw(K::Void) => Ty::Void,
            T::Kw(K::String) => Ty::Str,
            T::Kw(K::Vector) => {
                self.adv()?;
                self.expect_p(P::Lt, tr!("expected <type> after vector", "после vector нужен <тип>"))?;
                let e = match self.tok.t {
                    T::Kw(K::Int | K::Unsigned | K::Long | K::Short) => El::Int,
                    T::Kw(K::Char) => El::Char,
                    T::Kw(K::Bool) => El::Bool,
                    T::Kw(K::Float | K::Double) => El::Float,
                    T::Kw(K::String) => El::Str,
                    T::Kw(K::Vector) => return self.fail(tr!("nested vectors are not supported", "vector<vector<…>> пока не поддерживается")),
                    _ => return self.fail(tr!("vector<T> requires int, char, bool, float, double or string", "vector<T>: T — int, char, bool, float, double или string")),
                };
                self.adv()?;
                while matches!(self.tok.t, T::Kw(K::Int | K::Long)) {
                    self.adv()?;
                }
                if self.is_p(P::Shr) {
                    return self.fail(tr!("nested vectors are not supported", "vector<vector<…>> пока не поддерживается"));
                }
                self.expect_p(P::Gt, tr!("expected '>' after vector element type", "vector<T: нужна закрывающая >"))?;
                return Ok((Ty::Vec(e), cst));
            }
            T::Kw(K::Auto) => return self.fail(tr!("auto is unsupported. Specify a type", "auto не поддерживается: укажите тип")),
            T::Kw(K::Struct) => return self.fail(tr!("struct is not supported", "struct пока не поддерживается")),
            _ => return self.fail(tr!("expected a type", "ожидался тип")),
        };
        self.adv()?;
        Ok((t, cst))
    }

    fn top_decl(&mut self) -> R<()> {
        if self.is_kw(K::Using) {
            while !self.is_p(P::Semi) && self.tok.t != T::Eof {
                self.adv()?;
            }
            return self.expect_p(P::Semi, tr!("expected ';'", "нужна ;"));
        }
        if self.is_p(P::Semi) {
            return self.adv();
        }
        if !self.is_type_start()? {
            return self.fail(tr!("expected a function or global variable declaration", "ожидалось объявление функции или глобальной переменной"));
        }
        let (ty, cst) = self.parse_type()?;
        let name = self.ident(tr!("expected a name", "ожидалось имя"))?;
        if self.is_p(P::LParen) {
            return self.function(ty, name);
        }
        self.global_decl(ty, cst, name)
    }

    // ------------------------------------------------------------ константы

    fn const_num(&mut self) -> R<(Ty, i32)> {
        let (t1, mut v1) = self.const_term()?;
        while self.is_p(P::Plus) || self.is_p(P::Minus) {
            let op = self.tok.t;
            self.adv()?;
            let (t2, v2) = self.const_term()?;
            if t1 != Ty::Int || t2 != Ty::Int {
                return self.fail(tr!("only float literals are allowed in constant expressions", "в константном выражении с float допускается только литерал"));
            }
            v1 = if op == T::P(P::Plus) { v1.wrapping_add(v2) } else { v1.wrapping_sub(v2) };
        }
        Ok((t1, v1))
    }

    fn const_term(&mut self) -> R<(Ty, i32)> {
        let (t1, mut v1) = self.const_atom()?;
        while self.is_p(P::Star) || self.is_p(P::Slash) || self.is_p(P::Percent) {
            let op = self.tok.t;
            self.adv()?;
            let (t2, v2) = self.const_atom()?;
            if t1 != Ty::Int || t2 != Ty::Int {
                return self.fail(tr!("only float literals are allowed in constant expressions", "в константном выражении с float допускается только литерал"));
            }
            if op != T::P(P::Star) && v2 == 0 {
                return self.fail(tr!("division by zero in constant expression", "деление на ноль в константе"));
            }
            v1 = match op {
                T::P(P::Star) => v1.wrapping_mul(v2),
                T::P(P::Slash) => v1.wrapping_div(v2),
                _ => v1.wrapping_rem(v2),
            };
        }
        Ok((t1, v1))
    }

    fn const_atom(&mut self) -> R<(Ty, i32)> {
        let t = self.tok;
        match t.t {
            T::P(P::Minus) => {
                self.adv()?;
                let (ty, v) = self.const_atom()?;
                Ok(if ty == Ty::Float { (ty, v ^ i32::MIN) } else { (ty, v.wrapping_neg()) })
            }
            T::P(P::Plus) => {
                self.adv()?;
                self.const_atom()
            }
            T::P(P::LParen) => {
                self.adv()?;
                let r = self.const_num()?;
                self.expect_p(P::RParen, tr!("expected ')'", "нужна )"))?;
                Ok(r)
            }
            T::Int => {
                self.adv()?;
                Ok((Ty::Int, t.v))
            }
            T::Chr => {
                self.adv()?;
                Ok((Ty::Int, t.v))
            }
            T::Flt => {
                self.adv()?;
                Ok((Ty::Float, t.v))
            }
            T::Kw(K::True) => {
                self.adv()?;
                Ok((Ty::Int, 1))
            }
            T::Kw(K::False) => {
                self.adv()?;
                Ok((Ty::Int, 0))
            }
            T::Id => {
                if let Some(c) = self.builtin_const(&t) {
                    self.adv()?;
                    return Ok(c);
                }
                match self.find_var(&t).and_then(|v| v.cval) {
                    Some(c) => {
                        self.adv()?;
                        Ok((Ty::Int, c))
                    }
                    None => self.fail(tr!("expected a literal, #define or const int", "нужна константа (литерал, #define или const int)")),
                }
            }
            _ => self.fail(tr!("expected a constant", "нужна константа")),
        }
    }

    fn builtin_const(&self, t: &Tok) -> Option<(Ty, i32)> {
        let f = |x: f32| Some((Ty::Float, x.to_bits() as i32));
        match self.text(t) {
            b"M_PI" => f(core::f32::consts::PI),
            b"M_E" => f(core::f32::consts::E),
            b"M_SQRT2" => f(core::f32::consts::SQRT_2),
            b"M_LN2" => f(core::f32::consts::LN_2),
            b"M_LN10" => f(core::f32::consts::LN_10),
            b"M_PI_2" => f(core::f32::consts::FRAC_PI_2),
            b"INFINITY" | b"HUGE_VAL" => f(f32::INFINITY),
            b"NAN" => f(f32::NAN),
            b"INT_MAX" => Some((Ty::Int, i32::MAX)),
            b"INT_MIN" => Some((Ty::Int, i32::MIN)),
            b"RAND_MAX" => Some((Ty::Int, 0x7fff_ffff)),
            b"EXIT_SUCCESS" => Some((Ty::Int, 0)),
            b"EXIT_FAILURE" => Some((Ty::Int, 1)),
            b"npos" => Some((Ty::Int, -1)),
            n if self.ws.lx.mtools => crate::abi::hw::CONSTS.iter().find(|(c, _)| c.as_bytes() == n).map(|&(_, v)| (Ty::Int, v)),
            _ => None,
        }
    }

    fn write_data(&mut self, off: u32, ty: Ty, v: i32) {
        let o = off as usize;
        match ty {
            Ty::Char => self.data[o] = v as u8,
            _ => self.data[o..o + 4].copy_from_slice(&v.to_le_bytes()),
        }
    }

    fn const_of(&mut self, want: Ty) -> R<i32> {
        let t0 = self.tok;
        let (ty, v) = self.const_num()?;
        Ok(match (ty, want) {
            (Ty::Float, Ty::Float) => v,
            (Ty::Int, Ty::Float) => (v as f32).to_bits() as i32,
            (Ty::Float, _) => f32::from_bits(v as u32) as i32,
            (_, Ty::Bool) => (v != 0) as i32,
            (_, Ty::Char) => v & 0xff,
            (_, Ty::Int) => v,
            _ => return self.fail_at(t0, tr!("invalid constant", "неподходящая константа")),
        })
    }

    fn array_size(&mut self) -> R<u32> {
        let t0 = self.tok;
        let (ty, n) = self.const_num()?;
        if ty != Ty::Int || n <= 0 || n > 8192 {
            return self.fail_at(t0, tr!("array size must be an integer constant from 1 to 8192", "размер массива — целая константа 1..8192"));
        }
        Ok(n as u32)
    }

    // ------------------------------------------------------------ глобальные

    fn add_glob(&mut self, name: Tok, v: Var) -> R<()> {
        if self.find_var(&name).is_some() || self.find_fn(&name).is_some() {
            return self.fail_at(name, tr!("name already in use", "имя уже занято"));
        }
        if self.ws.nglob == MAXGLOB {
            return self.fail_at(name, tr!("too many global variables", "слишком много глобальных переменных"));
        }
        let mut v = v;
        v.ns = name.start;
        v.nl = name.len;
        v.glob = true;
        self.ws.glob[self.ws.nglob] = v;
        self.ws.nglob += 1;
        Ok(())
    }

    fn add_ginit(&mut self, g: GInit) -> R<()> {
        if self.ws.nginit == MAXGINIT {
            return self.fail(tr!("too many global strings or vectors", "слишком много глобальных string/vector"));
        }
        self.ws.ginit[self.ws.nginit] = g;
        self.ws.nginit += 1;
        Ok(())
    }

    fn global_decl(&mut self, ty: Ty, cst: bool, first: Tok) -> R<()> {
        if ty == Ty::Void {
            return self.fail_at(first, tr!("variable cannot have type void", "переменная не может иметь тип void"));
        }
        let mut name = first;
        loop {
            if self.eat_p(P::LBrack)? {
                if ty.is_obj() {
                    return self.fail(tr!("arrays of strings or vectors are unsupported. Use vector<string>", "массивы string/vector не поддерживаются — используйте vector<string>"));
                }
                let esz = if ty == Ty::Char { 1 } else { 4 };
                let mut n = if self.is_p(P::RBrack) { 0 } else { self.array_size()? };
                self.expect_p(P::RBrack, tr!("expected ']'", "нужна ]"))?;
                // Размер можно вывести из инициализатора.
                if self.eat_p(P::Assign)? {
                    if ty == Ty::Char && self.tok.t == T::Str {
                        let (lo, ll) = self.str_lit()?;
                        if n == 0 {
                            n = ll + 1;
                        }
                        if ll + 1 > n {
                            return self.fail(tr!("string is longer than the array", "строка длиннее массива"));
                        }
                        let off = self.dalloc(n as usize, 4)?;
                        let src = lo as usize;
                        // Литерал уже лёг в данные — копируем на место массива.
                        for k in 0..ll as usize {
                            self.data[off as usize + k] = self.data[src + k];
                        }
                        self.add_glob(name, Var { ty, off, arr: n, ..VAR0 })?;
                    } else {
                        self.expect_p(P::LBrace, tr!("expected { … } for array initializer", "инициализатор массива: { … }"))?;
                        let mut vals = [0i32; 64];
                        let mut cnt = 0usize;
                        while !self.is_p(P::RBrace) {
                            if cnt == 64 {
                                return self.fail(tr!("global initializer exceeds 64 values", "глобальный инициализатор: не больше 64 значений"));
                            }
                            vals[cnt] = self.const_of(ty)?;
                            cnt += 1;
                            if !self.eat_p(P::Comma)? {
                                break;
                            }
                        }
                        self.expect_p(P::RBrace, tr!("expected '}'", "нужна }"))?;
                        if n == 0 {
                            n = cnt as u32;
                        }
                        if n == 0 || cnt as u32 > n {
                            return self.fail(tr!("more initializers than array elements", "инициализаторов больше, чем элементов массива"));
                        }
                        let off = self.dalloc((n * esz) as usize, 4)?;
                        for (k, &v) in vals[..cnt].iter().enumerate() {
                            self.write_data(off + k as u32 * esz, ty, v);
                        }
                        self.add_glob(name, Var { ty, off, arr: n, ..VAR0 })?;
                    }
                } else {
                    if n == 0 {
                        return self.fail(tr!("array size required", "нужен размер массива"));
                    }
                    let off = self.dalloc((n * esz) as usize, 4)?;
                    self.add_glob(name, Var { ty, off, arr: n, ..VAR0 })?;
                }
            } else {
                let off = self.dalloc(4, 4)?;
                let mut cval = None;
                match ty {
                    Ty::Str => {
                        if self.eat_p(P::Assign)? {
                            if self.tok.t != T::Str {
                                return self.fail(tr!("global string requires a string literal initializer", "глобальную string можно инициализировать только литералом"));
                            }
                            let (lit, len) = self.str_lit()?;
                            self.add_ginit(GInit::SLit { off, lit, len })?;
                        } else {
                            self.add_ginit(GInit::SNew { off })?;
                        }
                    }
                    Ty::Vec(e) => {
                        if self.eat_p(P::Assign)? {
                            if e == El::Str {
                                return self.fail(tr!("initialize global vector<string> in main()", "глобальный vector<string> инициализируйте в main()"));
                            }
                            self.expect_p(P::LBrace, tr!("expected { … }", "нужен { … }"))?;
                            let et = el_ty(e);
                            let arr = self.dlen.next_multiple_of(4) as u32;
                            let mut cnt = 0u32;
                            while !self.is_p(P::RBrace) {
                                let v = self.const_of(et)?;
                                if matches!(e, El::Char | El::Bool) {
                                    let o = self.dalloc(1, 1)?;
                                    self.write_data(o, Ty::Char, v);
                                } else {
                                    let o = self.dalloc(4, 4)?;
                                    self.write_data(o, Ty::Int, v);
                                }
                                cnt += 1;
                                if !self.eat_p(P::Comma)? {
                                    break;
                                }
                            }
                            self.expect_p(P::RBrace, tr!("expected '}'", "нужна }"))?;
                            self.add_ginit(GInit::VArr { off, kind: el_kind(e), arr, n: cnt })?;
                        } else {
                            self.add_ginit(GInit::VNew { off, kind: el_kind(e) })?;
                        }
                    }
                    _ => {
                        if self.eat_p(P::Assign)? {
                            let v = self.const_of(ty)?;
                            self.write_data(off, ty, v);
                            if cst && ty.is_intlike() {
                                cval = Some(v);
                            }
                        }
                    }
                }
                self.add_glob(name, Var { ty, off, cval, ..VAR0 })?;
            }
            if self.eat_p(P::Comma)? {
                name = self.ident(tr!("expected a variable name", "ожидалось имя переменной"))?;
                continue;
            }
            return self.expect_p(P::Semi, tr!("expected ';' after declaration", "нужна ; после объявления"));
        }
    }

    // ------------------------------------------------------------ функции

    fn function(&mut self, ret: Ty, name: Tok) -> R<()> {
        self.adv()?; // (
        let mut f = FUNC0;
        f.ns = name.start;
        f.nl = name.len;
        f.ret = ret;
        let mut pnames = [Tok::EOF; MAXPARAM];
        if self.is_kw(K::Void) && self.peek()?.t == T::P(P::RParen) {
            self.adv()?;
        }
        while !self.is_p(P::RParen) {
            if f.np as usize == MAXPARAM {
                return self.fail(tr!("at most 6 parameters allowed", "не больше 6 параметров"));
            }
            let (pt, _) = self.parse_type()?;
            if pt == Ty::Void {
                return self.fail(tr!("parameter cannot have type void", "параметр не может быть void"));
            }
            let rf = self.eat_p(P::Amp)?;
            let pn = if self.tok.t == T::Id { self.ident("")? } else { Tok::EOF };
            if self.is_p(P::LBrack) {
                return self.fail(tr!("array parameters are unsupported. Use vector<T>&", "массивы в параметрах не поддерживаются — используйте vector<T>&"));
            }
            let i = f.np as usize;
            f.pt[i] = pt;
            f.pr[i] = rf;
            pnames[i] = pn;
            f.np += 1;
            if !self.eat_p(P::Comma)? {
                break;
            }
        }
        self.expect_p(P::RParen, tr!("expected ')' after parameters", "нужна ) после параметров"))?;

        let is_main = self.text(&name) == b"main";
        if is_main && f.np != 0 {
            return self.fail_at(name, tr!("main() takes no parameters. Use args() for arguments", "main() без параметров (аргументы: args())"));
        }
        if is_main && !matches!(ret, Ty::Int | Ty::Void) {
            return self.fail_at(name, tr!("main() must return int", "main() возвращает int"));
        }

        let idx = match self.find_fn(&name) {
            Some(i) => {
                let o = self.ws.fns[i];
                if o.ret != f.ret || o.np != f.np || o.pt != f.pt || o.pr != f.pr {
                    return self.fail_at(name, tr!("declaration does not match prototype", "объявление не совпадает с прототипом"));
                }
                i
            }
            None => {
                if self.find_var(&name).is_some() {
                    return self.fail_at(name, tr!("name already used by a variable", "имя уже занято переменной"));
                }
                if self.ws.nfn == MAXFN {
                    return self.fail_at(name, tr!("too many functions", "слишком много функций"));
                }
                self.ws.fns[self.ws.nfn] = f;
                self.ws.nfn += 1;
                self.ws.nfn - 1
            }
        };
        if self.eat_p(P::Semi)? {
            return Ok(());
        }
        if !self.is_p(P::LBrace) {
            return self.fail(tr!("expected function body { … } or ';'", "нужно тело функции { … } или ;"));
        }
        if self.ws.fns[idx].addr != u32::MAX {
            return self.fail_at(name, tr!("function already defined", "функция уже определена"));
        }
        for (i, pn) in pnames.iter().enumerate().take(f.np as usize) {
            if pn.t != T::Id {
                return self.fail_at(name, tr!("function definition requires named parameters", "у параметров определения функции должны быть имена"));
            }
            let _ = i;
        }

        self.align4()?;
        self.ws.fns[idx].addr = self.code as u32;
        let entry_at = self.code;
        self.emit(entry(1, 32))?;
        // Защита стека: sp не ниже границы, которую ядро записало в слово 0 данных.
        self.glob_addr(8, 0)?;
        self.emit(l32i(8, 8, 0))?;
        // Кадр мог «перепрыгнуть» границу целиком: перед вызовом Fail
        // возвращаем sp на границу — под ней ещё STACK_MARGIN байт стека.
        let at = self.code;
        self.emit(bcc(BGEU, 1, 8, 0))?;
        self.emit(mov(1, 8))?;
        self.fail_block(err::STACK, None, None)?;
        let d = self.code as i32 - (at as i32 + 4);
        self.patch(at, bcc(BGEU, 1, 8, d));

        self.frame = 0;
        self.ws.nloc = 0;
        self.ws.nscope = 0;
        self.ws.nloop = 0;
        self.depth = 0;
        self.fn_ret = ret;
        self.open_scope()?;
        for i in 0..f.np as usize {
            let off = self.alloc_local(4)?;
            self.st_frame(2 + i as u32, off)?;
            let pt = f.pt[i];
            let rf = f.pr[i];
            self.add_local(pnames[i], Var { ty: pt, off, rf, owned: pt.is_obj() && !rf, ..VAR0 })?;
        }
        self.adv()?; // {
        while !self.is_p(P::RBrace) {
            if self.tok.t == T::Eof {
                return self.fail(tr!("unterminated function body. Expected '}'", "не закрыто тело функции: нужна }"));
            }
            self.stmt()?;
        }
        self.adv()?;
        // Неявный return.
        self.free_locals(0)?;
        if ret != Ty::Void {
            self.emit(movi(2, 0))?;
        }
        self.emit(RETW)?;
        self.close_scope(false)?;
        let fs = (self.frame + 32).next_multiple_of(8);
        if fs > 32760 {
            return self.fail_at(name, tr!("function frame exceeds 32 KiB", "кадр функции больше 32 КБ"));
        }
        self.patch(entry_at, entry(1, fs));
        Ok(())
    }

    // ------------------------------------------------------------ операторы

    fn stmt(&mut self) -> R<()> {
        self.depth = 0;
        self.lastk = None;
        match self.tok.t {
            T::P(P::LBrace) => {
                self.adv()?;
                self.open_scope()?;
                while !self.is_p(P::RBrace) {
                    if self.tok.t == T::Eof {
                        return self.fail(tr!("expected '}'", "нужна }"));
                    }
                    self.stmt()?;
                }
                self.adv()?;
                self.close_scope(true)
            }
            T::P(P::Semi) => self.adv(),
            T::Kw(K::If) => self.stmt_if(),
            T::Kw(K::While) => self.stmt_while(),
            T::Kw(K::Do) => self.stmt_do(),
            T::Kw(K::For) => self.stmt_for(),
            T::Kw(K::Switch) => self.stmt_switch(),
            T::Kw(K::Case) | T::Kw(K::Default) => self.stmt_case(),
            T::Kw(K::Break) => {
                self.adv()?;
                let Some(i) = (0..self.ws.nloop).rev().next() else { return self.fail(tr!("break outside loop or switch", "break вне цикла или switch")) };
                let lp = self.ws.loops[i];
                self.free_locals(lp.nloc as usize)?;
                self.jmp(lp.brk)?;
                self.expect_p(P::Semi, tr!("expected ';' after break", "нужна ; после break"))
            }
            T::Kw(K::Continue) => {
                self.adv()?;
                let Some(i) = (0..self.ws.nloop).rev().find(|&i| !self.ws.loops[i].sw) else {
                    return self.fail(tr!("continue outside loop", "continue вне цикла"));
                };
                let lp = self.ws.loops[i];
                self.free_locals(lp.nloc as usize)?;
                self.jmp(lp.cont)?;
                self.expect_p(P::Semi, tr!("expected ';' after continue", "нужна ; после continue"))
            }
            T::Kw(K::Return) => self.stmt_return(),
            T::Kw(K::Else) => self.fail(tr!("else without if", "else без if")),
            T::Id if self.is_id(b"cout") => self.stmt_cout(),
            T::Id if self.is_id(b"cin") => self.stmt_cin(),
            _ => {
                if self.is_type_start()? {
                    return self.local_decl();
                }
                let v = self.expr()?;
                self.discard(v)?;
                self.expect_p(P::Semi, tr!("expected ';' at end of statement", "нужна ; в конце оператора"))
            }
        }
    }

    fn cond(&mut self) -> R<u32> {
        let v = self.expr()?;
        let v = self.rvalue(v)?;
        self.truth(v)?;
        let r = self.top();
        self.pop();
        Ok(r)
    }

    fn sub_stmt(&mut self) -> R<()> {
        // Тело if/while/for — своя область, даже без { }.
        self.open_scope()?;
        self.stmt()?;
        self.close_scope(true)
    }

    fn stmt_if(&mut self) -> R<()> {
        self.adv()?;
        self.expect_p(P::LParen, tr!("expected '(' after if", "после if нужна ("))?;
        let r = self.cond()?;
        self.expect_p(P::RParen, tr!("expected ')' after condition", "нужна ) после условия"))?;
        let l_else = self.new_label()?;
        self.jz(r, l_else)?;
        self.sub_stmt()?;
        if self.is_kw(K::Else) {
            self.adv()?;
            let l_end = self.new_label()?;
            self.jmp(l_end)?;
            self.place(l_else);
            self.sub_stmt()?;
            self.place(l_end);
        } else {
            self.place(l_else);
        }
        Ok(())
    }

    fn push_loop(&mut self, lp: Loop) -> R<()> {
        if self.ws.nloop == MAXLOOP {
            return self.fail(tr!("loop nesting too deep", "слишком глубокая вложенность циклов"));
        }
        self.ws.loops[self.ws.nloop] = lp;
        self.ws.nloop += 1;
        Ok(())
    }

    fn stmt_while(&mut self) -> R<()> {
        self.adv()?;
        self.expect_p(P::LParen, tr!("expected '(' after while", "после while нужна ("))?;
        let l_top = self.new_label()?;
        let l_end = self.new_label()?;
        self.place(l_top);
        let r = self.cond()?;
        self.expect_p(P::RParen, tr!("expected ')' after condition", "нужна ) после условия"))?;
        self.jz(r, l_end)?;
        let nloc = self.ws.nloc as u16;
        self.push_loop(Loop { brk: l_end, cont: l_top, nloc, ..LOOP0 })?;
        self.sub_stmt()?;
        self.ws.nloop -= 1;
        self.jmp(l_top)?;
        self.place(l_end);
        Ok(())
    }

    fn stmt_do(&mut self) -> R<()> {
        self.adv()?;
        let l_top = self.new_label()?;
        let l_cont = self.new_label()?;
        let l_end = self.new_label()?;
        self.place(l_top);
        let nloc = self.ws.nloc as u16;
        self.push_loop(Loop { brk: l_end, cont: l_cont, nloc, ..LOOP0 })?;
        self.sub_stmt()?;
        self.ws.nloop -= 1;
        if !self.is_kw(K::While) {
            return self.fail(tr!("expected while after do body", "после тела do нужен while"));
        }
        self.adv()?;
        self.place(l_cont);
        self.expect_p(P::LParen, tr!("expected '('", "нужна ("))?;
        let r = self.cond()?;
        self.expect_p(P::RParen, tr!("expected ')'", "нужна )"))?;
        self.jnz(r, l_top)?;
        self.place(l_end);
        self.expect_p(P::Semi, tr!("expected ';' after do … while (…)", "нужна ; после do … while (…)"))
    }

    fn stmt_for(&mut self) -> R<()> {
        self.adv()?;
        self.expect_p(P::LParen, tr!("expected '(' after for", "после for нужна ("))?;
        self.open_scope()?;
        if !self.eat_p(P::Semi)? {
            if self.is_type_start()? {
                self.local_decl()?; // съедает ;
            } else {
                let v = self.expr()?;
                self.discard(v)?;
                self.expect_p(P::Semi, tr!("expected ';' in for", "нужна ; в for"))?;
            }
        }
        let l_top = self.new_label()?;
        let l_body = self.new_label()?;
        let l_step = self.new_label()?;
        let l_end = self.new_label()?;
        self.place(l_top);
        if !self.is_p(P::Semi) {
            self.depth = 0;
            let r = self.cond()?;
            self.jz(r, l_end)?;
        }
        self.expect_p(P::Semi, tr!("expected ';' in for", "нужна ; в for"))?;
        self.jmp(l_body)?;
        self.place(l_step);
        if !self.is_p(P::RParen) {
            self.depth = 0;
            let v = self.expr()?;
            self.discard(v)?;
        }
        self.expect_p(P::RParen, tr!("expected ')' in for", "нужна ) в for"))?;
        self.jmp(l_top)?;
        self.place(l_body);
        let nloc = self.ws.nloc as u16;
        self.push_loop(Loop { brk: l_end, cont: l_step, nloc, ..LOOP0 })?;
        self.sub_stmt()?;
        self.ws.nloop -= 1;
        self.jmp(l_step)?;
        self.place(l_end);
        self.close_scope(true)
    }

    fn stmt_switch(&mut self) -> R<()> {
        self.adv()?;
        self.expect_p(P::LParen, tr!("expected '(' after switch", "после switch нужна ("))?;
        let v = self.expr()?;
        let v = self.rvalue(v)?;
        if !v.ty.is_intlike() {
            return self.fail(tr!("switch requires int or char", "switch работает с int/char"));
        }
        self.expect_p(P::RParen, tr!("expected ')'", "нужна )"))?;
        let slot = self.alloc_local(4)?;
        let r = self.top();
        self.st_frame(r, slot)?;
        self.pop();
        let l_disp = self.new_label()?;
        let l_end = self.new_label()?;
        self.jmp(l_disp)?;
        let case_base = self.ws.ncase as u16;
        let nloc = self.ws.nloc as u16;
        self.push_loop(Loop { brk: l_end, cont: UNSET, nloc, sw: true, case_base, def: UNSET })?;
        self.expect_p(P::LBrace, tr!("expected switch body { … }", "тело switch: { … }"))?;
        self.open_scope()?;
        let saved_sw = self.sw_scope;
        self.sw_scope = self.ws.nscope;
        while !self.is_p(P::RBrace) {
            if self.tok.t == T::Eof {
                return self.fail(tr!("expected '}'", "нужна }"));
            }
            self.stmt()?;
        }
        self.adv()?;
        self.sw_scope = saved_sw;
        self.close_scope(true)?;
        self.jmp(l_end)?;
        let lp = self.ws.loops[self.ws.nloop - 1];
        self.ws.nloop -= 1;
        self.place(l_disp);
        self.ld_frame(2, slot)?;
        for k in lp.case_base as usize..self.ws.ncase {
            let (val, lab) = self.ws.cases[k];
            self.li(3, val)?;
            self.emit(bcc(BNE, 2, 3, 2))?;
            self.jmp(lab)?;
        }
        if lp.def != UNSET {
            self.jmp(lp.def)?;
        } else {
            self.jmp(l_end)?;
        }
        self.place(l_end);
        self.ws.ncase = lp.case_base as usize;
        Ok(())
    }

    fn stmt_case(&mut self) -> R<()> {
        let Some(si) = (0..self.ws.nloop).rev().find(|&i| self.ws.loops[i].sw) else {
            return self.fail(tr!("case or default outside switch", "case/default вне switch"));
        };
        let is_default = self.is_kw(K::Default);
        self.adv()?;
        let lab = self.new_label()?;
        if is_default {
            if self.ws.loops[si].def != UNSET {
                return self.fail(tr!("duplicate default in switch", "второй default в switch"));
            }
            self.ws.loops[si].def = lab;
        } else {
            let t0 = self.tok;
            let (ty, val) = self.const_num()?;
            if ty != Ty::Int {
                return self.fail_at(t0, tr!("case requires an integer constant", "case: целая константа"));
            }
            let base = self.ws.loops[si].case_base as usize;
            if self.ws.cases[base..self.ws.ncase].iter().any(|c| c.0 == val) {
                return self.fail_at(t0, tr!("duplicate case value", "повторяющееся значение case"));
            }
            if self.ws.ncase == MAXCASE {
                return self.fail(tr!("too many case labels", "слишком много case"));
            }
            self.ws.cases[self.ws.ncase] = (val, lab);
            self.ws.ncase += 1;
        }
        self.place(lab);
        self.expect_p(P::Colon, tr!("expected ':' after case", "после case нужно :"))
    }

    fn stmt_return(&mut self) -> R<()> {
        self.adv()?;
        if self.fn_ret == Ty::Void {
            if !self.is_p(P::Semi) {
                return self.fail(tr!("void function cannot return a value", "функция void не возвращает значение"));
            }
        } else {
            if self.is_p(P::Semi) {
                return self.fail(tr!("return value required", "нужно возвращаемое значение"));
            }
            // return x; где x — своя локальная string/vector: «перемещаем», без копии.
            let mut moved = false;
            if self.tok.t == T::Id && self.fn_ret.is_obj() && self.peek()?.t == T::P(P::Semi) {
                let t = self.tok;
                if let Some(v) = self.find_var(&t) {
                    if !v.glob && v.owned && v.ty == self.fn_ret {
                        self.adv()?;
                        let r = self.push()?;
                        self.ld_frame(r, v.off)?;
                        self.emit(movi(9, 0))?;
                        self.st_frame(9, v.off)?;
                        moved = true;
                    }
                }
            }
            if !moved {
                let v = self.expr()?;
                let v = self.rvalue(v)?;
                if self.fn_ret.is_obj() {
                    if v.ty != self.fn_ret {
                        return self.fail(tr!("return type mismatch", "тип возвращаемого значения не совпадает"));
                    }
                    self.own(v)?;
                } else {
                    self.conv_top(v, self.fn_ret)?;
                }
            }
        }
        self.free_locals(0)?;
        self.emit(RETW)?;
        self.depth = 0;
        self.expect_p(P::Semi, tr!("expected ';' after return", "нужна ; после return"))
    }

    fn local_decl(&mut self) -> R<()> {
        let (ty, cst) = self.parse_type()?;
        if ty == Ty::Void {
            return self.fail(tr!("variable cannot have type void", "переменная не может иметь тип void"));
        }
        if ty.is_obj() && self.ws.nscope == self.sw_scope {
            return self.fail(tr!("declare strings and vectors inside a { … } block in a case", "string/vector внутри case объявляйте в блоке { … }"));
        }
        loop {
            self.depth = 0;
            let name = self.ident(tr!("expected a variable name", "ожидалось имя переменной"))?;
            if self.eat_p(P::LBrack)? {
                self.local_array(ty, name)?;
            } else {
                let off = self.alloc_local(4)?;
                let mut cval = None;
                match ty {
                    Ty::Str | Ty::Vec(_) => self.init_obj(ty, off)?,
                    _ => {
                        if self.eat_p(P::Assign)? {
                            let k0 = self.code;
                            let t0 = self.tok;
                            let v = self.assign()?;
                            let v = self.rvalue(v)?;
                            if v.ty.is_obj() {
                                self.tok = t0;
                            }
                            let v = self.conv_top(v, ty)?;
                            if let (true, Some((st, end, val, _))) = (cst, self.lastk) {
                                if st == k0 && end == self.code && ty.is_intlike() {
                                    cval = Some(val);
                                }
                            }
                            let _ = v;
                        } else {
                            let r = self.push()?;
                            self.emit(movi(r, 0))?;
                        }
                        let r = self.top();
                        self.st_frame(r, off)?;
                        self.pop();
                    }
                }
                self.add_local(name, Var { ty, off, owned: ty.is_obj(), cval, ..VAR0 })?;
            }
            if self.eat_p(P::Comma)? {
                continue;
            }
            return self.expect_p(P::Semi, tr!("expected ';' after declaration", "нужна ; после объявления"));
        }
    }

    fn init_obj(&mut self, ty: Ty, off: u32) -> R<()> {
        if let Ty::Vec(e) = ty {
            let kd = el_kind(e);
            if self.eat_p(P::LParen)? {
                // vector<T> v(n) / v(n, x)
                let r = self.push()?;
                self.call_rt(Rt::VNew, &[], &[kd], Some(r))?;
                let n = self.expr()?;
                let n = self.rvalue(n)?;
                self.conv_top(n, Ty::Int)?;
                let mut owned = false;
                if self.eat_p(P::Comma)? {
                    let x = self.assign()?;
                    let x = self.rvalue(x)?;
                    if e == El::Str {
                        if x.ty != Ty::Str {
                            return self.fail(tr!("value must be a string", "значение должно быть string"));
                        }
                        owned = x.k == Kd::R(true);
                    } else {
                        self.conv_top(x, el_ty(e))?;
                    }
                } else {
                    self.push_int(0, Ty::Int)?;
                }
                self.expect_p(P::RParen, tr!("expected ')'", "нужна )"))?;
                let h = self.reg(self.depth - 3);
                let n = self.reg(self.depth - 2);
                let x = self.reg(self.depth - 1);
                self.call_rt(Rt::VResize, &[h, n, x], &[owned as i32], None)?;
                if owned {
                    // VResize склонировал x для каждого элемента — сам x освобождаем.
                    self.call_rt(Rt::SFree, &[x], &[], None)?;
                }
                self.depth -= 2;
            } else if self.eat_p(P::Assign)? {
                if self.is_p(P::LBrace) {
                    self.adv()?;
                    let r = self.push()?;
                    self.call_rt(Rt::VNew, &[], &[kd], Some(r))?;
                    while !self.is_p(P::RBrace) {
                        let x = self.assign()?;
                        let x = self.rvalue(x)?;
                        let mut owned = false;
                        if e == El::Str {
                            if x.ty != Ty::Str {
                                return self.fail(tr!("element must be a string", "элемент должен быть string"));
                            }
                            owned = x.k == Kd::R(true);
                        } else {
                            self.conv_top(x, el_ty(e))?;
                        }
                        let h = self.reg(self.depth - 2);
                        let xr = self.top();
                        self.call_rt(Rt::VPush, &[h, xr], &[owned as i32], None)?;
                        self.pop();
                        if !self.eat_p(P::Comma)? {
                            break;
                        }
                    }
                    self.expect_p(P::RBrace, tr!("expected '}'", "нужна }"))?;
                } else {
                    let v = self.assign()?;
                    let v = self.rvalue(v)?;
                    if v.ty != ty {
                        return self.fail(tr!("initializer type mismatch", "тип инициализатора не совпадает"));
                    }
                    self.own(v)?;
                }
            } else {
                let r = self.push()?;
                self.call_rt(Rt::VNew, &[], &[kd], Some(r))?;
            }
        } else if self.eat_p(P::Assign)? {
            let v = self.assign()?;
            let v = self.rvalue(v)?;
            if v.ty == Ty::Char {
                // string s = 'a';  →  строка из одного символа
                let c = self.top();
                let r = self.push()?;
                self.call_rt(Rt::SNew, &[], &[], Some(r))?;
                self.call_rt(Rt::SPush, &[r, c], &[], None)?;
                self.emit(mov(c, r))?;
                self.pop();
            } else {
                if v.ty != Ty::Str {
                    return self.fail(tr!("string requires a string initializer. Use to_string for numbers", "string инициализируется строкой (числа — через to_string)"));
                }
                self.own(v)?;
            }
        } else {
            let r = self.push()?;
            self.call_rt(Rt::SNew, &[], &[], Some(r))?;
        }
        let r = self.top();
        self.st_frame(r, off)?;
        self.pop();
        Ok(())
    }

    fn local_array(&mut self, ty: Ty, name: Tok) -> R<()> {
        if ty.is_obj() {
            return self.fail(tr!("arrays of strings or vectors are unsupported. Use vector<string>", "массивы string/vector не поддерживаются — используйте vector<string>"));
        }
        let esz: u32 = if ty == Ty::Char { 1 } else { 4 };
        let mut n = if self.is_p(P::RBrack) { 0 } else { self.array_size()? };
        self.expect_p(P::RBrack, tr!("expected ']'", "нужна ]"))?;
        let has_init = self.eat_p(P::Assign)?;
        if has_init && n == 0 {
            // Размер из инициализатора: заглядываем без генерации кода.
            if ty == Ty::Char && self.tok.t == T::Str {
                let mut len = 0u32;
                let t = self.tok;
                let raw = &self.s[t.start as usize + 1..(t.start + t.len) as usize - 1];
                let mut i = 0;
                while i < raw.len() {
                    i += if raw[i] == b'\\' { unescape(&raw[i..]).map(|x| x.1).unwrap_or(1) } else { 1 };
                    len += 1;
                }
                n = len + 1;
            } else {
                // Считаем элементы до }.
                let lx = &self.ws.lx;
                let saved = (lx.pos, lx.line, lx.lstart, lx.bol, self.tok);
                let mut cnt = 0u32;
                let mut lvl = 0i32;
                let mut any = false;
                loop {
                    match self.tok.t {
                        T::P(P::LBrace) | T::P(P::LParen) | T::P(P::LBrack) => lvl += 1,
                        T::P(P::RBrace) if lvl == 1 => break,
                        T::P(P::RBrace) | T::P(P::RParen) | T::P(P::RBrack) => lvl -= 1,
                        T::P(P::Comma) if lvl == 1 => cnt += 1,
                        T::Eof => return self.fail(tr!("expected '}'", "нужна }")),
                        _ => any = true,
                    }
                    self.adv()?;
                }
                n = cnt + any as u32;
                let lx = &mut self.ws.lx;
                (lx.pos, lx.line, lx.lstart, lx.bol, self.tok) = saved;
            }
        }
        if n == 0 {
            return self.fail(tr!("array size required", "нужен размер массива"));
        }
        let size = n * esz;
        let off = self.alloc_local(size)?;
        // Обнуляем (надёжность: в RCC нет неинициализированной памяти).
        let p = self.push()?;
        self.frame_addr(p, off)?;
        self.call_rt(Rt::Memzero, &[p], &[size as i32], None)?;
        self.pop();
        if has_init {
            if ty == Ty::Char && self.tok.t == T::Str {
                let (lo, ll) = self.str_lit()?;
                if ll + 1 > n {
                    return self.fail(tr!("string is longer than the array", "строка длиннее массива"));
                }
                for k in 0..ll {
                    let b = self.data[(lo + k) as usize];
                    let v = self.push()?;
                    self.emit(movi(v, b as i32))?;
                    let p = self.push()?;
                    self.frame_addr(p, off + k)?;
                    self.emit(s8i(v, p, 0))?;
                    self.depth -= 2;
                }
                // Литерал больше не нужен в данных.
                self.dlen = lo as usize;
            } else {
                self.expect_p(P::LBrace, tr!("expected { … } for array initializer", "инициализатор массива: { … }"))?;
                let mut k = 0u32;
                while !self.is_p(P::RBrace) {
                    if k == n {
                        return self.fail(tr!("more initializers than array elements", "инициализаторов больше, чем элементов массива"));
                    }
                    let v = self.assign()?;
                    let v = self.rvalue(v)?;
                    self.conv_top(v, ty)?;
                    let vr = self.top();
                    if esz == 4 {
                        self.st_frame(vr, off + 4 * k)?;
                    } else {
                        let p = self.push()?;
                        self.frame_addr(p, off + k)?;
                        self.emit(s8i(vr, p, 0))?;
                        self.pop();
                    }
                    self.pop();
                    k += 1;
                    if !self.eat_p(P::Comma)? {
                        break;
                    }
                }
                self.expect_p(P::RBrace, tr!("expected '}'", "нужна }"))?;
            }
        }
        self.add_local(name, Var { ty, off, arr: n, ..VAR0 })
    }

    // ------------------------------------------------------------ ввод-вывод

    fn print_lit(&mut self, off: u32, len: u32) -> R<()> {
        if len == 0 {
            return Ok(());
        }
        let a = (self.tg.data_base + off) as i32;
        self.call_rt(Rt::PrintLit, &[], &[a, len as i32], None)
    }

    fn newline_lit(&mut self) -> R<(u32, u32)> {
        let o = self.dalloc(1, 1)?;
        self.data[o as usize] = b'\n';
        Ok((o, 1))
    }

    fn print_value(&mut self, v: V) -> R<()> {
        let (conv, prec) = match v.ty {
            Ty::Int | Ty::Bool => (b'd', 0xff),
            Ty::Char => (b'c', 0xff),
            Ty::Float => (b'g', 0xff),
            Ty::Str => (b's', 0xff),
            _ => return self.fail(tr!("print vector elements in a loop", "vector нельзя напечатать целиком — выведите элементы в цикле")),
        };
        let owned = if v.k == Kd::R(true) { spec::OWNED } else { 0 };
        self.rt_top(Rt::PrintVal, 1, &[spec::make(conv, owned, 0, prec)], false)
    }

    fn stmt_cout(&mut self) -> R<()> {
        self.adv()?;
        while self.eat_p(P::Shl)? {
            self.depth = 0;
            if self.is_id(b"endl") {
                self.adv()?;
                let (o, l) = self.newline_lit()?;
                self.print_lit(o, l)?;
            } else if self.tok.t == T::Str {
                let (o, l) = self.str_lit()?;
                self.print_lit(o, l)?;
            } else {
                let v = self.binary(9)?;
                let v = self.rvalue(v)?;
                self.print_value(v)?;
            }
        }
        self.expect_p(P::Semi, tr!("expected ';' after cout << …", "нужна ; после cout << …"))
    }

    fn stmt_cin(&mut self) -> R<()> {
        self.adv()?;
        while self.eat_p(P::Shr)? {
            self.depth = 0;
            let p0 = self.primary()?;
            let v = self.postfix(p0)?;
            let Kd::L(lv) = v.k else { return self.fail(tr!("expected cin >> variable", "cin >> переменная")) };
            let kd = match v.ty {
                Ty::Int | Ty::Bool => kind::INT,
                Ty::Char => kind::CHAR,
                Ty::Float => kind::FLOAT,
                Ty::Str => kind::STR,
                _ => return self.fail(tr!("cin accepts int, char, float or string", "cin читает int, char, float, string")),
            };
            let r = self.push()?;
            self.call_rt(Rt::ReadTok, &[], &[kd], Some(r))?;
            if v.ty == Ty::Str {
                self.store_obj(lv, Ty::Str, true)?;
            } else {
                if v.ty == Ty::Bool {
                    self.bool_norm(r)?;
                }
                self.store_scalar(lv, v.ty, false)?;
            }
        }
        self.expect_p(P::Semi, tr!("expected ';' after cin >> …", "нужна ; после cin >> …"))
    }

    /// printf(…) — «(» уже съедена.
    fn printf(&mut self) -> R<V> {
        if self.tok.t != T::Str {
            return self.fail(tr!("printf: format must be a string literal", "printf: формат должен быть строковым литералом"));
        }
        let (fo, fl) = self.str_lit()?;
        let (fo, fl) = (fo as usize, fl as usize);
        let mut seg = fo;
        let mut i = fo;
        let end = fo + fl;
        while i < end {
            if self.data[i] != b'%' {
                i += 1;
                continue;
            }
            self.print_lit(seg as u32, (i - seg) as u32)?;
            i += 1;
            if i < end && self.data[i] == b'%' {
                seg = i;
                i += 1;
                continue;
            }
            let mut flags = 0u32;
            while i < end {
                match self.data[i] {
                    b'-' => flags |= spec::LEFT,
                    b'0' => flags |= spec::ZERO,
                    b'+' => flags |= spec::PLUS,
                    b' ' | b'#' => {}
                    _ => break,
                }
                i += 1;
            }
            let mut width = 0u32;
            while i < end && self.data[i].is_ascii_digit() {
                width = (width * 10 + (self.data[i] - b'0') as u32).min(99);
                i += 1;
            }
            let mut prec = 0xffu32;
            if i < end && self.data[i] == b'.' {
                i += 1;
                prec = 0;
                while i < end && self.data[i].is_ascii_digit() {
                    prec = (prec * 10 + (self.data[i] - b'0') as u32).min(30);
                    i += 1;
                }
            }
            while i < end && matches!(self.data[i], b'l' | b'h' | b'z') {
                i += 1;
            }
            if i >= end {
                return self.fail(tr!("printf: incomplete % conversion", "printf: незаконченный %"));
            }
            let conv = self.data[i];
            i += 1;
            seg = i;
            if !self.eat_p(P::Comma)? {
                return self.fail(tr!("printf: too few arguments for format", "printf: аргументов меньше, чем % в формате"));
            }
            self.depth = 0;
            let v = self.assign()?;
            let v = self.rvalue(v)?;
            let conv = match conv {
                b'd' | b'i' | b'u' | b'x' | b'X' | b'c' => {
                    if !v.ty.is_intlike() {
                        return self.fail(tr!("printf: %d/%x/%c require an integer. Use %f for floats", "printf: %d/%x/%c ждут целое (для float — %f)"));
                    }
                    if conv == b'i' { b'd' } else { conv }
                }
                b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                    if v.ty.is_intlike() {
                        self.conv_top(v, Ty::Float)?;
                    } else if v.ty != Ty::Float {
                        return self.fail(tr!("printf: %f requires a number", "printf: %f ждёт число"));
                    }
                    conv.to_ascii_lowercase()
                }
                b's' => {
                    if v.ty != Ty::Str {
                        return self.fail(tr!("printf: %s requires a string", "printf: %s ждёт string"));
                    }
                    b's'
                }
                _ => return self.fail(tr!("printf: unknown conversion (use %d %i %u %x %c %f %e %g %s %%)", "printf: неизвестное преобразование (есть %d %i %u %x %c %f %e %g %s %%)")),
            };
            let owned = if v.k == Kd::R(true) { spec::OWNED } else { 0 };
            self.rt_top(Rt::PrintVal, 1, &[spec::make(conv, flags | owned, width, prec)], false)?;
        }
        self.print_lit(seg as u32, (end - seg) as u32)?;
        if self.is_p(P::Comma) {
            return self.fail(tr!("printf: too many arguments for format", "printf: аргументов больше, чем % в формате"));
        }
        self.expect_p(P::RParen, tr!("expected ')'", "нужна )"))?;
        self.dlen = self.dlen.max(end);
        Ok(V::VOID)
    }

    // ------------------------------------------------------------ выражения

    fn expr(&mut self) -> R<V> {
        self.assign()
    }

    fn assign(&mut self) -> R<V> {
        let lhs = self.ternary()?;
        let op = match self.tok.t {
            T::P(p @ (P::Assign | P::PlusEq | P::MinusEq | P::StarEq | P::SlashEq | P::PercentEq | P::AmpEq | P::PipeEq | P::CaretEq | P::ShlEq | P::ShrEq)) => p,
            _ => return Ok(lhs),
        };
        let Kd::L(lv) = lhs.k else { return self.fail(tr!("left side of assignment must be a variable or element", "слева от = должна быть переменная или элемент")) };
        if let Lv::Arr { .. } = lv {
            return self.fail(tr!("cannot assign to an entire array", "массиву целиком нельзя присвоить значение"));
        }
        let optok = self.tok;
        self.adv()?;
        if lhs.ty.is_obj() {
            match op {
                P::Assign => {
                    let r = self.assign()?;
                    let r = self.rvalue(r)?;
                    if r.ty == Ty::Char && lhs.ty == Ty::Str {
                        let c = self.top();
                        let s = self.push()?;
                        self.call_rt(Rt::SNew, &[], &[], Some(s))?;
                        self.call_rt(Rt::SPush, &[s, c], &[], None)?;
                        self.emit(mov(c, s))?;
                        self.pop();
                        self.store_obj(lv, lhs.ty, true)?;
                        return Ok(V::VOID);
                    }
                    if r.ty != lhs.ty {
                        return self.fail_at(optok, tr!("assignment type mismatch", "типы слева и справа от = не совпадают"));
                    }
                    self.store_obj(lv, lhs.ty, r.k == Kd::R(true))?;
                    Ok(V::VOID)
                }
                P::PlusEq if lhs.ty == Ty::Str => {
                    // s += t  →  append
                    self.rvalue(lhs)?; // handle (из Loc/Glob/VecEl)
                    let r = self.assign()?;
                    let r = self.rvalue(r)?;
                    let h = self.reg(self.depth - 2);
                    let x = self.top();
                    match r.ty {
                        Ty::Str => self.call_rt(Rt::SAppend, &[h, x], &[(r.k == Kd::R(true)) as i32], None)?,
                        Ty::Char => self.call_rt(Rt::SPush, &[h, x], &[], None)?,
                        _ => return self.fail(tr!("append a string or char to a string. Use to_string for numbers", "к string можно прибавить string или char (числа — через to_string)")),
                    }
                    self.depth -= 2;
                    Ok(V::VOID)
                }
                _ => self.fail_at(optok, tr!("operation undefined for string or vector", "эта операция не определена для string/vector")),
            }
        } else if op == P::Assign {
            let r = self.assign()?;
            let r = self.rvalue(r)?;
            self.conv_top(r, lhs.ty)?;
            self.store_scalar(lv, lhs.ty, true)
        } else {
            let bop = match op {
                P::PlusEq => P::Plus,
                P::MinusEq => P::Minus,
                P::StarEq => P::Star,
                P::SlashEq => P::Slash,
                P::PercentEq => P::Percent,
                P::AmpEq => P::Amp,
                P::PipeEq => P::Pipe,
                P::CaretEq => P::Caret,
                P::ShlEq => P::Shl,
                _ => P::Shr,
            };
            self.lv_dup(lv)?;
            self.lv_load(lv)?;
            let cur = V::r(lhs.ty, false);
            let r = self.assign()?;
            let r = self.rvalue(r)?;
            let res = self.binop(bop, cur, r, optok)?;
            self.conv_top(res, lhs.ty)?;
            self.store_scalar(lv, lhs.ty, true)
        }
    }

    fn ternary(&mut self) -> R<V> {
        let c = self.binary(1)?;
        if !self.is_p(P::Quest) {
            return Ok(c);
        }
        let c = self.rvalue(c)?;
        self.truth(c)?;
        let r = self.top();
        self.pop();
        self.adv()?;
        let l_else = self.new_label()?;
        let l_end = self.new_label()?;
        self.jz(r, l_else)?;
        let a = self.assign()?;
        let a = self.rvalue(a)?;
        let a = self.own(a)?;
        self.pop();
        self.jmp(l_end)?;
        self.place(l_else);
        self.expect_p(P::Colon, tr!("expected ':' in conditional expression", "в ?: нужно :"))?;
        let b = self.ternary()?;
        let b = self.rvalue(b)?;
        let b = self.own(b)?;
        if a.ty != b.ty {
            if a.ty.is_obj() || b.ty.is_obj() || a.ty == Ty::Float || b.ty == Ty::Float {
                return self.fail(tr!("both branches of ?: must have the same type", "ветви ?: должны иметь один тип"));
            }
            self.conv_top(b, a.ty)?;
        }
        self.place(l_end);
        Ok(V::r(a.ty, a.ty.is_obj()))
    }

    fn prec(t: T) -> Option<u8> {
        Some(match t {
            T::P(P::OrOr) => 1,
            T::P(P::AndAnd) => 2,
            T::P(P::Pipe) => 3,
            T::P(P::Caret) => 4,
            T::P(P::Amp) => 5,
            T::P(P::EqEq | P::Ne) => 6,
            T::P(P::Lt | P::Le | P::Gt | P::Ge) => 7,
            T::P(P::Shl | P::Shr) => 8,
            T::P(P::Plus | P::Minus) => 9,
            T::P(P::Star | P::Slash | P::Percent) => 10,
            _ => return None,
        })
    }

    fn binary(&mut self, minp: u8) -> R<V> {
        let mut l = self.unary()?;
        loop {
            let Some(p) = Self::prec(self.tok.t) else { break };
            if p < minp {
                break;
            }
            let optok = self.tok;
            let T::P(op) = optok.t else { break };
            self.adv()?;
            if op == P::AndAnd || op == P::OrOr {
                l = self.logic(l, op, p)?;
                continue;
            }
            l = self.rvalue(l)?;
            let r = self.binary(p + 1)?;
            let r = self.rvalue(r)?;
            l = self.binop(op, l, r, optok)?;
        }
        Ok(l)
    }

    fn logic(&mut self, l: V, op: P, p: u8) -> R<V> {
        let l = self.rvalue(l)?;
        self.truth(l)?;
        let x = self.top();
        let l_short = self.new_label()?;
        let l_end = self.new_label()?;
        if op == P::AndAnd {
            self.jz(x, l_short)?;
        } else {
            self.jnz(x, l_short)?;
        }
        self.pop();
        let r = self.binary(p + 1)?;
        let r = self.rvalue(r)?;
        self.truth(r)?;
        let x = self.top();
        if op == P::AndAnd {
            self.jz(x, l_short)?;
            self.emit(movi(x, 1))?;
        } else {
            self.jnz(x, l_short)?;
            self.emit(movi(x, 0))?;
        }
        self.jmp(l_end)?;
        self.place(l_short);
        self.emit(movi(x, if op == P::AndAnd { 0 } else { 1 }))?;
        self.place(l_end);
        Ok(V::r(Ty::Bool, false))
    }

    /// Бинарная операция над двумя верхними значениями.
    fn binop(&mut self, op: P, l: V, r: V, optok: Tok) -> R<V> {
        let lr = self.reg(self.depth - 2);
        let rr = self.reg(self.depth - 1);
        let is_cmp = matches!(op, P::EqEq | P::Ne | P::Lt | P::Le | P::Gt | P::Ge);
        if l.ty == Ty::Str || r.ty == Ty::Str {
            let fl = (l.k == Kd::R(true)) as i32 | (((r.k == Kd::R(true)) as i32) << 1);
            if l.ty != Ty::Str {
                return self.fail_at(optok, tr!("left operand must be a string (char + string is unsupported)", "слева должна быть string (char + string не поддерживается)"));
            }
            if op == P::Plus {
                return match r.ty {
                    Ty::Str => {
                        self.rt_top(Rt::SCat, 2, &[fl], true)?;
                        Ok(V::r(Ty::Str, true))
                    }
                    Ty::Char => {
                        self.rt_top(Rt::SCatChar, 2, &[fl & 1], true)?;
                        Ok(V::r(Ty::Str, true))
                    }
                    _ => self.fail_at(optok, tr!("cannot add a number to a string. Use to_string()", "string + число не определено: используйте to_string()")),
                };
            }
            if is_cmp && r.ty == Ty::Str {
                self.rt_top(Rt::SCmp, 2, &[fl], true)?;
                let x = self.top();
                self.emit(movi(9, 0))?;
                self.cmp_regs(op, x, 9)?;
                return Ok(V::r(Ty::Bool, false));
            }
            return self.fail_at(optok, tr!("operation undefined for string", "операция не определена для string"));
        }
        if !l.ty.is_num() || !r.ty.is_num() {
            return self.fail_at(optok, tr!("operation undefined for these types", "операция не определена для этих типов"));
        }
        let float = l.ty == Ty::Float || r.ty == Ty::Float;
        if float {
            let f = match op {
                P::Plus => Some(fop::ADD),
                P::Minus => Some(fop::SUB),
                P::Star => Some(fop::MUL),
                P::Slash => Some(fop::DIV),
                P::Percent => Some(fop::MOD),
                _ => None,
            };
            let c = match op {
                P::EqEq => Some(fop::EQ),
                P::Ne => Some(fop::NE),
                P::Lt => Some(fop::LT),
                P::Le => Some(fop::LE),
                P::Gt => Some(fop::GT),
                P::Ge => Some(fop::GE),
                _ => None,
            };
            if f.is_none() && c.is_none() {
                return self.fail_at(optok, tr!("bitwise operations and shifts require integers", "битовые операции и сдвиги — только для целых"));
            }
            self.conv_reg(rr, r.ty, Ty::Float)?;
            self.conv_reg(lr, l.ty, Ty::Float)?;
            if let Some(f) = f {
                self.rt_top(Rt::FArith, 2, &[f], true)?;
                return Ok(V::r(Ty::Float, false));
            }
            self.rt_top(Rt::FRel, 2, &[c.unwrap()], true)?;
            return Ok(V::r(Ty::Bool, false));
        }
        self.lastk = None;
        match op {
            P::Plus => self.emit(add(lr, lr, rr))?,
            P::Minus => self.emit(sub(lr, lr, rr))?,
            P::Star => self.emit(mull(lr, lr, rr))?,
            P::Slash | P::Percent => {
                self.guard_nz(rr, err::DIV0)?;
                self.emit(if op == P::Slash { quos(lr, lr, rr) } else { rems(lr, lr, rr) })?;
            }
            P::Amp => self.emit(and(lr, lr, rr))?,
            P::Pipe => self.emit(or(lr, lr, rr))?,
            P::Caret => self.emit(xor(lr, lr, rr))?,
            P::Shl => {
                self.emit(ssl(rr))?;
                self.emit(sll(lr, lr))?;
            }
            P::Shr => {
                self.emit(ssr(rr))?;
                self.emit(sra(lr, lr))?;
            }
            _ => {
                self.cmp_regs(op, lr, rr)?;
                self.pop();
                return Ok(V::r(Ty::Bool, false));
            }
        }
        self.pop();
        Ok(V::r(Ty::Int, false))
    }

    /// x = (x OP y) ? 1 : 0
    fn cmp_regs(&mut self, op: P, x: u32, y: u32) -> R<()> {
        let (c, s, t) = match op {
            P::EqEq => (BEQ, x, y),
            P::Ne => (BNE, x, y),
            P::Lt => (BLT, x, y),
            P::Ge => (BGE, x, y),
            P::Gt => (BLT, y, x),
            _ => (BGE, y, x), // Le
        };
        self.emit(movi(8, 1))?;
        self.emit(bcc(c, s, t, 2))?;
        self.emit(movi(8, 0))?;
        self.emit(mov(x, 8))
    }

    fn unary(&mut self) -> R<V> {
        let t = self.tok;
        match t.t {
            T::P(P::Minus) => {
                self.adv()?;
                let v = self.unary()?;
                let v = self.rvalue(v)?;
                let r = self.top();
                match v.ty {
                    Ty::Float => {
                        self.call_rt(Rt::FArith, &[r, r], &[fop::NEG], Some(r))?;
                        Ok(V::r(Ty::Float, false))
                    }
                    Ty::Int | Ty::Char | Ty::Bool => {
                        if let Some((st, end, val, kr)) = self.lastk {
                            if end == self.code && kr == r {
                                self.code = st;
                                self.depth -= 1;
                                return self.push_int(val.wrapping_neg(), Ty::Int);
                            }
                        }
                        self.emit(neg(r, r))?;
                        Ok(V::r(Ty::Int, false))
                    }
                    _ => self.fail_at(t, tr!("unary minus requires a number", "унарный минус — только для чисел")),
                }
            }
            T::P(P::Plus) => {
                self.adv()?;
                let v = self.unary()?;
                self.rvalue(v)
            }
            T::P(P::Bang) => {
                self.adv()?;
                let v = self.unary()?;
                let v = self.rvalue(v)?;
                self.truth(v)?;
                let r = self.top();
                self.emit(movi(8, 1))?;
                self.emit(beqz(r, 2))?;
                self.emit(movi(8, 0))?;
                self.emit(mov(r, 8))?;
                self.lastk = None;
                Ok(V::r(Ty::Bool, false))
            }
            T::P(P::Tilde) => {
                self.adv()?;
                let v = self.unary()?;
                let v = self.rvalue(v)?;
                if !v.ty.is_intlike() {
                    return self.fail_at(t, tr!("~ requires an integer", "~ — только для целых"));
                }
                let r = self.top();
                self.emit(movi(8, -1))?;
                self.emit(xor(r, r, 8))?;
                self.lastk = None;
                Ok(V::r(Ty::Int, false))
            }
            T::P(P::Inc | P::Dec) => {
                self.adv()?;
                let v = self.unary()?;
                self.incdec(v, true, if t.t == T::P(P::Inc) { 1 } else { -1 })
            }
            T::P(P::LParen) => {
                let pk = self.peek()?;
                if matches!(pk.t, T::Kw(K::Int | K::Char | K::Bool | K::Float | K::Double | K::Unsigned | K::Long | K::Short)) {
                    self.adv()?;
                    let (to, _) = self.parse_type()?;
                    self.expect_p(P::RParen, tr!("expected ')' after type", "нужна ) после типа"))?;
                    let v = self.unary()?;
                    let v = self.rvalue(v)?;
                    return self.conv_top(v, to);
                }
                let p = self.primary()?;
                self.postfix(p)
            }
            T::Kw(K::Sizeof) => self.fail(tr!("sizeof is unsupported. Use .size()", "sizeof не поддерживается (используйте .size())")),
            _ => {
                let p = self.primary()?;
                self.postfix(p)
            }
        }
    }

    fn incdec(&mut self, v: V, pre: bool, delta: i32) -> R<V> {
        let Kd::L(lv) = v.k else { return self.fail(tr!("++/-- requires a variable or element", "++/-- применимы только к переменной или элементу")) };
        if !matches!(v.ty, Ty::Int | Ty::Char | Ty::Float) {
            return self.fail(tr!("++/-- requires int, char or float", "++/-- — только для int, char, float"));
        }
        let byte = self.lv_addr(lv)?;
        let p = self.top();
        let x = self.push()?;
        self.emit(if byte { l8ui(x, p, 0) } else { l32i(x, p, 0) })?;
        let n = if pre {
            x
        } else {
            let n = self.push()?;
            self.emit(mov(n, x))?;
            n
        };
        if v.ty == Ty::Float {
            let one = self.push()?;
            self.li(one, 1.0f32.to_bits() as i32)?;
            self.call_rt(Rt::FArith, &[n, one], &[if delta > 0 { fop::ADD } else { fop::SUB }], Some(n))?;
            self.pop();
        } else {
            self.emit(addi(n, n, delta))?;
            if v.ty == Ty::Char && !byte {
                self.li(8, 255)?;
                self.emit(and(n, n, 8))?;
            }
        }
        self.emit(if byte { s8i(n, p, 0) } else { s32i(n, p, 0) })?;
        // Результат — на место адреса.
        self.emit(mov(p, x))?;
        if pre {
            self.depth -= 1;
        } else {
            self.depth -= 2;
        }
        self.lastk = None;
        Ok(V::r(v.ty, false))
    }

    fn postfix(&mut self, mut v: V) -> R<V> {
        loop {
            match self.tok.t {
                T::P(P::LBrack) => v = self.index(v)?,
                T::P(P::Dot) => v = self.method(v)?,
                T::P(P::Inc) | T::P(P::Dec) => {
                    let d = if self.is_p(P::Inc) { 1 } else { -1 };
                    self.adv()?;
                    v = self.incdec(v, false, d)?;
                }
                _ => return Ok(v),
            }
        }
    }

    fn index(&mut self, v: V) -> R<V> {
        let t0 = self.tok;
        self.adv()?;
        match (v.k, v.ty) {
            (Kd::L(Lv::Arr { glob, off, n }), ty) => {
                let i = self.expr()?;
                let i = self.rvalue(i)?;
                if !i.ty.is_intlike() {
                    return self.fail_at(t0, tr!("index must be an integer", "индекс должен быть целым"));
                }
                self.expect_p(P::RBrack, tr!("expected ']'", "нужна ]"))?;
                let ir = self.top();
                self.li(8, n as i32)?;
                self.guard_bcc(BLTU, ir, 8, err::INDEX, Some(ir), Some(8))?;
                let b = self.push()?;
                if glob {
                    self.glob_addr(b, off)?;
                } else {
                    self.frame_addr(b, off)?;
                }
                if ty == Ty::Char {
                    self.emit(add(ir, ir, b))?;
                } else {
                    self.emit(addx4(ir, ir, b))?;
                }
                self.pop();
                self.lastk = None;
                Ok(V { ty, k: Kd::L(if ty == Ty::Char { Lv::MemC } else { Lv::Mem }) })
            }
            (_, Ty::Str) | (_, Ty::Vec(_)) => {
                let owned = v.k == Kd::R(true);
                let h = self.rvalue(v)?;
                let _ = h;
                if owned {
                    // Временный объект: копия handle для доступа, оригинал — освободить.
                    let c = self.push()?;
                    let o = self.reg(self.depth - 2);
                    self.emit(mov(c, o))?;
                }
                let i = self.expr()?;
                let i = self.rvalue(i)?;
                if !i.ty.is_intlike() {
                    return self.fail_at(t0, tr!("index must be an integer", "индекс должен быть целым"));
                }
                self.expect_p(P::RBrack, tr!("expected ']'", "нужна ]"))?;
                let (lv, ety) = match v.ty {
                    Ty::Str => (Lv::StrCh, Ty::Char),
                    Ty::Vec(e) => (vec_lv(e), el_ty(e)),
                    _ => unreachable!(),
                };
                if !owned {
                    return Ok(V { ty: ety, k: Kd::L(lv) });
                }
                self.lv_load(lv)?;
                let r = V::r(ety, false);
                let r = if ety.is_obj() { self.own(r)? } else { r };
                self.free_below(v.ty)?;
                Ok(r)
            }
            _ => self.fail_at(t0, tr!("only arrays, strings and vectors can be indexed", "индексировать можно массив, string или vector")),
        }
    }

    /// Освободить объект под верхним значением и сдвинуть верхнее вниз.
    fn free_below(&mut self, ty: Ty) -> R<()> {
        let o = self.reg(self.depth - 2);
        let r = self.top();
        let f = if ty == Ty::Str { Rt::SFree } else { Rt::VFree };
        self.call_rt(f, &[o], &[], None)?;
        self.emit(mov(o, r))?;
        self.pop();
        Ok(())
    }

    fn args_to_end(&mut self) -> R<()> {
        self.expect_p(P::RParen, tr!("expected ')' after arguments", "нужна ) после аргументов"))
    }

    fn arg_num(&mut self, to: Ty) -> R<()> {
        let v = self.assign()?;
        let v = self.rvalue(v)?;
        if !v.ty.is_num() {
            return self.fail(tr!("expected a number", "ожидалось число"));
        }
        self.conv_top(v, to)?;
        Ok(())
    }

    fn method(&mut self, recv: V) -> R<V> {
        self.adv()?; // .
        let mt = self.ident(tr!("expected a method name after '.'", "после . нужно имя метода"))?;
        let m = self.text(&mt);
        if !recv.ty.is_obj() {
            return self.fail_at(mt, tr!("only strings and vectors have methods", "методы есть только у string и vector"));
        }
        self.expect_p(P::LParen, tr!("expected '(' after method name", "нужна ( после имени метода"))?;
        let owned = recv.k == Kd::R(true);
        self.rvalue(recv)?;
        if owned {
            let c = self.push()?;
            let o = self.reg(self.depth - 2);
            self.emit(mov(c, o))?;
        }
        let line = self.line();
        let res: V = match recv.ty {
            Ty::Str => match m {
                b"length" | b"size" => {
                    self.args_to_end()?;
                    self.rt_top(Rt::SLen, 1, &[], true)?;
                    V::r(Ty::Int, false)
                }
                b"empty" => {
                    self.args_to_end()?;
                    self.rt_top(Rt::SLen, 1, &[], true)?;
                    let r = self.top();
                    self.emit(movi(8, 1))?;
                    self.emit(beqz(r, 2))?;
                    self.emit(movi(8, 0))?;
                    self.emit(mov(r, 8))?;
                    V::r(Ty::Bool, false)
                }
                b"push_back" => {
                    self.arg_num(Ty::Char)?;
                    self.args_to_end()?;
                    self.rt_top(Rt::SPush, 2, &[], false)?;
                    V::VOID
                }
                b"pop_back" => {
                    self.args_to_end()?;
                    self.rt_top(Rt::SPop, 1, &[line], false)?;
                    V::VOID
                }
                b"append" => {
                    let x = self.assign()?;
                    let x = self.rvalue(x)?;
                    self.args_to_end()?;
                    match x.ty {
                        Ty::Str => self.rt_top(Rt::SAppend, 2, &[(x.k == Kd::R(true)) as i32], false)?,
                        Ty::Char => self.rt_top(Rt::SPush, 2, &[], false)?,
                        _ => return self.fail(tr!("append requires string or char", "append: string или char")),
                    }
                    V::VOID
                }
                b"substr" => {
                    self.arg_num(Ty::Int)?;
                    if self.eat_p(P::Comma)? {
                        self.arg_num(Ty::Int)?;
                    } else {
                        self.push_int(-1, Ty::Int)?;
                    }
                    self.args_to_end()?;
                    self.rt_top(Rt::SSubstr, 3, &[line], true)?;
                    V::r(Ty::Str, true)
                }
                b"find" => {
                    let x = self.assign()?;
                    let x = self.rvalue(x)?;
                    if self.eat_p(P::Comma)? {
                        self.arg_num(Ty::Int)?;
                    } else {
                        self.push_int(0, Ty::Int)?;
                    }
                    self.args_to_end()?;
                    match x.ty {
                        Ty::Str => self.rt_top(Rt::SFind, 3, &[(x.k == Kd::R(true)) as i32], true)?,
                        Ty::Char => self.rt_top(Rt::SFindChar, 3, &[], true)?,
                        _ => return self.fail(tr!("find requires string or char", "find: string или char")),
                    }
                    V::r(Ty::Int, false)
                }
                b"insert" => {
                    self.arg_num(Ty::Int)?;
                    self.expect_p(P::Comma, tr!("insert(pos, string)", "insert(pos, строка)"))?;
                    let x = self.assign()?;
                    let x = self.rvalue(x)?;
                    if x.ty != Ty::Str {
                        return self.fail(tr!("insert requires a string", "insert: вставляется string"));
                    }
                    self.args_to_end()?;
                    self.rt_top(Rt::SInsert, 3, &[(x.k == Kd::R(true)) as i32, line], false)?;
                    V::VOID
                }
                b"erase" => {
                    self.arg_num(Ty::Int)?;
                    if self.eat_p(P::Comma)? {
                        self.arg_num(Ty::Int)?;
                    } else {
                        self.push_int(-1, Ty::Int)?;
                    }
                    self.args_to_end()?;
                    self.rt_top(Rt::SErase, 3, &[line], false)?;
                    V::VOID
                }
                b"clear" => {
                    self.args_to_end()?;
                    self.rt_top(Rt::SClear, 1, &[], false)?;
                    V::VOID
                }
                b"at" | b"front" | b"back" => {
                    match m {
                        b"at" => self.arg_num(Ty::Int)?,
                        b"front" => {
                            self.push_int(0, Ty::Int)?;
                        }
                        _ => {
                            self.push_int(0x7fff_ffff, Ty::Int)?;
                        }
                    }
                    self.args_to_end()?;
                    self.lv_load(Lv::StrCh)?;
                    V::r(Ty::Char, false)
                }
                b"c_str" => {
                    self.args_to_end()?;
                    // Тот же объект.
                    if owned {
                        self.pop();
                    }
                    return Ok(V::r(Ty::Str, owned));
                }
                b"compare" => {
                    let x = self.assign()?;
                    let x = self.rvalue(x)?;
                    if x.ty != Ty::Str {
                        return self.fail("compare: string");
                    }
                    self.args_to_end()?;
                    self.rt_top(Rt::SCmp, 2, &[((x.k == Kd::R(true)) as i32) << 1], true)?;
                    V::r(Ty::Int, false)
                }
                _ => return self.fail_at(mt, tr!("unknown string method", "у string нет такого метода")),
            },
            Ty::Vec(e) => {
                let et = el_ty(e);
                match m {
                    b"size" => {
                        self.args_to_end()?;
                        self.rt_top(Rt::VSize, 1, &[], true)?;
                        V::r(Ty::Int, false)
                    }
                    b"empty" => {
                        self.args_to_end()?;
                        self.rt_top(Rt::VSize, 1, &[], true)?;
                        let r = self.top();
                        self.emit(movi(8, 1))?;
                        self.emit(beqz(r, 2))?;
                        self.emit(movi(8, 0))?;
                        self.emit(mov(r, 8))?;
                        V::r(Ty::Bool, false)
                    }
                    b"push_back" | b"emplace_back" => {
                        let x = self.assign()?;
                        let x = self.rvalue(x)?;
                        let mut ow = false;
                        if e == El::Str {
                            if x.ty != Ty::Str {
                                return self.fail(tr!("vector<string> requires string elements", "в vector<string> кладётся string"));
                            }
                            ow = x.k == Kd::R(true);
                        } else {
                            self.conv_top(x, et)?;
                        }
                        self.args_to_end()?;
                        self.rt_top(Rt::VPush, 2, &[ow as i32], false)?;
                        V::VOID
                    }
                    b"pop_back" => {
                        self.args_to_end()?;
                        self.rt_top(Rt::VPop, 1, &[line], true)?;
                        V::r(et, e == El::Str)
                    }
                    b"clear" => {
                        self.args_to_end()?;
                        self.rt_top(Rt::VClear, 1, &[], false)?;
                        V::VOID
                    }
                    b"at" | b"front" | b"back" => {
                        match m {
                            b"at" => self.arg_num(Ty::Int)?,
                            b"front" => {
                                self.push_int(0, Ty::Int)?;
                            }
                            _ => {
                                self.push_int(0x7fff_ffff, Ty::Int)?;
                            }
                        }
                        self.args_to_end()?;
                        self.lv_load(vec_lv(e))?;
                        V::r(et, false)
                    }
                    b"insert" => {
                        self.arg_num(Ty::Int)?;
                        self.expect_p(P::Comma, tr!("insert(index, value)", "insert(индекс, значение)"))?;
                        let x = self.assign()?;
                        let x = self.rvalue(x)?;
                        let mut ow = false;
                        if e == El::Str {
                            if x.ty != Ty::Str {
                                return self.fail(tr!("vector<string> accepts only strings", "в vector<string> вставляется string"));
                            }
                            ow = x.k == Kd::R(true);
                        } else {
                            self.conv_top(x, et)?;
                        }
                        self.args_to_end()?;
                        self.rt_top(Rt::VInsert, 3, &[ow as i32, line], false)?;
                        V::VOID
                    }
                    b"erase" => {
                        self.arg_num(Ty::Int)?;
                        self.args_to_end()?;
                        self.rt_top(Rt::VErase, 2, &[line], false)?;
                        V::VOID
                    }
                    b"resize" => {
                        self.arg_num(Ty::Int)?;
                        self.args_to_end()?;
                        self.push_int(0, Ty::Int)?;
                        self.rt_top(Rt::VResize, 3, &[0], false)?;
                        V::VOID
                    }
                    b"reserve" | b"shrink_to_fit" => {
                        if m == b"reserve" {
                            self.arg_num(Ty::Int)?;
                            self.pop();
                        }
                        self.args_to_end()?;
                        self.pop();
                        V::VOID
                    }
                    _ => return self.fail_at(mt, tr!("unknown vector method", "у vector нет такого метода")),
                }
            }
            _ => unreachable!(),
        };
        if owned {
            match res.k {
                Kd::Void => {
                    let f = if recv.ty == Ty::Str { Rt::SFree } else { Rt::VFree };
                    self.rt_top(f, 1, &[], false)?;
                }
                _ => {
                    let res = if res.ty.is_obj() { self.own(res)? } else { res };
                    self.free_below(recv.ty)?;
                    return Ok(res);
                }
            }
        }
        Ok(res)
    }

    fn primary(&mut self) -> R<V> {
        let t = self.tok;
        match t.t {
            T::Int => {
                self.adv()?;
                self.push_int(t.v, Ty::Int)
            }
            T::Chr => {
                self.adv()?;
                self.push_int(t.v, Ty::Char)
            }
            T::Flt => {
                self.adv()?;
                let r = self.push()?;
                self.li(r, t.v)?;
                Ok(V::r(Ty::Float, false))
            }
            T::Kw(K::True) | T::Kw(K::False) => {
                self.adv()?;
                self.push_int((t.t == T::Kw(K::True)) as i32, Ty::Bool)
            }
            T::Str => {
                let (o, l) = self.str_lit()?;
                let r = self.push()?;
                let a = (self.tg.data_base + o) as i32;
                self.call_rt(Rt::SLit, &[], &[a, l as i32], Some(r))?;
                Ok(V::r(Ty::Str, true))
            }
            T::P(P::LParen) => {
                self.adv()?;
                let v = self.expr()?;
                self.expect_p(P::RParen, tr!("expected ')'", "нужна )"))?;
                Ok(v)
            }
            T::Kw(K::String) if self.peek()?.t == T::P(P::LParen) => {
                // string(s) / string(c) / string(n, c)
                self.adv()?;
                self.adv()?;
                let v = self.assign()?;
                let v = self.rvalue(v)?;
                let res = if self.eat_p(P::Comma)? {
                    if !v.ty.is_intlike() {
                        return self.fail(tr!("string(n, c) requires an integer n", "string(n, c): n — целое"));
                    }
                    self.arg_num(Ty::Char)?;
                    let n = self.reg(self.depth - 2);
                    let c = self.top();
                    let h = self.push()?;
                    self.call_rt(Rt::SNew, &[], &[], Some(h))?;
                    // while (n-- > 0) push(h, c)
                    let top = self.code;
                    self.emit(movi(8, 0))?;
                    let br = self.code;
                    self.emit(bcc(BGE, 8, n, 0))?;
                    self.call_rt(Rt::SPush, &[h, c], &[], None)?;
                    self.emit(addi(n, n, -1))?;
                    let d = top as i32 - (self.code as i32 + 4);
                    self.emit(j(d))?;
                    let d = self.code as i32 - (br as i32 + 4);
                    self.patch(br, bcc(BGE, 8, n, d));
                    self.emit(mov(n, h))?;
                    self.depth -= 2;
                    V::r(Ty::Str, true)
                } else if v.ty == Ty::Str {
                    self.own(v)?
                } else if v.ty == Ty::Char {
                    let c = self.top();
                    let h = self.push()?;
                    self.call_rt(Rt::SNew, &[], &[], Some(h))?;
                    self.call_rt(Rt::SPush, &[h, c], &[], None)?;
                    self.emit(mov(c, h))?;
                    self.pop();
                    V::r(Ty::Str, true)
                } else {
                    return self.fail(tr!("string expects a string, char or (n, c). Use to_string for numbers", "string(…): строка, символ или (n, c); числа — через to_string"));
                };
                self.expect_p(P::RParen, tr!("expected ')'", "нужна )"))?;
                Ok(res)
            }
            T::Kw(K::String) => {
                // string::npos
                self.adv()?;
                self.expect_p(P::ColonColon, tr!("expected string::npos", "ожидалось string::npos"))?;
                if !self.is_id(b"npos") {
                    return self.fail(tr!("expected string::npos", "ожидалось string::npos"));
                }
                self.adv()?;
                self.push_int(-1, Ty::Int)
            }
            T::Id => {
                if self.peek()?.t == T::P(P::LParen) {
                    return self.call(t);
                }
                if let Some(v) = self.find_var(&t) {
                    self.adv()?;
                    if let Some(c) = v.cval {
                        return self.push_int(c, v.ty);
                    }
                    let lv = if v.arr > 0 {
                        Lv::Arr { glob: v.glob, off: v.off, n: v.arr }
                    } else if v.glob {
                        Lv::Glob(v.off)
                    } else if v.rf && !v.ty.is_obj() {
                        Lv::RefLoc(v.off)
                    } else {
                        Lv::Loc(v.off)
                    };
                    return Ok(V { ty: v.ty, k: Kd::L(lv) });
                }
                if let Some((ty, c)) = self.builtin_const(&t) {
                    self.adv()?;
                    if ty == Ty::Float {
                        let r = self.push()?;
                        self.li(r, c)?;
                        return Ok(V::r(Ty::Float, false));
                    }
                    return self.push_int(c, ty);
                }
                if self.text(&t) == b"endl" {
                    return self.fail(tr!("use endl only in cout << … << endl", "endl — только в cout << … << endl"));
                }
                self.fail(tr!("unknown name (undeclared variable?)", "неизвестное имя (переменная не объявлена?)"))
            }
            T::Eof => self.fail(tr!("unexpected end of file", "неожиданный конец файла")),
            _ => self.fail(tr!("expected an expression", "ожидалось выражение")),
        }
    }

    // ------------------------------------------------------------ вызовы

    fn call(&mut self, name: Tok) -> R<V> {
        self.adv()?; // имя
        if let Some(fi) = self.find_fn(&name) {
            return self.user_call(fi, name);
        }
        self.adv()?; // (
        self.builtin(name)
    }

    fn user_call(&mut self, fi: usize, name: Tok) -> R<V> {
        self.adv()?; // (
        let f = self.ws.fns[fi];
        let base = self.depth;
        for i in 0..f.np as usize {
            if i > 0 {
                self.expect_p(P::Comma, tr!("too few arguments", "не хватает аргументов"))?;
            }
            if self.is_p(P::RParen) {
                return self.fail_at(name, tr!("too few arguments", "не хватает аргументов"));
            }
            let pt = f.pt[i];
            let v = self.assign()?;
            if f.pr[i] {
                let Kd::L(lv) = v.k else { return self.fail(tr!("reference argument must be a variable", "аргумент-ссылка: нужна переменная")) };
                if v.ty != pt {
                    return self.fail(tr!("reference argument type must match exactly", "тип аргумента-ссылки должен совпадать точно"));
                }
                if pt.is_obj() {
                    self.rvalue(v)?;
                } else {
                    let byte = self.lv_addr(lv)?;
                    if byte {
                        return self.fail(tr!("cannot pass a string or array element as char&. Copy it to a variable", "char-элемент строки/массива нельзя передать как char& — скопируйте в переменную"));
                    }
                }
            } else {
                let v = self.rvalue(v)?;
                if pt.is_obj() {
                    if v.ty != pt {
                        return self.fail(tr!("argument type mismatch", "тип аргумента не совпадает"));
                    }
                    self.own(v)?;
                } else {
                    self.conv_top(v, pt)?;
                }
            }
        }
        if !self.is_p(P::RParen) {
            return self.fail_at(name, tr!("too many arguments", "слишком много аргументов"));
        }
        self.adv()?;
        let n = f.np as u32;
        for k in 0..n {
            let src = self.reg(base + k);
            self.emit(mov(10 + k, src))?;
        }
        if f.addr != u32::MAX {
            let d = f.addr as i32 - ((self.code as i32 & !3) + 4);
            self.emit(call8(d >> 2))?;
        } else {
            if self.ws.ncfix == MAXCFIX {
                return self.fail(tr!("too many calls before function definitions", "слишком много вызовов функций до их определения"));
            }
            self.ws.cfix[self.ws.ncfix] = (self.code as u16, fi as u8);
            self.ws.ncfix += 1;
            self.emit(call8(0))?;
        }
        self.lastk = None;
        self.depth = base;
        if f.ret == Ty::Void {
            return Ok(V::VOID);
        }
        let r = self.push()?;
        self.emit(mov(r, 10))?;
        Ok(V::r(f.ret, f.ret.is_obj()))
    }

    fn arg_str(&mut self) -> R<bool> {
        let v = self.assign()?;
        let v = self.rvalue(v)?;
        if v.ty != Ty::Str {
            return self.fail(tr!("expected a string", "ожидалась string"));
        }
        Ok(v.k == Kd::R(true))
    }

    /// Вызов функции `<mtools.h>`: два аргумента-слова (недостающие — 0),
    /// затем op и маска «строку освободить».
    fn hw_call(&mut self, nm: &[u8]) -> R<V> {
        let &(_, op, args, ret) = crate::abi::hw::FUNCS.iter().find(|f| f.0.as_bytes() == nm).unwrap();
        let mut owned = 0i32;
        for (i, &a) in args.iter().enumerate() {
            if i > 0 {
                self.expect_p(P::Comma, tr!("too few arguments", "не хватает аргументов"))?;
            }
            if a == b's' {
                if self.arg_str()? {
                    owned |= 1 << i;
                }
            } else {
                self.arg_num(Ty::Int)?;
            }
        }
        self.args_to_end()?;
        for _ in args.len()..2 {
            let _ = self.push_int(0, Ty::Int)?;
        }
        self.rt_top(Rt::Hw, 2, &[op, owned], ret != b'v')?;
        Ok(match ret {
            b'v' => V::VOID,
            b's' => V::r(Ty::Str, true),
            _ => V::r(Ty::Int, false),
        })
    }

    fn builtin(&mut self, name: Tok) -> R<V> {
        let nm = self.text(&name);
        let line = self.line();
        match nm {
            b"printf" => self.printf(),
            b"puts" => {
                if self.tok.t == T::Str {
                    let (o, l) = self.str_lit()?;
                    self.print_lit(o, l)?;
                } else {
                    let ow = self.arg_str()?;
                    let s = spec::make(b's', if ow { spec::OWNED } else { 0 }, 0, 0xff);
                    self.rt_top(Rt::PrintVal, 1, &[s], false)?;
                }
                let (o, l) = self.newline_lit()?;
                self.print_lit(o, l)?;
                self.args_to_end()?;
                Ok(V::VOID)
            }
            b"putchar" => {
                self.arg_num(Ty::Int)?;
                self.args_to_end()?;
                self.rt_top(Rt::PrintVal, 1, &[spec::make(b'c', 0, 0, 0xff)], false)?;
                Ok(V::VOID)
            }
            b"getline" => {
                if self.is_id(b"cin") {
                    self.adv()?;
                    self.expect_p(P::Comma, "getline(cin, s)")?;
                    let v = self.assign()?;
                    let Kd::L(lv) = v.k else { return self.fail(tr!("getline(cin, variable)", "getline(cin, переменная)")) };
                    if v.ty != Ty::Str {
                        return self.fail(tr!("getline requires a string destination", "getline читает в string"));
                    }
                    self.args_to_end()?;
                    let r = self.push()?;
                    self.call_rt(Rt::Getline, &[], &[], Some(r))?;
                    self.store_obj(lv, Ty::Str, true)?;
                    return Ok(V::VOID);
                }
                self.args_to_end()?;
                let r = self.push()?;
                self.call_rt(Rt::Getline, &[], &[], Some(r))?;
                Ok(V::r(Ty::Str, true))
            }
            b"to_string" => {
                let v = self.assign()?;
                let v = self.rvalue(v)?;
                self.args_to_end()?;
                match v.ty {
                    Ty::Float => self.rt_top(Rt::SFromFloat, 1, &[], true)?,
                    Ty::Int | Ty::Char | Ty::Bool => self.rt_top(Rt::SFromInt, 1, &[], true)?,
                    _ => return self.fail(tr!("to_string(number)", "to_string(число)")),
                }
                Ok(V::r(Ty::Str, true))
            }
            b"stoi" | b"atoi" | b"stol" => {
                let ow = self.arg_str()?;
                self.args_to_end()?;
                self.rt_top(Rt::Stoi, 1, &[ow as i32, line], true)?;
                Ok(V::r(Ty::Int, false))
            }
            b"stof" | b"stod" | b"atof" => {
                let ow = self.arg_str()?;
                self.args_to_end()?;
                self.rt_top(Rt::Stof, 1, &[ow as i32, line], true)?;
                Ok(V::r(Ty::Float, false))
            }
            b"abs" => {
                let v = self.assign()?;
                let v = self.rvalue(v)?;
                self.args_to_end()?;
                match v.ty {
                    Ty::Float => {
                        self.push_int(0, Ty::Int)?;
                        self.rt_top(Rt::Math, 2, &[math::FABS], true)?;
                        Ok(V::r(Ty::Float, false))
                    }
                    Ty::Int | Ty::Char | Ty::Bool => {
                        let r = self.top();
                        self.emit(abs(r, r))?;
                        self.lastk = None;
                        Ok(V::r(Ty::Int, false))
                    }
                    _ => self.fail(tr!("abs(number)", "abs(число)")),
                }
            }
            b"min" | b"max" => {
                let a = self.assign()?;
                let a = self.rvalue(a)?;
                self.expect_p(P::Comma, "min/max(a, b)")?;
                let b = self.assign()?;
                let b = self.rvalue(b)?;
                self.args_to_end()?;
                if !a.ty.is_num() || !b.ty.is_num() {
                    return self.fail(tr!("min/max require numbers", "min/max — для чисел"));
                }
                let ar = self.reg(self.depth - 2);
                let br = self.top();
                if a.ty == Ty::Float || b.ty == Ty::Float {
                    self.conv_reg(br, b.ty, Ty::Float)?;
                    self.conv_reg(ar, a.ty, Ty::Float)?;
                    let id = if nm == b"min" { math::FMIN } else { math::FMAX };
                    self.rt_top(Rt::Math, 2, &[id], true)?;
                    return Ok(V::r(Ty::Float, false));
                }
                if nm == b"min" {
                    self.emit(bcc(BGE, br, ar, 2))?;
                } else {
                    self.emit(bcc(BGE, ar, br, 2))?;
                }
                self.emit(mov(ar, br))?;
                self.pop();
                self.lastk = None;
                Ok(V::r(Ty::Int, false))
            }
            b"swap" => {
                let a = self.assign()?;
                let Kd::L(la) = a.k else { return self.fail(tr!("swap(variable, variable)", "swap(переменная, переменная)")) };
                let ab = if a.ty.is_obj() {
                    self.rvalue(a)?;
                    false
                } else {
                    self.lv_addr(la)?
                };
                self.expect_p(P::Comma, "swap(a, b)")?;
                let b = self.assign()?;
                let Kd::L(lb) = b.k else { return self.fail(tr!("swap(variable, variable)", "swap(переменная, переменная)")) };
                if a.ty != b.ty {
                    return self.fail(tr!("swap requires matching types", "swap: типы должны совпадать"));
                }
                let bb = if b.ty.is_obj() {
                    self.rvalue(b)?;
                    false
                } else {
                    self.lv_addr(lb)?
                };
                self.args_to_end()?;
                if a.ty.is_obj() {
                    self.rt_top(Rt::ObjSwap, 2, &[], false)?;
                    return Ok(V::VOID);
                }
                if ab != bb {
                    return self.fail(tr!("swap: char element and variable have different storage", "swap: char-элемент и переменная — разные виды памяти"));
                }
                let pa = self.reg(self.depth - 2);
                let pb = self.top();
                let va = self.push()?;
                let vb = self.push()?;
                if ab {
                    self.emit(l8ui(va, pa, 0))?;
                    self.emit(l8ui(vb, pb, 0))?;
                    self.emit(s8i(vb, pa, 0))?;
                    self.emit(s8i(va, pb, 0))?;
                } else {
                    self.emit(l32i(va, pa, 0))?;
                    self.emit(l32i(vb, pb, 0))?;
                    self.emit(s32i(vb, pa, 0))?;
                    self.emit(s32i(va, pb, 0))?;
                }
                self.depth -= 4;
                self.lastk = None;
                Ok(V::VOID)
            }
            b"sort" | b"reverse" => {
                let vt = self.ident(tr!("sort(v) or sort(v.begin(), v.end())", "sort(v) или sort(v.begin(), v.end())"))?;
                let Some(var) = self.find_var(&vt) else { return self.fail_at(vt, tr!("unknown variable", "неизвестная переменная")) };
                let Ty::Vec(e) = var.ty else { return self.fail_at(vt, tr!("sort/reverse require a vector", "sort/reverse — для vector")) };
                if self.eat_p(P::Dot)? {
                    // v.begin(), v.end()
                    if !self.is_id(b"begin") {
                        return self.fail(tr!("expected v.begin()", "ожидалось v.begin()"));
                    }
                    self.adv()?;
                    self.expect_p(P::LParen, "begin()")?;
                    self.expect_p(P::RParen, "begin()")?;
                    self.expect_p(P::Comma, "sort(v.begin(), v.end())")?;
                    let vt2 = self.ident(tr!("expected v.end()", "ожидалось v.end()"))?;
                    if self.text(&vt2) != self.text(&vt) {
                        return self.fail_at(vt2, tr!("begin() and end() must refer to the same vector", "begin() и end() должны быть одного vector"));
                    }
                    self.expect_p(P::Dot, "v.end()")?;
                    if !self.is_id(b"end") {
                        return self.fail(tr!("expected v.end()", "ожидалось v.end()"));
                    }
                    self.adv()?;
                    self.expect_p(P::LParen, "end()")?;
                    self.expect_p(P::RParen, "end()")?;
                }
                self.args_to_end()?;
                if nm == b"sort" && e == El::Bool {
                    return self.fail(tr!("sort is unnecessary for vector<bool>", "sort для vector<bool> не нужен"));
                }
                let lv = if var.glob { Lv::Glob(var.off) } else { Lv::Loc(var.off) };
                self.lv_load(lv)?;
                self.rt_top(if nm == b"sort" { Rt::VSort } else { Rt::VReverse }, 1, &[], false)?;
                Ok(V::VOID)
            }
            b"rand" | b"millis" | b"getpid" => {
                self.args_to_end()?;
                let f = match nm {
                    b"rand" => Rt::Rand,
                    b"millis" => Rt::Millis,
                    _ => Rt::Getpid,
                };
                let r = self.push()?;
                self.call_rt(f, &[], &[], Some(r))?;
                Ok(V::r(Ty::Int, false))
            }
            b"srand" | b"delay" | b"sleep_ms" | b"exit" => {
                self.arg_num(Ty::Int)?;
                self.args_to_end()?;
                let f = match nm {
                    b"srand" => Rt::Srand,
                    b"exit" => Rt::Exit,
                    _ => Rt::Delay,
                };
                self.rt_top(f, 1, &[], false)?;
                Ok(V::VOID)
            }
            b"sleep" => {
                // sleep(секунды)
                self.arg_num(Ty::Int)?;
                self.args_to_end()?;
                let r = self.top();
                self.li(8, 1000)?;
                self.emit(mull(r, r, 8))?;
                self.rt_top(Rt::Delay, 1, &[], false)?;
                Ok(V::VOID)
            }
            b"args" => {
                self.args_to_end()?;
                let r = self.push()?;
                self.call_rt(Rt::Args, &[], &[], Some(r))?;
                Ok(V::r(Ty::Str, true))
            }
            _ if crate::abi::hw::FUNCS.iter().any(|f| f.0.as_bytes() == nm) => {
                if !self.ws.lx.mtools {
                    return self.fail_at(name, tr!("board function requires #include <mtools.h>", "функция платы: добавьте #include <mtools.h>"));
                }
                self.hw_call(nm)
            }
            _ => {
                if let Some(&(_, id, n)) = math::NAMES.iter().find(|(m, _, _)| m.as_bytes() == nm) {
                    self.arg_num(Ty::Float)?;
                    if n == 2 {
                        self.expect_p(P::Comma, tr!("function requires 2 arguments", "функции нужны 2 аргумента"))?;
                        self.arg_num(Ty::Float)?;
                    } else {
                        self.push_int(0, Ty::Int)?;
                    }
                    self.args_to_end()?;
                    self.rt_top(Rt::Math, 2, &[id], true)?;
                    let _ = line;
                    return Ok(V::r(if math::returns_int(id) { Ty::Bool } else { Ty::Float }, false));
                }
                self.fail_at(name, tr!("unknown function. Declare it earlier or add a prototype", "неизвестная функция (объявите её выше или добавьте прототип)"))
            }
        }
    }
}
