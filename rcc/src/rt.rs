//! Среда выполнения программ RCC: строки, векторы, ввод-вывод, float, cmath.
//!
//! Реализация одна и обобщена по [`Env`] — доступу к памяти и ядру. В прошивке
//! `Env` читает и пишет память напрямую, в эмуляторе на хосте — память
//! эмулируемую; так поведение среды проверяется тестами на Mac.
//!
//! Объекты в куче процесса:
//! * string: `{len, cap, buf}` — 12 байт, буфер `cap` байт;
//! * vector: `{len, cap, buf, kind}` — 16 байт, элементы по 4 байта
//!   (для `vector<string>` — дескрипторы строк, которыми вектор владеет).
//!
//! Дескриптор 0 — «пусто» (после перемещения `return s;`): free(0) ничего не делает.

use mdat_lang::tr;
use crate::abi::{err, fop, kind, spec, Rt, RT_COUNT};

pub trait Env {
    fn r32(&mut self, a: u32) -> u32;
    fn w32(&mut self, a: u32, v: u32);
    fn r8(&mut self, a: u32) -> u8;
    fn w8(&mut self, a: u32, v: u8);
    /// Выделить `n` байт (выровнено на 4); 0 — нет памяти.
    fn alloc(&mut self, n: u32) -> u32;
    fn free(&mut self, a: u32);
    fn out(&mut self, b: &[u8]);
    /// Следующий байт ввода (блокирующе); None — конец ввода.
    fn getc(&mut self) -> Option<u8>;
    /// Вернуть один байт во ввод (как ungetc).
    fn ungetc(&mut self, c: u8);
    fn fail(&mut self, code: i32, line: i32, a: i32, b: i32) -> !;
    fn exit(&mut self, code: i32) -> !;
    fn millis(&mut self) -> u32;
    fn delay(&mut self, ms: u32);
    fn getpid(&mut self) -> u32;
    fn rng(&mut self) -> &mut u32;
    /// Аргументы командной строки; возвращает длину.
    fn args(&mut self, buf: &mut [u8]) -> usize;

    /// Функция `<mtools.h>` (`abi::hw`). `s` — строковый аргумент (если есть),
    /// `out` — буфер строкового результата. Результат: число, длина строки
    /// в `out` или -errno. По умолчанию — «нет такой функции» (-ENOSYS).
    fn hw(&mut self, _op: i32, _a: i32, _b: i32, _s: &[u8], _out: &mut [u8]) -> i32 {
        -78
    }

    fn copy(&mut self, dst: u32, src: u32, n: u32) {
        if dst <= src {
            for i in 0..n {
                let b = self.r8(src + i);
                self.w8(dst + i, b);
            }
        } else {
            for i in (0..n).rev() {
                let b = self.r8(src + i);
                self.w8(dst + i, b);
            }
        }
    }

    fn out_mem(&mut self, a: u32, n: u32) {
        let mut buf = [0u8; 64];
        let mut i = 0;
        while i < n {
            let k = (n - i).min(64);
            for j in 0..k {
                buf[j as usize] = self.r8(a + i + j);
            }
            self.out(&buf[..k as usize]);
            i += k;
        }
    }
}

