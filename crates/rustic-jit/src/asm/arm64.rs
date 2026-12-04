//! An AArch64 (A64) encoder for the forms the code generators use (Arm
//! ARM, section C6). Register 31 is `xzr` or `sp` depending on the form;
//! x18 is the platform register on Apple and Windows and is never used.

use super::{Buffer, FixupKind, Label};

/// A general-purpose register (x0..x30, or 31 for xzr/sp).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct X(pub u8);

/// A SIMD/FP register used as a double.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D(pub u8);

/// The zero register (in most forms) or the stack pointer.
pub const ZR: X = X(31);
/// The stack pointer (in add/sub immediate and load/store pair forms).
pub const SP: X = X(31);
/// The frame pointer.
pub const FP: X = X(29);
/// The link register.
pub const LR: X = X(30);

/// A condition code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Cond {
    /// Equal.
    Eq = 0,
    /// Not equal.
    Ne = 1,
    /// Unsigned higher or same (carry set).
    Hs = 2,
    /// Unsigned lower.
    Lo = 3,
    /// Minus (float: less than, ordered).
    Mi = 4,
    /// Plus or zero (float: not less than, or unordered).
    Pl = 5,
    /// Overflow.
    Vs = 6,
    /// No overflow.
    Vc = 7,
    /// Unsigned higher.
    Hi = 8,
    /// Unsigned lower or same (float: less or equal, ordered).
    Ls = 9,
    /// Signed greater or equal (float: ordered).
    Ge = 10,
    /// Signed less (float: less or unordered).
    Lt = 11,
    /// Signed greater (float: ordered).
    Gt = 12,
    /// Signed less or equal.
    Le = 13,
}

/// Three-register integer operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op3 {
    /// `add`
    Add,
    /// `sub`
    Sub,
    /// `adds` (sets flags)
    Adds,
    /// `subs` (sets flags)
    Subs,
    /// `and`
    And,
    /// `orr`
    Orr,
    /// `eor`
    Eor,
    /// `lslv`
    Lsl,
    /// `asrv`
    Asr,
    /// `lsrv`
    Lsr,
    /// `sdiv`
    Sdiv,
}

/// Two- and three-register double operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FOp {
    /// `fadd`
    Add,
    /// `fsub`
    Sub,
    /// `fmul`
    Mul,
    /// `fdiv`
    Div,
}

/// The assembler.
#[derive(Debug, Default)]
pub struct Asm {
    /// The code and its labels.
    pub buf: Buffer,
}

fn r(x: X) -> u32 {
    u32::from(x.0 & 31)
}

fn d(x: D) -> u32 {
    u32::from(x.0 & 31)
}

impl Asm {
    /// An empty assembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Emit one instruction word.
    pub fn word(&mut self, w: u32) {
        self.buf.u32(w);
    }

    /// `movz xd, #imm16, lsl #(16 * hw)`.
    pub fn movz(&mut self, rd: X, imm: u16, hw: u8) {
        self.word(0xD280_0000 | (u32::from(hw & 3) << 21) | (u32::from(imm) << 5) | r(rd));
    }

    /// `movk xd, #imm16, lsl #(16 * hw)`.
    pub fn movk(&mut self, rd: X, imm: u16, hw: u8) {
        self.word(0xF280_0000 | (u32::from(hw & 3) << 21) | (u32::from(imm) << 5) | r(rd));
    }

    /// `movn xd, #imm16, lsl #(16 * hw)`.
    pub fn movn(&mut self, rd: X, imm: u16, hw: u8) {
        self.word(0x9280_0000 | (u32::from(hw & 3) << 21) | (u32::from(imm) << 5) | r(rd));
    }

