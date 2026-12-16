//! Соглашения между кодом, порождённым RCC, и средой выполнения в ядре.
//! Все функции среды — `extern "C"`, аргументы и результат — 32-битные слова
//! (float передаётся битами), вызываются через `callx8`.

/// Функции среды выполнения. Таблица адресов передаётся компилятору в [`crate::Target`].
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rt {
    /// fail(code, line, a, b) -> !
    Fail = 0,
    /// print_lit(ptr, len)
    PrintLit,
    /// print_val(value, spec)
    PrintVal,
    /// s_lit(ptr, len) -> str
    SLit,
    /// s_new() -> str
    SNew,
    /// s_clone(s) -> str
    SClone,
    /// s_free(s)
    SFree,
    /// s_cat(a, b, flags) -> str   (flags: bit0 — освободить a, bit1 — b)
    SCat,
    /// s_cat_char(a, c, flags) -> str
    SCatChar,
    /// s_assign(dst, src, owned)
    SAssign,
    /// s_append(s, t, owned)
    SAppend,
    /// s_push(s, c)
    SPush,
    /// s_pop(s, line) -> c
    SPop,
    /// s_len(s) -> int
    SLen,
    /// s_ptr(s, i, line) -> адрес байта (i = 0x7fffffff — последний)
    SPtr,
    /// s_cmp(a, b, flags) -> <0 / 0 / >0
    SCmp,
    /// s_substr(s, pos, len, line) -> str
    SSubstr,
    /// s_find(s, t, pos, owned) -> int
    SFind,
    /// s_find_char(s, c, pos) -> int
    SFindChar,
    /// s_insert(s, pos, t, owned, line)
    SInsert,
    /// s_erase(s, pos, n, line)
    SErase,
    /// s_clear(s)
    SClear,
    /// s_from_int(v) -> str
    SFromInt,
    /// s_from_float(bits) -> str
    SFromFloat,
    /// stoi(s, owned, line) -> int
    Stoi,
    /// stof(s, owned, line) -> float
    Stof,
    /// getline() -> str
    Getline,
    /// read_tok(kind) -> значение (kind: 0 int, 1 float, 2 str, 3 char)
    ReadTok,
    /// v_new(kind) -> vec
    VNew,
    /// v_free(v)
    VFree,
    /// v_clone(v) -> vec
    VClone,
    /// v_assign(dst, src, owned)
    VAssign,
    /// v_push(v, x, owned)
    VPush,
    /// v_pop(v, line) -> x (строка — во владение)
    VPop,
    /// v_ptr(v, i, line) -> адрес элемента (i = 0x7fffffff — последний)
    VPtr,
    /// v_size(v) -> int
    VSize,
    /// v_clear(v)
    VClear,
    /// v_insert(v, i, x, owned, line)
    VInsert,
    /// v_erase(v, i, line)
    VErase,
    /// v_resize(v, n, fill, owned)
    VResize,
    /// v_sort(v)
    VSort,
    /// v_reverse(v)
    VReverse,
    /// v_from_arr(kind, ptr, n) -> vec
    VFromArr,
    /// obj_swap(a, b) — обмен содержимым двух string/vector
    ObjSwap,
    /// f_arith(a, b, op) -> float
    FArith,
    /// f_rel(a, b, op) -> 0/1
    FRel,
    /// f_conv(x, op) — 0: int→float, 1: float→int
    FConv,
    /// math(x, y, id) -> float (isnan/isinf -> int)
    Math,
    Millis,
    /// delay(ms)
    Delay,
    Getpid,
    Rand,
    /// srand(seed)
    Srand,
    /// exit(code) -> !
    Exit,
    /// args() -> str
    Args,
    /// memzero(ptr, len)
    Memzero,
    /// hw(a, b, op, owned) — функции `<mtools.h>` (см. [`hw`]): a, b — числа
    /// или string; owned: bit0 — освободить a, bit1 — b.
    Hw,
}

pub const RT_COUNT: usize = Rt::Hw as usize + 1;

/// Функции `<mtools.h>`: (имя, op, аргументы, результат).
/// Аргументы: b'i' — int, b's' — string. Результат: b'v' — нет, b'i', b's'.
pub mod hw {
    pub const PIN_MODE: i32 = 0;
    pub const DWRITE: i32 = 1;
    pub const DREAD: i32 = 2;
    pub const WIFI_CONNECTED: i32 = 10;
    pub const WIFI_SSID: i32 = 11;
    pub const WIFI_IP: i32 = 12;
    pub const WIFI_RSSI: i32 = 13;
    pub const WIFI_MAC: i32 = 14;
    pub const TCP_LISTEN: i32 = 20;
    pub const TCP_ACCEPT: i32 = 21;
    pub const TCP_CONNECT: i32 = 22;
    pub const TCP_SEND: i32 = 23;
    pub const TCP_RECV: i32 = 24;
    pub const TCP_PEER: i32 = 25;
    pub const TCP_CLOSE: i32 = 26;
    pub const HOSTNAME: i32 = 30;
    pub const UPTIME: i32 = 31;