/// Номер функции среды → вызов. Аргументы — слова в порядке a10..a15.
pub fn call<E: Env>(e: &mut E, f: u8, a: [u32; 6]) -> u32 {
    if f as usize >= RT_COUNT {
        e.fail(err::ARG, 0, f as i32, 0);
    }
    // SAFETY: Rt — repr(u8) с последовательными значениями 0..RT_COUNT.
    let f: Rt = unsafe { core::mem::transmute(f) };
    let i = |k: usize| a[k] as i32;
    match f {
        Rt::Fail => e.fail(i(0), i(1), i(2), i(3)),
        Rt::PrintLit => {
            e.out_mem(a[0], a[1]);
            0
        }
        Rt::PrintVal => {
            print_val(e, a[0], a[1]);
            0
        }
        Rt::SLit => {
            let h = s_with_cap(e, a[1]);
            let b = buf(e, h);
            e.copy(b, a[0], a[1]);
            e.w32(h, a[1]);
            h
        }
        Rt::SNew => s_with_cap(e, 0),
        Rt::SClone => s_clone(e, a[0]),
        Rt::SFree => {
            s_free(e, a[0]);
            0
        }
        Rt::SCat => {
            let (x, y) = (a[0], a[1]);
            let (lx, ly) = (e.r32(x), e.r32(y));
            let h = s_with_cap(e, lx + ly);
            let b = buf(e, h);
            let bx = buf(e, x);
            e.copy(b, bx, lx);
            let by = buf(e, y);
            e.copy(b + lx, by, ly);
            e.w32(h, lx + ly);
            if a[2] & 1 != 0 {
                s_free(e, x);
            }
            if a[2] & 2 != 0 && y != x {
                s_free(e, y);
            }
            h
        }
        Rt::SCatChar => {
            let x = a[0];
            let h = if a[2] & 1 != 0 { x } else { s_clone(e, x) };
            s_push(e, h, a[1] as u8);
            h
        }
        Rt::SAssign => {
            s_assign(e, a[0], a[1], a[2] != 0);
            0
        }
        Rt::SAppend => {
            let (s, t) = (a[0], a[1]);
            let (ls, lt) = (e.r32(s), e.r32(t));
            s_reserve(e, s, ls + lt);
            let bs = buf(e, s);
            let bt = buf(e, t);
            e.copy(bs + ls, bt, lt);
            e.w32(s, ls + lt);
            if a[2] != 0 && s != t {
                s_free(e, t);
            }
            0
        }
        Rt::SPush => {
            s_push(e, a[0], a[1] as u8);
            0
        }
        Rt::SPop => {
            let s = a[0];
            let n = e.r32(s);
            if n == 0 {
                e.fail(err::EMPTY, i(1), 0, 0);
            }
            let b = buf(e, s);
            let c = e.r8(b + n - 1);
            e.w32(s, n - 1);
            c as u32
        }
        Rt::SLen => len(e, a[0]),
        Rt::SPtr => {
            let s = a[0];
            let idx = elem_index(e, s, a[1], i(2));
            buf(e, s) + idx
        }
        Rt::SCmp => {
            let r = s_cmp(e, a[0], a[1]);
            if a[2] & 1 != 0 {
                s_free(e, a[0]);
            }
            if a[2] & 2 != 0 && a[1] != a[0] {
                s_free(e, a[1]);
            }
            r as u32
        }
        Rt::SSubstr => {
            let s = a[0];
            let n = e.r32(s);
            let pos = a[1];
            if pos > n {
                e.fail(err::INDEX, i(3), pos as i32, n as i32);
            }
            let cnt = if i(2) < 0 { n - pos } else { a[2].min(n - pos) };
            let h = s_with_cap(e, cnt);
            let (bh, bs) = (buf(e, h), buf(e, s));
            e.copy(bh, bs + pos, cnt);
            e.w32(h, cnt);
            h
        }
        Rt::SFind => {
            let (s, t) = (a[0], a[1]);
            let r = s_find(e, s, t, a[2]);
            if a[3] != 0 && s != t {
                s_free(e, t);
            }
            r as u32
        }
        Rt::SFindChar => {
            let s = a[0];
            let n = e.r32(s);
            let b = buf(e, s);
            let mut k = a[2];
            while k < n {
                if e.r8(b + k) == a[1] as u8 {
                    return k;
                }
                k += 1;
            }
            u32::MAX
        }
        Rt::SInsert => {
            let (s, pos, t) = (a[0], a[1], a[2]);
            let (ls, lt) = (e.r32(s), e.r32(t));
            if pos > ls {
                e.fail(err::INDEX, i(4), pos as i32, ls as i32);
            }
            s_reserve(e, s, ls + lt);
            let bs = buf(e, s);
            e.copy(bs + pos + lt, bs + pos, ls - pos);
            let bt = buf(e, t);
            e.copy(bs + pos, bt, lt);
            e.w32(s, ls + lt);
            if a[3] != 0 && s != t {
                s_free(e, t);
            }
            0
        }
        Rt::SErase => {
            let (s, pos) = (a[0], a[1]);
            let n = e.r32(s);
            if pos > n {
                e.fail(err::INDEX, i(3), pos as i32, n as i32);
            }
            let cnt = if i(2) < 0 { n - pos } else { a[2].min(n - pos) };
            let b = buf(e, s);
            e.copy(b + pos, b + pos + cnt, n - pos - cnt);
            e.w32(s, n - cnt);
            0
        }
        Rt::SClear => {
            e.w32(a[0], 0);
            0
        }
        Rt::SFromInt => {
            let mut f = Fmt::new();
            f.int(i(0) as i64, 10, false);
            s_from_bytes(e, f.as_bytes())
        }
        Rt::SFromFloat => {
            let mut f = Fmt::new();
            f.float(f32::from_bits(a[0]), b'f', 6);
            s_from_bytes(e, f.as_bytes())
        }
        Rt::Stoi | Rt::Stof => {
            let mut tmp = [0u8; 48];
            let n = s_to_buf(e, a[0], &mut tmp);
            if a[1] != 0 {
                s_free(e, a[0]);
            }
            let r = if f == Rt::Stoi { parse_int(&tmp[..n]).map(|v| v as u32) } else { parse_float(&tmp[..n]).map(f32::to_bits) };
            match r {
                Some(v) => v,
                None => e.fail(err::CONV, i(2), 0, 0),
            }
        }
        Rt::Getline => {
            let h = s_with_cap(e, 0);
            loop {
                match e.getc() {
                    None | Some(b'\n') => break,
                    Some(b'\r') => {}
                    Some(c) => s_push(e, h, c),
                }
            }
            h
        }
        Rt::ReadTok => read_tok(e, i(0)),
        Rt::VNew => {
            let h = alloc(e, 16);
            e.w32(h, 0);
            e.w32(h + 4, 0);
            e.w32(h + 8, 0);
            e.w32(h + 12, a[0]);
            h
        }
        Rt::VFree => {
            v_free(e, a[0]);
            0
        }
        Rt::VClone => v_clone(e, a[0]),
        Rt::VAssign => {
            v_assign(e, a[0], a[1], a[2] != 0);
            0
        }
        Rt::VPush => {
            let v = a[0];
            let x = if is_str_vec(e, v) && a[2] == 0 { s_clone(e, a[1]) } else { a[1] };
            let n = e.r32(v);
            v_reserve(e, v, n + 1);
            vset(e, v, n, x);
            e.w32(v, n + 1);
            0
        }
        Rt::VPop => {
            let v = a[0];
            let n = e.r32(v);
            if n == 0 {
                e.fail(err::EMPTY, i(1), 0, 0);
            }
            let x = vget(e, v, n - 1);
            e.w32(v, n - 1);
            x
        }
        Rt::VPtr => {
            let v = a[0];
            let idx = elem_index(e, v, a[1], i(2));
            let sz = esz(e, v);
            buf(e, v) + sz * idx
        }
        Rt::VSize => len(e, a[0]),
        Rt::VClear => {
            v_clear(e, a[0]);
            0
        }
        Rt::VInsert => {
            let (v, pos) = (a[0], a[1]);
            let n = e.r32(v);
            if pos > n {
                e.fail(err::INDEX, i(4), pos as i32, n as i32);
            }
            let x = if is_str_vec(e, v) && a[3] == 0 { s_clone(e, a[2]) } else { a[2] };
            v_reserve(e, v, n + 1);
            let (b, sz) = (buf(e, v), esz(e, v));
            e.copy(b + sz * (pos + 1), b + sz * pos, sz * (n - pos));
            vset(e, v, pos, x);
            e.w32(v, n + 1);
            0
        }
        Rt::VErase => {
            let (v, pos) = (a[0], a[1]);
            let n = e.r32(v);
            if pos >= n {
                e.fail(err::INDEX, i(2), pos as i32, n as i32);
            }
            if is_str_vec(e, v) {
                let s = vget(e, v, pos);
                s_free(e, s);
            }
            let (b, sz) = (buf(e, v), esz(e, v));
            e.copy(b + sz * pos, b + sz * (pos + 1), sz * (n - pos - 1));
            e.w32(v, n - 1);
            0
        }
        Rt::VResize => {
            // Заполнитель не потребляется (строку освобождает вызывающий код).
            let (v, want) = (a[0], i(1));
            if want < 0 {
                e.fail(err::ARG, 0, want, 0);
            }
            let want = want as u32;
            let n = e.r32(v);
            let sv = is_str_vec(e, v);
            if want < n {
                if sv {
                    for k in want..n {
                        let s = vget(e, v, k);
                        s_free(e, s);
                    }
                }
            } else {
                v_reserve(e, v, want);
                for k in n..want {
                    let x = if sv { if a[2] == 0 { s_with_cap(e, 0) } else { s_clone(e, a[2]) } } else { a[2] };
                    vset(e, v, k, x);
                }
            }
            e.w32(v, want);
            0
        }
        Rt::VSort => {
            v_sort(e, a[0]);
            0
        }
        Rt::VReverse => {
            let v = a[0];
            let n = e.r32(v);
            for k in 0..n / 2 {
                let (x, y) = (vget(e, v, k), vget(e, v, n - 1 - k));
                vset(e, v, k, y);
                vset(e, v, n - 1 - k, x);
            }
            0
        }
        Rt::VFromArr => {
            let h = alloc(e, 16);
            e.w32(h, 0);
            e.w32(h + 4, 0);
            e.w32(h + 8, 0);
            e.w32(h + 12, a[0]);
            v_reserve(e, h, a[2]);
            let (b, sz) = (buf(e, h), esz(e, h));
            e.copy(b, a[1], sz * a[2]);
            e.w32(h, a[2]);
            h
        }
        Rt::ObjSwap => {
            for k in 0..3 {
                let (p, q) = (a[0] + 4 * k, a[1] + 4 * k);
                let (x, y) = (e.r32(p), e.r32(q));
                e.w32(p, y);
                e.w32(q, x);
            }
            0
        }
        Rt::FArith => {
            let (x, y) = (f32::from_bits(a[0]), f32::from_bits(a[1]));
            let r = match i(2) {
                fop::ADD => x + y,
                fop::SUB => x - y,
                fop::MUL => x * y,
                fop::DIV => x / y,
                fop::MOD => libm::fmodf(x, y),
                _ => -x,
            };
            r.to_bits()
        }
        Rt::FRel => {
            let (x, y) = (f32::from_bits(a[0]), f32::from_bits(a[1]));
            (match i(2) {
                fop::EQ => x == y,
                fop::NE => x != y,
                fop::LT => x < y,
                fop::LE => x <= y,
                fop::GT => x > y,
                fop::GE => x >= y,
                _ => x != 0.0,
            }) as u32
        }
        Rt::FConv => {
            if a[1] == 0 {
                (i(0) as f32).to_bits()
            } else {
                f32::from_bits(a[0]) as i32 as u32
            }
        }
        Rt::Math => math(f32::from_bits(a[0]), f32::from_bits(a[1]), i(2)),
        Rt::Millis => e.millis(),
        Rt::Delay => {
            if i(0) > 0 {
                e.delay(a[0]);
            }
            0
        }
        Rt::Getpid => e.getpid(),
        Rt::Rand => {
            let s = e.rng();
            if *s == 0 {
                *s = 0x2545_f491;
            }
            let mut x = *s;
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *s = x;
            x & 0x7fff_ffff
        }
        Rt::Srand => {
            *e.rng() = a[0].wrapping_mul(2_654_435_761).wrapping_add(1);
            0
        }
        Rt::Exit => e.exit(i(0)),
        Rt::Args => {
            let mut b = [0u8; 128];
            let n = e.args(&mut b);
            s_from_bytes(e, &b[..n])
        }
        Rt::Hw => hw_call(e, a[0], a[1], i(2), a[3]),
        Rt::Memzero => {
            let (p, n) = (a[0], a[1]);
            let mut k = 0;
            while k < n {
                if (p + k) % 4 == 0 && k + 4 <= n {
                    e.w32(p + k, 0);
                    k += 4;
                } else {
                    e.w8(p + k, 0);
                    k += 1;
                }
            }
            0
        }
    }
}