    /// Load a 64-bit constant in as few instructions as `movz`/`movn` and
    /// `movk` allow.
    pub fn mov_imm(&mut self, rd: X, value: u64) {
        let halves: [u16; 4] = std::array::from_fn(|i| (value >> (16 * i)) as u16);
        let ones = halves.iter().filter(|&&h| h == 0xFFFF).count();
        let zeros = halves.iter().filter(|&&h| h == 0).count();
        if ones > zeros {
            // Start from all ones.
            let first = halves.iter().position(|&h| h != 0xFFFF).unwrap_or(0);
            self.movn(rd, !halves[first], first as u8);
            for (i, &h) in halves.iter().enumerate().skip(first + 1) {
                if h != 0xFFFF {
                    self.movk(rd, h, i as u8);
                }
            }
        } else {
            let first = halves.iter().position(|&h| h != 0).unwrap_or(0);
            self.movz(rd, halves[first], first as u8);
            for (i, &h) in halves.iter().enumerate().skip(first + 1) {
                if h != 0 {
                    self.movk(rd, h, i as u8);
                }
            }
        }
    }

    /// `mov xd, xm` (`orr xd, xzr, xm`).
    pub fn mov(&mut self, rd: X, rm: X) {
        self.word(0xAA00_03E0 | (r(rm) << 16) | r(rd));
    }

    /// `mov wd, wm` (zero-extends).
    pub fn mov32(&mut self, rd: X, rm: X) {
        self.word(0x2A00_03E0 | (r(rm) << 16) | r(rd));
    }

    /// `ldr xt, [xn, #offset]`, `offset` a multiple of 8 below 32768.
    pub fn ldr(&mut self, rt: X, rn: X, offset: u32) {
        debug_assert!(offset % 8 == 0 && offset < 32768);
        self.word(0xF940_0000 | ((offset / 8) << 10) | (r(rn) << 5) | r(rt));
    }

    /// `str xt, [xn, #offset]`.
    pub fn str(&mut self, rt: X, rn: X, offset: u32) {
        debug_assert!(offset % 8 == 0 && offset < 32768);
        self.word(0xF900_0000 | ((offset / 8) << 10) | (r(rn) << 5) | r(rt));
    }

    /// `ldr xt, [xn, xm]`.
    pub fn ldr_rr(&mut self, rt: X, rn: X, rm: X) {
        self.word(0xF860_6800 | (r(rm) << 16) | (r(rn) << 5) | r(rt));
    }

    /// `str xt, [xn, xm]`.
    pub fn str_rr(&mut self, rt: X, rn: X, rm: X) {
        self.word(0xF820_6800 | (r(rm) << 16) | (r(rn) << 5) | r(rt));
    }

    /// A three-register operation on 64 (`wide`) or 32 bits.
    pub fn op3(&mut self, op: Op3, rd: X, rn: X, rm: X, wide: bool) {
        let base = match op {
            Op3::Add => 0x0B00_0000,
            Op3::Sub => 0x4B00_0000,
            Op3::Adds => 0x2B00_0000,
            Op3::Subs => 0x6B00_0000,
            Op3::And => 0x0A00_0000,
            Op3::Orr => 0x2A00_0000,
            Op3::Eor => 0x4A00_0000,
            Op3::Lsl => 0x1AC0_2000,
            Op3::Asr => 0x1AC0_2800,
            Op3::Lsr => 0x1AC0_2400,
            Op3::Sdiv => 0x1AC0_0C00,
        };
        let sf = if wide { 0x8000_0000 } else { 0 };
        self.word(base | sf | (r(rm) << 16) | (r(rn) << 5) | r(rd));
    }

    /// `cmp xn, xm` (64-bit, `wide`) or `cmp wn, wm`.
    pub fn cmp(&mut self, rn: X, rm: X, wide: bool) {
        self.op3(Op3::Subs, ZR, rn, rm, wide);
    }

    /// `cmp xn, #imm12`.
    pub fn cmp_imm(&mut self, rn: X, imm: u16, wide: bool) {
        debug_assert!(imm < 4096);
        let sf = if wide { 0x8000_0000 } else { 0 };
        self.word(0x7100_001F | sf | (u32::from(imm) << 10) | (r(rn) << 5));
    }

