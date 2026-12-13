//! Кодирование инструкций Xtensa LX (24-битные форматы RRR, RRI8, BRI12, CALL, RI16).
//! Регистры — номера 0..15 (a0..a15).

#[inline]
pub const fn rrr(op2: u32, op1: u32, r: u32, s: u32, t: u32) -> u32 {
    (op2 << 20) | (op1 << 16) | (r << 12) | (s << 8) | (t << 4)
}
#[inline]
const fn rri8(imm8: u32, r: u32, s: u32, t: u32, op0: u32) -> u32 {
    ((imm8 & 0xff) << 16) | (r << 12) | (s << 8) | (t << 4) | op0
}

pub const fn add(r: u32, s: u32, t: u32) -> u32 { rrr(8, 0, r, s, t) }
pub const fn sub(r: u32, s: u32, t: u32) -> u32 { rrr(0xC, 0, r, s, t) }
pub const fn and(r: u32, s: u32, t: u32) -> u32 { rrr(1, 0, r, s, t) }
pub const fn or(r: u32, s: u32, t: u32) -> u32 { rrr(2, 0, r, s, t) }
pub const fn xor(r: u32, s: u32, t: u32) -> u32 { rrr(3, 0, r, s, t) }
/// r = (s << 2) + t
pub const fn addx4(r: u32, s: u32, t: u32) -> u32 { rrr(0xA, 0, r, s, t) }
pub const fn neg(r: u32, t: u32) -> u32 { rrr(6, 0, r, 0, t) }
pub const fn abs(r: u32, t: u32) -> u32 { rrr(6, 0, r, 1, t) }
pub const fn mull(r: u32, s: u32, t: u32) -> u32 { rrr(8, 2, r, s, t) }
pub const fn quos(r: u32, s: u32, t: u32) -> u32 { rrr(0xD, 2, r, s, t) }
pub const fn rems(r: u32, s: u32, t: u32) -> u32 { rrr(0xF, 2, r, s, t) }
/// SAR = 32 - s (для sll)
pub const fn ssl(s: u32) -> u32 { rrr(4, 0, 1, s, 0) }
/// SAR = s (для sra/srl)
pub const fn ssr(s: u32) -> u32 { rrr(4, 0, 0, s, 0) }
pub const fn sll(r: u32, s: u32) -> u32 { rrr(0xA, 1, r, s, 0) }
pub const fn sra(r: u32, t: u32) -> u32 { rrr(0xB, 1, r, 0, t) }
pub const fn mov(r: u32, s: u32) -> u32 { or(r, s, s) }
pub const fn callx8(s: u32) -> u32 { rrr(0, 0, 0, s, 0xE) }
pub const RETW: u32 = 0x000090;

pub const fn l32i(t: u32, s: u32, off: u32) -> u32 { rri8(off >> 2, 2, s, t, 2) }
pub const fn s32i(t: u32, s: u32, off: u32) -> u32 { rri8(off >> 2, 6, s, t, 2) }
pub const fn l8ui(t: u32, s: u32, off: u32) -> u32 { rri8(off, 0, s, t, 2) }
pub const fn s8i(t: u32, s: u32, off: u32) -> u32 { rri8(off, 4, s, t, 2) }
pub const fn addi(t: u32, s: u32, imm: i32) -> u32 { rri8(imm as u32, 0xC, s, t, 2) }
pub const fn movi(t: u32, imm: i32) -> u32 {
    let i = imm as u32;
    ((i & 0xff) << 16) | (0xA << 12) | (((i >> 8) & 0xF) << 8) | (t << 4) | 2
}

/// Условные переходы «регистр-регистр»: цель = PC + 4 + imm8.
pub const BEQ: u32 = 1;
pub const BNE: u32 = 9;
pub const BLT: u32 = 2;
pub const BGE: u32 = 0xA;
pub const BLTU: u32 = 3;
pub const BGEU: u32 = 0xB;
pub const fn bcc(cond: u32, s: u32, t: u32, imm8: i32) -> u32 { rri8(imm8 as u32, cond, s, t, 7) }

/// beqz/bnez: цель = PC + 4 + imm12.
pub const fn beqz(s: u32, imm12: i32) -> u32 { (((imm12 as u32) & 0xfff) << 12) | (s << 8) | (1 << 4) | 6 }
pub const fn bnez(s: u32, imm12: i32) -> u32 { (((imm12 as u32) & 0xfff) << 12) | (s << 8) | (1 << 6) | (1 << 4) | 6 }
/// entry as, framesize
pub const fn entry(s: u32, frame: u32) -> u32 { ((frame >> 3) << 12) | (s << 8) | (3 << 4) | 6 }
/// j: цель = PC + 4 + off
pub const fn j(off: i32) -> u32 { (((off as u32) & 0x3ffff) << 6) | 6 }
/// call8: цель = (PC & !3) + 4 + off*4
pub const fn call8(off: i32) -> u32 { (((off as u32) & 0x3ffff) << 6) | (2 << 4) | 5 }
/// l32r: адрес = ((PC + 3) & !3) + (imm16 | 0xFFFF0000) * 4
pub const fn l32r(t: u32, imm16: u32) -> u32 { ((imm16 & 0xffff) << 8) | (t << 4) | 1 }