// ---------------------------------------------------------------- объекты

fn alloc<E: Env>(e: &mut E, n: u32) -> u32 {
    let p = e.alloc(n);
    if p == 0 {
        e.fail(err::NOMEM, 0, n as i32, 0);
    }
    p
}

fn len<E: Env>(e: &mut E, h: u32) -> u32 {
    if h == 0 {
        0
    } else {
        e.r32(h)
    }
}

fn buf<E: Env>(e: &mut E, h: u32) -> u32 {
    e.r32(h + 8)
}

fn elem_index<E: Env>(e: &mut E, h: u32, i: u32, line: i32) -> u32 {
    let n = e.r32(h);
    if i == 0x7fff_ffff {
        if n == 0 {
            e.fail(err::EMPTY, line, 0, 0);
        }
        return n - 1;
    }
    if i >= n {
        e.fail(err::INDEX, line, i as i32, n as i32);
    }
    i
}

fn s_with_cap<E: Env>(e: &mut E, cap: u32) -> u32 {
    let h = alloc(e, 12);
    let b = if cap > 0 { alloc(e, cap) } else { 0 };
    e.w32(h, 0);
    e.w32(h + 4, cap);
    e.w32(h + 8, b);
    h
}

fn s_from_bytes<E: Env>(e: &mut E, s: &[u8]) -> u32 {
    let h = s_with_cap(e, s.len() as u32);
    let b = buf(e, h);
    for (k, &c) in s.iter().enumerate() {
        e.w8(b + k as u32, c);
    }
    e.w32(h, s.len() as u32);
    h
}