    /// `cmn xn, #imm12` (`adds xzr, xn, #imm`).
    pub fn cmn_imm(&mut self, rn: X, imm: u16) {
        debug_assert!(imm < 4096);
        self.word(0xB100_001F | (u32::from(imm) << 10) | (r(rn) << 5));
    }

    /// `add xd, xn, #imm12` (`xn`/`xd` may be sp).
    pub fn add_imm(&mut self, rd: X, rn: X, imm: u16) {
        debug_assert!(imm < 4096);
        self.word(0x9100_0000 | (u32::from(imm) << 10) | (r(rn) << 5) | r(rd));
    }

    /// `sub xd, xn, #imm12` (`xn`/`xd` may be sp).
    pub fn sub_imm(&mut self, rd: X, rn: X, imm: u16) {
        debug_assert!(imm < 4096);
        self.word(0xD100_0000 | (u32::from(imm) << 10) | (r(rn) << 5) | r(rd));
    }

    /// `lsr xd, xn, #shift`.
    pub fn lsr_imm(&mut self, rd: X, rn: X, shift: u8) {
        self.word(0xD340_FC00 | (u32::from(shift & 63) << 16) | (r(rn) << 5) | r(rd));
    }

    /// `lsl xd, xn, #shift`.
    pub fn lsl_imm(&mut self, rd: X, rn: X, shift: u8) {
        let shift = u32::from(shift & 63);
        let immr = (64 - shift) & 63;
        let imms = 63 - shift;
        self.word(0xD340_0000 | (immr << 16) | (imms << 10) | (r(rn) << 5) | r(rd));
    }

    /// `mvn wd, wm`.
    pub fn mvn32(&mut self, rd: X, rm: X) {
        self.word(0x2A20_03E0 | (r(rm) << 16) | r(rd));
    }

    /// `msub wd, wn, wm, wa`: `wd = wa - wn * wm`.
    pub fn msub32(&mut self, rd: X, rn: X, rm: X, ra: X) {
        self.word(0x1B00_8000 | (r(rm) << 16) | (r(ra) << 10) | (r(rn) << 5) | r(rd));
    }

    /// `smull xd, wn, wm`.
    pub fn smull(&mut self, rd: X, rn: X, rm: X) {
        self.word(0x9B20_7C00 | (r(rm) << 16) | (r(rn) << 5) | r(rd));
    }

    /// `sxtw xd, wn`.
    pub fn sxtw(&mut self, rd: X, rn: X) {
        self.word(0x9340_7C00 | (r(rn) << 5) | r(rd));
    }

    /// `cmp xn, wm, sxtw`: whether `xn` equals `wm` sign-extended.
    pub fn cmp_sxtw(&mut self, rn: X, rm: X) {
        self.word(0xEB20_C01F | (r(rm) << 16) | (r(rn) << 5));
    }

    /// `b label`.
    pub fn b(&mut self, label: Label) {
        self.buf.fixup(label, FixupKind::Branch26);
        self.word(0x1400_0000);
    }

    /// `b.cond label`.
    pub fn b_cond(&mut self, cond: Cond, label: Label) {
        self.buf.fixup(label, FixupKind::Branch19);
        self.word(0x5400_0000 | cond as u32);
    }

    /// `cbz xt, label` (`wide`) or `cbz wt, label`.
    pub fn cbz(&mut self, rt: X, label: Label, wide: bool) {
        self.buf.fixup(label, FixupKind::Branch19);
        self.word(if wide { 0xB400_0000 } else { 0x3400_0000 } | r(rt));
    }

    /// `cbnz xt, label` (`wide`) or `cbnz wt, label`.
    pub fn cbnz(&mut self, rt: X, label: Label, wide: bool) {
        self.buf.fixup(label, FixupKind::Branch19);
        self.word(if wide { 0xB500_0000 } else { 0x3500_0000 } | r(rt));
    }

    /// `blr xn`.
    pub fn blr(&mut self, rn: X) {
        self.word(0xD63F_0000 | (r(rn) << 5));
    }