    pub const FUNCS: &[(&str, i32, &[u8], u8)] = &[
        ("pinMode", PIN_MODE, b"ii", b'v'),
        ("digitalWrite", DWRITE, b"ii", b'v'),
        ("digitalRead", DREAD, b"i", b'i'),
        ("wifiConnected", WIFI_CONNECTED, b"", b'i'),
        ("wifiSSID", WIFI_SSID, b"", b's'),
        ("wifiIP", WIFI_IP, b"", b's'),
        ("wifiRSSI", WIFI_RSSI, b"", b'i'),
        ("wifiMAC", WIFI_MAC, b"", b's'),
        ("tcpListen", TCP_LISTEN, b"i", b'i'),
        ("tcpAccept", TCP_ACCEPT, b"i", b'i'),
        ("tcpConnect", TCP_CONNECT, b"si", b'i'),
        ("tcpSend", TCP_SEND, b"is", b'i'),
        ("tcpRecv", TCP_RECV, b"i", b's'),
        ("tcpPeer", TCP_PEER, b"i", b's'),
        ("tcpClose", TCP_CLOSE, b"i", b'v'),
        ("hostname", HOSTNAME, b"", b's'),
        ("uptime", UPTIME, b"", b'i'),
    ];

    pub const CONSTS: &[(&str, i32)] = &[
        ("INPUT", 0),
        ("OUTPUT", 1),
        ("INPUT_PULLUP", 2),
        ("INPUT_PULLDOWN", 3),
        ("LOW", 0),
        ("HIGH", 1),
        ("LED_BUILTIN", 2),
    ];

    /// Наибольший объём строки, который отдаёт среда за раз (tcpRecv и т. п.).
    pub const STR_MAX: usize = 512;
}

/// Коды ошибок времени выполнения (`Rt::Fail`).
pub mod err {
    pub const INDEX: i32 = 1;
    pub const DIV0: i32 = 2;
    pub const STACK: i32 = 3;
    pub const NOMEM: i32 = 4;
    pub const EMPTY: i32 = 5;
    pub const CONV: i32 = 6;
    pub const ARG: i32 = 7;
}

/// Виды элементов vector (и значений для read_tok).
pub mod kind {
    pub const INT: i32 = 0;
    pub const FLOAT: i32 = 1;
    pub const STR: i32 = 2;
    pub const CHAR: i32 = 3;
}

/// Операции `Rt::FArith` и `Rt::FRel`.
pub mod fop {
    pub const ADD: i32 = 0;
    pub const SUB: i32 = 1;
    pub const MUL: i32 = 2;
    pub const DIV: i32 = 3;
    pub const MOD: i32 = 4;
    pub const NEG: i32 = 5;
    pub const EQ: i32 = 0;
    pub const NE: i32 = 1;
    pub const LT: i32 = 2;
    pub const LE: i32 = 3;
    pub const GT: i32 = 4;
    pub const GE: i32 = 5;
    pub const TRUTH: i32 = 6;
}

/// Спецификация вывода для `Rt::PrintVal`:
/// `conv | flags << 8 | width << 16 | prec << 24`, prec 0xFF — по умолчанию.
pub mod spec {
    pub const LEFT: u32 = 1;
    pub const ZERO: u32 = 2;
    pub const PLUS: u32 = 4;
    /// Значение — строка во владении: среда освободит её после печати.
    pub const OWNED: u32 = 8;
    pub const fn make(conv: u8, flags: u32, width: u32, prec: u32) -> i32 {
        (conv as u32 | flags << 8 | (width & 0xff) << 16 | (prec & 0xff) << 24) as i32
    }
}

/// Функции `<cmath>` для `Rt::Math`.
pub mod math {
    pub const NAMES: &[(&str, i32, u8)] = &[
        // (имя, id, число аргументов)
        ("sqrt", 0, 1),
        ("sin", 1, 1),
        ("cos", 2, 1),
        ("tan", 3, 1),
        ("asin", 4, 1),
        ("acos", 5, 1),
        ("atan", 6, 1),
        ("atan2", 7, 2),
        ("exp", 8, 1),
        ("log", 9, 1),
        ("log10", 10, 1),
        ("log2", 11, 1),
        ("pow", 12, 2),
        ("fabs", 13, 1),
        ("floor", 14, 1),
        ("ceil", 15, 1),
        ("round", 16, 1),
        ("trunc", 17, 1),
        ("fmod", 18, 2),
        ("hypot", 19, 2),
        ("fmin", 20, 2),
        ("fmax", 21, 2),
        ("sinh", 22, 1),
        ("cosh", 23, 1),
        ("tanh", 24, 1),
        ("cbrt", 25, 1),
        ("isnan", 26, 1),
        ("isinf", 27, 1),
        ("exp2", 28, 1),
    ];
    pub const FMIN: i32 = 20;
    pub const FMAX: i32 = 21;
    pub const FABS: i32 = 13;
    /// isnan/isinf возвращают 0/1 как float-биты целого? Нет: как int.
    pub const fn returns_int(id: i32) -> bool {
        id == 26 || id == 27
    }
}

/// Размер пула литералов в начале кода слота (L32R читает только «назад»).
pub const POOL: usize = 1024;
/// Запас стека под обработчики среды и прерывания (байт).
pub const STACK_MARGIN: u32 = 2048;