fn s_to_buf<E: Env>(e: &mut E, s: u32, out: &mut [u8]) -> usize {
    let n = (e.r32(s) as usize).min(out.len());
    let b = buf(e, s);
    for (k, o) in out.iter_mut().enumerate().take(n) {
        *o = e.r8(b + k as u32);
    }
    n
}

/// `Rt::Hw`: разобрать аргументы по таблице `abi::hw::FUNCS`, вызвать среду.
fn hw_call<E: Env>(e: &mut E, a: u32, b: u32, op: i32, owned: u32) -> u32 {
    use crate::abi::hw;
    let Some(&(_, _, args, ret)) = hw::FUNCS.iter().find(|f| f.1 == op) else {
        e.fail(err::ARG, 0, op, 0);
    };
    let mut out = [0u8; hw::STR_MAX];
    let r = match args {
        // (int, string): tcpSend — строку отдаём кусками без ограничения длины.
        b"is" => {
            let n = e.r32(b);
            let p = buf(e, b);
            let mut done = 0u32;
            let mut r = 0;
            let mut chunk = [0u8; 256];
            while done < n {
                let k = (n - done).min(256);
                for j in 0..k {
                    chunk[j as usize] = e.r8(p + done + j);
                }
                r = e.hw(op, a as i32, 0, &chunk[..k as usize], &mut out);
                if r < 0 {
                    break;
                }
                done += k;
            }
            if r >= 0 {
                r = done as i32;
            }
            r
        }
        // (string, int): tcpConnect(host, port).
        b"si" => {
            let mut sb = [0u8; 128];
            let k = s_to_buf(e, a, &mut sb);
            e.hw(op, 0, b as i32, &sb[..k], &mut out)
        }
        _ => e.hw(op, a as i32, b as i32, &[], &mut out),
    };
    if owned & 1 != 0 {
        s_free(e, a);
    }
    if owned & 2 != 0 {
        s_free(e, b);
    }
    if ret == b's' {
        let n = (r.max(0) as usize).min(out.len());
        s_from_bytes(e, &out[..n])
    } else {
        r as u32
    }
}