    /// `br xn`.
    pub fn br(&mut self, rn: X) {
        self.word(0xD61F_0000 | (r(rn) << 5));
    }

    /// `ret`.
    pub fn ret(&mut self) {
        self.word(0xD65F_03C0);
    }

    fn pair(&mut self, base: u32, rt: X, rt2: X, rn: X, offset: i16) {
        debug_assert!(offset % 8 == 0 && (-512..512).contains(&offset));
        let imm7 = ((offset / 8) as u32) & 0x7F;
        self.word(base | (imm7 << 15) | (r(rt2) << 10) | (r(rn) << 5) | r(rt));
    }

    /// `stp xt, xt2, [xn, #offset]!`.
    pub fn stp_pre(&mut self, rt: X, rt2: X, rn: X, offset: i16) {
        self.pair(0xA980_0000, rt, rt2, rn, offset);
    }

    /// `stp xt, xt2, [xn, #offset]`.
    pub fn stp(&mut self, rt: X, rt2: X, rn: X, offset: i16) {
        self.pair(0xA900_0000, rt, rt2, rn, offset);
    }

    /// `ldp xt, xt2, [xn, #offset]`.
    pub fn ldp(&mut self, rt: X, rt2: X, rn: X, offset: i16) {
        self.pair(0xA940_0000, rt, rt2, rn, offset);
    }

    /// `ldp xt, xt2, [xn], #offset`.
    pub fn ldp_post(&mut self, rt: X, rt2: X, rn: X, offset: i16) {
        self.pair(0xA8C0_0000, rt, rt2, rn, offset);
    }

    /// `fmov dd, xn`.
    pub fn fmov_dx(&mut self, rd: D, rn: X) {
        self.word(0x9E67_0000 | (r(rn) << 5) | d(rd));
    }

    /// `fmov xd, dn`.
    pub fn fmov_xd(&mut self, rd: X, rn: D) {
        self.word(0x9E66_0000 | (d(rn) << 5) | r(rd));
    }

    /// `fmov dd, dn`.
    pub fn fmov_dd(&mut self, rd: D, rn: D) {
        self.word(0x1E60_4000 | (d(rn) << 5) | d(rd));
    }

    /// A three-register double operation.
    pub fn fop(&mut self, op: FOp, rd: D, rn: D, rm: D) {
        let base = match op {
            FOp::Add => 0x1E60_2800,
            FOp::Sub => 0x1E60_3800,
            FOp::Mul => 0x1E60_0800,
            FOp::Div => 0x1E60_1800,
        };
        self.word(base | (d(rm) << 16) | (d(rn) << 5) | d(rd));
    }

    /// `fsqrt dd, dn`.
    pub fn fsqrt(&mut self, rd: D, rn: D) {
        self.word(0x1E61_C000 | (d(rn) << 5) | d(rd));
    }

    /// `fneg dd, dn`.
    pub fn fneg(&mut self, rd: D, rn: D) {
        self.word(0x1E61_4000 | (d(rn) << 5) | d(rd));
    }

    /// `fcmp dn, dm`.
    pub fn fcmp(&mut self, rn: D, rm: D) {
        self.word(0x1E60_2000 | (d(rm) << 16) | (d(rn) << 5));
    }

    /// `fcvtzs xd, dn` (saturating, NaN to 0).
    pub fn fcvtzs(&mut self, rd: X, rn: D) {
        self.word(0x9E78_0000 | (d(rn) << 5) | r(rd));
    }

    /// `scvtf dd, xn` (`wide`) or `scvtf dd, wn`.
    pub fn scvtf(&mut self, rd: D, rn: X, wide: bool) {
        let sf = if wide { 0x8000_0000 } else { 0 };
        self.word(0x1E62_0000 | sf | (r(rn) << 5) | d(rd));
    }

    /// `ucvtf dd, wn`.
    pub fn ucvtf32(&mut self, rd: D, rn: X) {
        self.word(0x1E63_0000 | (r(rn) << 5) | d(rd));
    }

    /// `bti c`: a landing pad for calls (`blr`).
    pub fn bti_c(&mut self) {
        self.word(0xD503_245F);
    }

    /// `bti j`: a landing pad for indirect jumps (`br`).
    pub fn bti_j(&mut self) {
        self.word(0xD503_249F);
    }

    /// `paciasp`: sign the link register with the stack pointer.
    pub fn paciasp(&mut self) {
        self.word(0xD503_233F);
    }

    /// `autiasp`: authenticate the link register.
    pub fn autiasp(&mut self) {
        self.word(0xD503_23BF);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(f: impl FnOnce(&mut Asm)) -> Vec<u32> {
        let mut asm = Asm::new();
        f(&mut asm);
        asm.buf
            .raw()
            .chunks(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect()
    }

    const X9: X = X(9);
    const X10: X = X(10);
    const X11: X = X(11);

    // Every expectation is `llvm-mc --triple=aarch64 -mattr=+bti,+pauth
    // --show-encoding` output for the instruction in the comment.
    #[test]
    fn moves_and_memory() {
        assert_eq!(word(|a| a.movz(X9, 0x1234, 0)), [0xd2824689]); // mov x9, #0x1234
        assert_eq!(word(|a| a.movz(X9, 0xfff9, 3)), [0xd2ffff29]); // movz x9, #0xfff9, lsl #48
        assert_eq!(word(|a| a.movk(X9, 0xbeef, 1)), [0xf2b7dde9]); // movk x9, #0xbeef, lsl #16
        assert_eq!(word(|a| a.movn(X9, 0, 0)), [0x92800009]); // mov x9, #-1
        assert_eq!(word(|a| a.mov_imm(X9, u64::MAX)), [0x92800009]);
        assert_eq!(word(|a| a.mov_imm(X9, 0xFFF9_0000_0000_0000)), [0xd2ffff29]);
        assert_eq!(
            word(|a| a.mov_imm(X9, 0x0000_beef_0000_1234)),
            [0xd2824689, 0xf2d7dde9]
        ); // mov x9, #0x1234; movk x9, #0xbeef, lsl #32
        assert_eq!(word(|a| a.mov(X(19), X(0))), [0xaa0003f3]); // mov x19, x0
        assert_eq!(word(|a| a.mov32(X9, X10)), [0x2a0a03e9]); // mov w9, w10
        assert_eq!(word(|a| a.ldr(X9, X(19), 8)), [0xf9400669]); // ldr x9, [x19, #8]
        assert_eq!(word(|a| a.ldr(X9, X(19), 32760)), [0xf97ffe69]); // ldr x9, [x19, #32760]
        assert_eq!(word(|a| a.ldr(X9, X(21), 0)), [0xf94002a9]); // ldr x9, [x21]
        assert_eq!(word(|a| a.ldr_rr(X9, X(19), X(16))), [0xf8706a69]); // ldr x9, [x19, x16]
        assert_eq!(word(|a| a.str(X10, X(19), 16)), [0xf9000a6a]); // str x10, [x19, #16]
        assert_eq!(word(|a| a.str(X9, X(20), 8)), [0xf9000689]); // str x9, [x20, #8]
        assert_eq!(word(|a| a.str_rr(X10, X(19), X(16))), [0xf8306a6a]); // str x10, [x19, x16]
    }

    #[test]
    fn integer_operations() {
        assert_eq!(word(|a| a.op3(Op3::Add, X9, X10, X11, true)), [0x8b0b0149]); // add x9, x10, x11
        assert_eq!(word(|a| a.op3(Op3::Sub, X9, X10, X11, true)), [0xcb0b0149]); // sub x9, x10, x11
        assert_eq!(word(|a| a.op3(Op3::Add, X9, X10, X11, false)), [0x0b0b0149]); // add w9, w10, w11
        assert_eq!(word(|a| a.op3(Op3::Sub, X9, X10, X11, false)), [0x4b0b0149]); // sub w9, w10, w11
        assert_eq!(
            word(|a| a.op3(Op3::Adds, X9, X10, X11, false)),
            [0x2b0b0149]
        ); // adds w9, w10, w11
        assert_eq!(
            word(|a| a.op3(Op3::Subs, X9, X10, X11, false)),
            [0x6b0b0149]
        ); // subs w9, w10, w11
        assert_eq!(word(|a| a.op3(Op3::And, X9, X10, X11, false)), [0x0a0b0149]); // and w9, w10, w11
        assert_eq!(word(|a| a.op3(Op3::Orr, X9, X10, X11, false)), [0x2a0b0149]); // orr w9, w10, w11
        assert_eq!(word(|a| a.op3(Op3::Eor, X9, X10, X11, false)), [0x4a0b0149]); // eor w9, w10, w11
        assert_eq!(word(|a| a.op3(Op3::Orr, X9, X10, X11, true)), [0xaa0b0149]); // orr x9, x10, x11
        assert_eq!(word(|a| a.op3(Op3::And, X9, X10, X11, true)), [0x8a0b0149]); // and x9, x10, x11
        assert_eq!(word(|a| a.op3(Op3::Eor, X9, X10, X11, true)), [0xca0b0149]); // eor x9, x10, x11
        assert_eq!(word(|a| a.op3(Op3::Lsl, X9, X10, X11, false)), [0x1acb2149]); // lsl w9, w10, w11
        assert_eq!(word(|a| a.op3(Op3::Asr, X9, X10, X11, false)), [0x1acb2949]); // asr w9, w10, w11
        assert_eq!(word(|a| a.op3(Op3::Lsr, X9, X10, X11, false)), [0x1acb2549]); // lsr w9, w10, w11
        assert_eq!(
            word(|a| a.op3(Op3::Sdiv, X9, X10, X11, false)),
            [0x1acb0d49]
        ); // sdiv w9, w10, w11
        assert_eq!(word(|a| a.cmp(X9, X(22), true)), [0xeb16013f]); // cmp x9, x22
        assert_eq!(word(|a| a.cmp(X9, X10, false)), [0x6b0a013f]); // cmp w9, w10
        assert_eq!(word(|a| a.cmp_imm(X9, 5, true)), [0xf100153f]); // cmp x9, #5
        assert_eq!(word(|a| a.cmp_imm(X9, 5, false)), [0x7100153f]); // cmp w9, #5
        assert_eq!(word(|a| a.cmn_imm(X9, 1)), [0xb100053f]); // cmn x9, #1
        assert_eq!(word(|a| a.add_imm(X9, X10, 16)), [0x91004149]); // add x9, x10, #16
        assert_eq!(word(|a| a.sub_imm(SP, SP, 32)), [0xd10083ff]); // sub sp, sp, #32
        assert_eq!(word(|a| a.add_imm(SP, SP, 32)), [0x910083ff]); // add sp, sp, #32
        assert_eq!(word(|a| a.lsr_imm(X9, X10, 48)), [0xd370fd49]); // lsr x9, x10, #48
        assert_eq!(word(|a| a.lsl_imm(X9, X10, 1)), [0xd37ff949]); // lsl x9, x10, #1
        assert_eq!(word(|a| a.mvn32(X9, X10)), [0x2a2a03e9]); // mvn w9, w10
        assert_eq!(word(|a| a.msub32(X9, X10, X11, X(12))), [0x1b0bb149]); // msub w9, w10, w11, w12
        assert_eq!(word(|a| a.smull(X9, X10, X11)), [0x9b2b7d49]); // smull x9, w10, w11
        assert_eq!(word(|a| a.sxtw(X9, X10)), [0x93407d49]); // sxtw x9, w10
        assert_eq!(word(|a| a.cmp_sxtw(X9, X9)), [0xeb29c13f]); // cmp x9, w9, sxtw
    }

    #[test]
    fn control_flow_and_stack() {
        assert_eq!(word(|a| a.blr(X(16))), [0xd63f0200]); // blr x16
        assert_eq!(word(|a| a.br(X(3))), [0xd61f0060]); // br x3
        assert_eq!(word(Asm::ret), [0xd65f03c0]); // ret
        assert_eq!(word(|a| a.stp_pre(FP, LR, SP, -48)), [0xa9bd7bfd]); // stp x29, x30, [sp, #-48]!
        assert_eq!(word(|a| a.stp(X(19), X(20), SP, 16)), [0xa90153f3]); // stp x19, x20, [sp, #16]
        assert_eq!(word(|a| a.stp(X(21), X(22), SP, 32)), [0xa9025bf5]); // stp x21, x22, [sp, #32]
        assert_eq!(word(|a| a.ldp(X(19), X(20), SP, 16)), [0xa94153f3]); // ldp x19, x20, [sp, #16]
        assert_eq!(word(|a| a.ldp_post(FP, LR, SP, 48)), [0xa8c37bfd]); // ldp x29, x30, [sp], #48
        assert_eq!(word(Asm::bti_c), [0xd503245f]); // bti c
        assert_eq!(word(Asm::bti_j), [0xd503249f]); // bti j
        assert_eq!(word(Asm::paciasp), [0xd503233f]); // paciasp
        assert_eq!(word(Asm::autiasp), [0xd50323bf]); // autiasp
        // Branch encodings with zero displacement, then resolved ones.
        let mut asm = Asm::new();
        let here = asm.buf.label();
        asm.buf.bind(here);
        asm.b_cond(Cond::Eq, here); // b.eq #0
        asm.b_cond(Cond::Hs, here); // b.hs #-4
        asm.b(here); // b #-8
        asm.cbz(X9, here, true); // cbz x9, #-12
        asm.cbnz(X9, here, false); // cbnz w9, #-16
        let words: Vec<u32> = asm
            .buf
            .finish()
            .unwrap()
            .chunks(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(
            words,
            [0x54000000, 0x54ffffe2, 0x17fffffe, 0xb4ffffa9, 0x35ffff89]
        );
    }

    #[test]
    fn floating_point() {
        assert_eq!(word(|a| a.fmov_dx(D(0), X9)), [0x9e670120]); // fmov d0, x9
        assert_eq!(word(|a| a.fmov_xd(X9, D(0))), [0x9e660009]); // fmov x9, d0
        assert_eq!(word(|a| a.fmov_dd(D(0), D(1))), [0x1e604020]); // fmov d0, d1
        assert_eq!(word(|a| a.fop(FOp::Add, D(0), D(1), D(2))), [0x1e622820]); // fadd d0, d1, d2
        assert_eq!(word(|a| a.fop(FOp::Sub, D(0), D(1), D(2))), [0x1e623820]); // fsub d0, d1, d2
        assert_eq!(word(|a| a.fop(FOp::Mul, D(0), D(1), D(2))), [0x1e620820]); // fmul d0, d1, d2
        assert_eq!(word(|a| a.fop(FOp::Div, D(0), D(1), D(2))), [0x1e621820]); // fdiv d0, d1, d2
        assert_eq!(word(|a| a.fsqrt(D(0), D(1))), [0x1e61c020]); // fsqrt d0, d1
        assert_eq!(word(|a| a.fneg(D(0), D(1))), [0x1e614020]); // fneg d0, d1
        assert_eq!(word(|a| a.fcmp(D(0), D(1))), [0x1e612000]); // fcmp d0, d1
        assert_eq!(word(|a| a.fcvtzs(X9, D(0))), [0x9e780009]); // fcvtzs x9, d0
        assert_eq!(word(|a| a.scvtf(D(0), X9, false)), [0x1e620120]); // scvtf d0, w9
        assert_eq!(word(|a| a.scvtf(D(0), X9, true)), [0x9e620120]); // scvtf d0, x9
        assert_eq!(word(|a| a.ucvtf32(D(0), X9)), [0x1e630120]); // ucvtf d0, w9
    }
}