fn s_free<E: Env>(e: &mut E, h: u32) {
    if h == 0 {
        return;
    }
    let b = e.r32(h + 8);
    if b != 0 {
        e.free(b);
    }
    e.free(h);
}

fn s_reserve<E: Env>(e: &mut E, h: u32, need: u32) {
    let cap = e.r32(h + 4);
    if cap >= need {
        return;
    }
    let nc = need.max(cap + cap / 2).max(8);
    let nb = alloc(e, nc);
    let ob = e.r32(h + 8);
    let n = e.r32(h);
    if ob != 0 {
        e.copy(nb, ob, n);
        e.free(ob);
    }
    e.w32(h + 4, nc);
    e.w32(h + 8, nb);
}

fn s_push<E: Env>(e: &mut E, h: u32, c: u8) {
    let n = e.r32(h);
    s_reserve(e, h, n + 1);
    let b = buf(e, h);
    e.w8(b + n, c);
    e.w32(h, n + 1);
}

fn s_clone<E: Env>(e: &mut E, s: u32) -> u32 {
    let n = len(e, s);
    let h = s_with_cap(e, n);
    if n > 0 {
        let (bh, bs) = (buf(e, h), buf(e, s));
        e.copy(bh, bs, n);
    }
    e.w32(h, n);
    h
}

fn s_assign<E: Env>(e: &mut E, d: u32, s: u32, owned: bool) {
    if d == s {
        return;
    }
    if owned {
        // Забираем буфер источника.
        let ob = e.r32(d + 8);
        if ob != 0 {
            e.free(ob);
        }
        for k in 0..3 {
            let w = e.r32(s + 4 * k);
            e.w32(d + 4 * k, w);
        }
        e.free(s);
        return;
    }
    let n = e.r32(s);
    s_reserve(e, d, n);
    let (bd, bs) = (buf(e, d), buf(e, s));
    e.copy(bd, bs, n);
    e.w32(d, n);
}

fn s_cmp<E: Env>(e: &mut E, x: u32, y: u32) -> i32 {
    let (lx, ly) = (len(e, x), len(e, y));
    let (bx, by) = (if lx > 0 { buf(e, x) } else { 0 }, if ly > 0 { buf(e, y) } else { 0 });
    for k in 0..lx.min(ly) {
        let (p, q) = (e.r8(bx + k), e.r8(by + k));
        if p != q {
            return if p < q { -1 } else { 1 };
        }
    }
    (lx as i32 - ly as i32).signum()
}

fn s_find<E: Env>(e: &mut E, s: u32, t: u32, pos: u32) -> i32 {
    let (ls, lt) = (e.r32(s), e.r32(t));
    if pos > ls || lt > ls - pos {
        return -1;
    }
    let (bs, bt) = (buf(e, s), buf(e, t));
    'outer: for k in pos..=ls - lt {
        for m in 0..lt {
            if e.r8(bs + k + m) != e.r8(bt + m) {
                continue 'outer;
            }
        }
        return k as i32;
    }
    -1
}

/// Размер элемента: vector<char>/vector<bool> — байты, остальные — слова.
fn esz<E: Env>(e: &mut E, v: u32) -> u32 {
    if e.r32(v + 12) == kind::CHAR as u32 {
        1
    } else {
        4
    }
}

fn vget<E: Env>(e: &mut E, v: u32, i: u32) -> u32 {
    let b = buf(e, v);
    if esz(e, v) == 1 {
        e.r8(b + i) as u32
    } else {
        e.r32(b + 4 * i)
    }
}

fn vset<E: Env>(e: &mut E, v: u32, i: u32, x: u32) {
    let b = buf(e, v);
    if esz(e, v) == 1 {
        e.w8(b + i, x as u8)
    } else {
        e.w32(b + 4 * i, x)
    }
}

fn is_str_vec<E: Env>(e: &mut E, v: u32) -> bool {
    e.r32(v + 12) == kind::STR as u32
}

fn v_reserve<E: Env>(e: &mut E, h: u32, need: u32) {
    let cap = e.r32(h + 4);
    if cap >= need {
        return;
    }
    if need > 0x0100_0000 {
        e.fail(err::NOMEM, 0, need as i32, 0);
    }
    let nc = need.max(cap + cap / 2).max(4);
    let sz = esz(e, h);
    let nb = alloc(e, sz * nc);
    let ob = e.r32(h + 8);
    let n = e.r32(h);
    if ob != 0 {
        e.copy(nb, ob, sz * n);
        e.free(ob);
    }
    e.w32(h + 4, nc);
    e.w32(h + 8, nb);
}

fn v_clear<E: Env>(e: &mut E, v: u32) {
    if is_str_vec(e, v) {
        let n = e.r32(v);
        for k in 0..n {
            let s = vget(e, v, k);
            s_free(e, s);
        }
    }
    e.w32(v, 0);
}

fn v_free<E: Env>(e: &mut E, v: u32) {
    if v == 0 {
        return;
    }
    v_clear(e, v);
    let b = e.r32(v + 8);
    if b != 0 {
        e.free(b);
    }
    e.free(v);
}

fn v_clone<E: Env>(e: &mut E, v: u32) -> u32 {
    let h = alloc(e, 16);
    e.w32(h, 0);
    e.w32(h + 4, 0);
    e.w32(h + 8, 0);
    let k = e.r32(v + 12);
    e.w32(h + 12, k);
    v_copy_into(e, h, v);
    h
}

fn v_copy_into<E: Env>(e: &mut E, d: u32, s: u32) {
    let n = e.r32(s);
    v_reserve(e, d, n);
    let sv = is_str_vec(e, s);
    for k in 0..n {
        let x = vget(e, s, k);
        let x = if sv { s_clone(e, x) } else { x };
        vset(e, d, k, x);
    }
    e.w32(d, n);
}

fn v_assign<E: Env>(e: &mut E, d: u32, s: u32, owned: bool) {
    if d == s {
        return;
    }
    v_clear(e, d);
    if owned {
        let ob = e.r32(d + 8);
        if ob != 0 {
            e.free(ob);
        }
        for k in 0..3 {
            let w = e.r32(s + 4 * k);
            e.w32(d + 4 * k, w);
        }
        e.free(s);
        return;
    }
    v_copy_into(e, d, s);
}

fn v_sort<E: Env>(e: &mut E, v: u32) {
    let n = e.r32(v);
    let k = e.r32(v + 12) as i32;
    // Сортировка Шелла: на месте, без дополнительной памяти.
    let mut gap = 1u32;
    while gap < n / 3 {
        gap = gap * 3 + 1;
    }
    while gap > 0 {
        for i in gap..n {
            let x = vget(e, v, i);
            let mut j = i;
            while j >= gap {
                let y = vget(e, v, j - gap);
                if !less(e, k, x, y) {
                    break;
                }
                vset(e, v, j, y);
                j -= gap;
            }
            vset(e, v, j, x);
        }
        gap /= 3;
    }
}

fn less<E: Env>(e: &mut E, k: i32, x: u32, y: u32) -> bool {
    match k {
        kind::FLOAT => f32::from_bits(x) < f32::from_bits(y),
        kind::STR => s_cmp(e, x, y) < 0,
        _ => (x as i32) < (y as i32),
    }
}

// ---------------------------------------------------------------- ввод

fn read_tok<E: Env>(e: &mut E, k: i32) -> u32 {
    let mut c = loop {
        match e.getc() {
            None => {
                return if k == kind::STR { s_with_cap(e, 0) } else { 0 };
            }
            Some(b' ' | b'\t' | b'\n' | b'\r') => continue,
            Some(c) => break c,
        }
    };
    if k == kind::CHAR {
        return c as u32;
    }
    if k == kind::STR {
        let h = s_with_cap(e, 0);
        loop {
            s_push(e, h, c);
            match e.getc() {
                None => return h,
                Some(x @ (b' ' | b'\t' | b'\n' | b'\r')) => {
                    e.ungetc(x);
                    return h;
                }
                Some(x) => c = x,
            }
        }
    }
    let mut tmp = [0u8; 48];
    let mut n = 0;
    loop {
        if n < tmp.len() {
            tmp[n] = c;
            n += 1;
        }
        match e.getc() {
            None => break,
            Some(x @ (b' ' | b'\t' | b'\n' | b'\r')) => {
                e.ungetc(x);
                break;
            }
            Some(x) => c = x,
        }
    }
    if k == kind::FLOAT {
        parse_float(&tmp[..n]).unwrap_or(0.0).to_bits()
    } else {
        parse_int(&tmp[..n]).unwrap_or(0) as u32
    }
}

fn trim(s: &[u8]) -> &[u8] {
    let mut a = 0;
    while a < s.len() && matches!(s[a], b' ' | b'\t' | b'\n' | b'\r') {
        a += 1;
    }
    &s[a..]
}

/// Как stoi: пробелы, знак, цифры; хвост игнорируется; без цифр — None.
pub fn parse_int(s: &[u8]) -> Option<i32> {
    let s = trim(s);
    let (neg, s) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    let mut any = false;
    for &c in s {
        if !c.is_ascii_digit() {
            break;
        }
        any = true;
        v = (v * 10 + (c - b'0') as i64).min(1 << 40);
    }
    if !any {
        return None;
    }
    let v = if neg { -v } else { v };
    Some(v.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}

pub fn parse_float(s: &[u8]) -> Option<f32> {
    let s = trim(s);
    let (neg, s) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let low: [u8; 3] = [
        s.first().map_or(0, |c| c.to_ascii_lowercase()),
        s.get(1).map_or(0, |c| c.to_ascii_lowercase()),
        s.get(2).map_or(0, |c| c.to_ascii_lowercase()),
    ];
    if &low == b"inf" {
        return Some(if neg { f32::NEG_INFINITY } else { f32::INFINITY });
    }
    if &low == b"nan" {
        return Some(f32::NAN);
    }
    let mut m: f64 = 0.0;
    let mut exp: i32 = 0;
    let mut any = false;
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        m = m * 10.0 + (s[i] - b'0') as f64;
        any = true;
        i += 1;
    }
    if i < s.len() && s[i] == b'.' {
        i += 1;
        while i < s.len() && s[i].is_ascii_digit() {
            m = m * 10.0 + (s[i] - b'0') as f64;
            exp -= 1;
            any = true;
            i += 1;
        }
    }
    if !any {
        return None;
    }
    if i < s.len() && (s[i] == b'e' || s[i] == b'E') {
        if let Some(x) = parse_int(&s[i + 1..]) {
            exp = exp.saturating_add(x);
        }
    }
    let v = m * libm::pow(10.0, exp.clamp(-400, 400) as f64);
    let v = v as f32;
    Some(if neg { -v } else { v })
}

// ---------------------------------------------------------------- вывод

/// Буфер форматирования на стеке.
pub struct Fmt {
    b: [u8; 64],
    n: usize,
}

impl Fmt {
    pub const fn new() -> Self {
        Fmt { b: [0; 64], n: 0 }
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.b[..self.n]
    }
    fn push(&mut self, c: u8) {
        if self.n < self.b.len() {
            self.b[self.n] = c;
            self.n += 1;
        }
    }
    fn digits(&mut self, mut v: u128, min: usize) {
        let mut t = [0u8; 40];
        let mut k = 0;
        while v > 0 || k < min.max(1) {
            t[k] = b'0' + (v % 10) as u8;
            v /= 10;
            k += 1;
            if k == t.len() {
                break;
            }
        }
        while k > 0 {
            k -= 1;
            self.push(t[k]);
        }
    }
    pub fn int(&mut self, v: i64, base: u32, upper: bool) {
        let mut u = if base == 10 && v < 0 {
            self.push(b'-');
            v.unsigned_abs()
        } else if base == 10 {
            v as u64
        } else {
            v as u32 as u64
        };
        if base == 10 {
            self.digits(u as u128, 1);
            return;
        }
        let mut t = [0u8; 16];
        let mut k = 0;
        loop {
            let d = (u % 16) as u8;
            t[k] = if d < 10 {
                b'0' + d
            } else if upper {
                b'A' + d - 10
            } else {
                b'a' + d - 10
            };
            u /= 16;
            k += 1;
            if u == 0 {
                break;
            }
        }
        while k > 0 {
            k -= 1;
            self.push(t[k]);
        }
    }

    /// %f / %e / %g для f32 (точность ≤ 30).
    pub fn float(&mut self, x: f32, conv: u8, prec: u32) {
        if x.is_nan() {
            self.push(b'n');
            self.push(b'a');
            self.push(b'n');
            return;
        }
        if x.is_sign_negative() {
            self.push(b'-');
        }
        let x = libm::fabs(x as f64);
        if x.is_infinite() {
            self.push(b'i');
            self.push(b'n');
            self.push(b'f');
            return;
        }
        let prec = prec.min(30) as i32;
        match conv {
            b'f' => {
                if x >= 1e29 {
                    self.exp_form(x, prec.min(16), false);
                } else {
                    self.fixed(x, prec, false);
                }
            }
            b'e' => self.exp_form(x, prec, false),
            _ => {
                let p = if prec == 0 { 1 } else { prec };
                let (_, ex) = Self::sci(x, (p - 1).min(16));
                if ex < p && ex >= -4 {
                    self.fixed(x, p - 1 - ex, true);
                } else {
                    self.exp_form(x, p - 1, true);
                }
            }
        }
    }

    /// x = m × 10^ex, m — целое из (p+1) цифр.
    fn sci(x: f64, p: i32) -> (u128, i32) {
        if x == 0.0 {
            return (0, 0);
        }
        let mut ex = libm::floor(libm::log10(x)) as i32;
        let mut m = libm::round(x * libm::pow(10.0, (p - ex) as f64)) as u128;
        let lim = 10u128.pow(p as u32 + 1);
        if m >= lim {
            ex += 1;
            m = libm::round(x * libm::pow(10.0, (p - ex) as f64)) as u128;
        } else if m < lim / 10 {
            ex -= 1;
            m = libm::round(x * libm::pow(10.0, (p - ex) as f64)) as u128;
        }
        (m, ex)
    }

    fn frac_out(&mut self, digits: &[u8], strip: bool) {
        let mut end = digits.len();
        if strip {
            while end > 0 && digits[end - 1] == b'0' {
                end -= 1;
            }
        }
        if end > 0 {
            self.push(b'.');
            for &d in &digits[..end] {
                self.push(d);
            }
        }
    }

    fn fixed(&mut self, x: f64, prec: i32, strip: bool) {
        let p = prec.min(18);
        let scaled = libm::round(x * libm::pow(10.0, p as f64)) as u128;
        let pw = 10u128.pow(p as u32);
        self.digits(scaled / pw, 1);
        let mut fr = [b'0'; 30];
        let mut f = scaled % pw;
        for k in (0..p as usize).rev() {
            fr[k] = b'0' + (f % 10) as u8;
            f /= 10;
        }
        self.frac_out(&fr[..prec as usize], strip);
    }

    fn exp_form(&mut self, x: f64, prec: i32, strip: bool) {
        let p = prec.min(16);
        let (m, ex) = Self::sci(x, p);
        let pw = 10u128.pow(p as u32);
        self.digits(m / pw, 1);
        let mut fr = [b'0'; 30];
        let mut f = m % pw;
        for k in (0..p as usize).rev() {
            fr[k] = b'0' + (f % 10) as u8;
            f /= 10;
        }
        self.frac_out(&fr[..prec as usize], strip);
        self.push(b'e');
        self.push(if ex < 0 { b'-' } else { b'+' });
        self.digits(ex.unsigned_abs() as u128, 2);
    }
}

impl Default for Fmt {
    fn default() -> Self {
        Self::new()
    }
}

fn pad<E: Env>(e: &mut E, c: u8, n: usize) {
    let b = [c; 16];
    let mut n = n;
    while n > 0 {
        let k = n.min(16);
        e.out(&b[..k]);
        n -= k;
    }
}

fn print_val<E: Env>(e: &mut E, v: u32, sp: u32) {
    let conv = sp as u8;
    let flags = (sp >> 8) & 0xff;
    let width = ((sp >> 16) & 0xff) as usize;
    let prec = sp >> 24;
    if conv == b's' {
        let mut n = len(e, v) as usize;
        if prec != 0xff {
            n = n.min(prec as usize);
        }
        let padn = width.saturating_sub(n);
        if flags & spec::LEFT == 0 {
            pad(e, b' ', padn);
        }
        if n > 0 {
            let b = buf(e, v);
            e.out_mem(b, n as u32);
        }
        if flags & spec::LEFT != 0 {
            pad(e, b' ', padn);
        }
        if flags & spec::OWNED != 0 {
            s_free(e, v);
        }
        return;
    }
    let mut f = Fmt::new();
    match conv {
        b'c' => f.push(v as u8),
        b'd' => {
            if flags & spec::PLUS != 0 && v as i32 >= 0 {
                f.push(b'+');
            }
            f.int(v as i32 as i64, 10, false)
        }
        b'u' => f.int(v as i64, 10, false),
        b'x' => f.int(v as i64, 16, false),
        b'X' => f.int(v as i64, 16, true),
        _ => {
            let x = f32::from_bits(v);
            if flags & spec::PLUS != 0 && !x.is_sign_negative() {
                f.push(b'+');
            }
            f.float(x, conv, if prec == 0xff { 6 } else { prec });
        }
    }
    let s = f.as_bytes();
    let padn = width.saturating_sub(s.len());
    if flags & spec::LEFT != 0 {
        e.out(s);
        pad(e, b' ', padn);
    } else if flags & spec::ZERO != 0 && conv != b'c' {
        // Нули — после знака.
        let (sign, rest) = if !s.is_empty() && (s[0] == b'-' || s[0] == b'+') { s.split_at(1) } else { s.split_at(0) };
        e.out(sign);
        pad(e, b'0', padn);
        e.out(rest);
    } else {
        pad(e, b' ', padn);
        e.out(s);
    }
}

// ---------------------------------------------------------------- cmath

fn math(x: f32, y: f32, id: i32) -> u32 {
    use libm::*;
    let r = match id {
        0 => sqrtf(x),
        1 => sinf(x),
        2 => cosf(x),
        3 => tanf(x),
        4 => asinf(x),
        5 => acosf(x),
        6 => atanf(x),
        7 => atan2f(x, y),
        8 => expf(x),
        9 => logf(x),
        10 => log10f(x),
        11 => log2f(x),
        12 => powf(x, y),
        13 => fabsf(x),
        14 => floorf(x),
        15 => ceilf(x),
        16 => roundf(x),
        17 => truncf(x),
        18 => fmodf(x, y),
        19 => hypotf(x, y),
        20 => fminf(x, y),
        21 => fmaxf(x, y),
        22 => sinhf(x),
        23 => coshf(x),
        24 => tanhf(x),
        25 => cbrtf(x),
        26 => return x.is_nan() as u32,
        27 => return x.is_infinite() as u32,
        28 => exp2f(x),
        _ => f32::NAN,
    };
    r.to_bits()
}

/// Текст ошибки выполнения.
pub fn err_text(code: i32) -> &'static str {
    match code {
        err::INDEX => tr!("index out of bounds", "индекс вне границ"),
        err::DIV0 => tr!("division by zero", "деление на ноль"),
        err::STACK => tr!("stack overflow (recursion too deep?)", "переполнение стека (слишком глубокая рекурсия?)"),
        err::NOMEM => tr!("out of memory", "не хватает памяти"),
        err::EMPTY => tr!("empty container", "контейнер пуст"),
        err::CONV => tr!("string is not a number", "строка не является числом"),
        err::ARG => tr!("invalid argument", "неверный аргумент"),
        _ => tr!("runtime error", "ошибка выполнения"),
    }
}
