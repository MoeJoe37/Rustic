//! An x86-64 encoder for the forms the code generators use (Intel SDM
//! volume 2 encodings). Registers are numbered as in the ModRM field, with
//! bit 3 in a REX prefix.

use super::{Buffer, FixupKind, Label};

/// A general-purpose register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gpr(pub u8);

/// An SSE register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xmm(pub u8);

#[allow(missing_docs, reason = "register names")]
pub mod reg {
    use super::Gpr;
    pub const RAX: Gpr = Gpr(0);
    pub const RCX: Gpr = Gpr(1);
    pub const RDX: Gpr = Gpr(2);
    pub const RBX: Gpr = Gpr(3);
    pub const RSP: Gpr = Gpr(4);
    pub const RBP: Gpr = Gpr(5);
    pub const RSI: Gpr = Gpr(6);
    pub const RDI: Gpr = Gpr(7);
    pub const R8: Gpr = Gpr(8);
    pub const R9: Gpr = Gpr(9);
    pub const R10: Gpr = Gpr(10);
    pub const R11: Gpr = Gpr(11);
    pub const R12: Gpr = Gpr(12);
    pub const R13: Gpr = Gpr(13);
    pub const R14: Gpr = Gpr(14);
    pub const R15: Gpr = Gpr(15);
}

/// A condition code (the low nibble of `Jcc`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Cc {
    /// Overflow.
    O = 0,
    /// Below (unsigned <, carry).
    B = 2,
    /// Above or equal (unsigned >=).
    Ae = 3,
    /// Equal (zero).
    E = 4,
    /// Not equal.
    Ne = 5,
    /// Below or equal (unsigned).
    Be = 6,
    /// Above (unsigned).
    A = 7,
    /// Sign.
    S = 8,
    /// Parity (an unordered float comparison).
    P = 10,
    /// No parity.
    Np = 11,
    /// Less (signed).
    L = 12,
    /// Greater or equal (signed).
    Ge = 13,
    /// Less or equal (signed).
    Le = 14,
    /// Greater (signed).
    G = 15,
}

/// Two-operand integer instructions `op r/m, r` (opcode) and their
/// `81 /ext` immediate forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alu {
    /// `add`
    Add,
    /// `or`
    Or,
    /// `and`
    And,
    /// `sub`
    Sub,
    /// `xor`
    Xor,
    /// `cmp`
    Cmp,
}

impl Alu {
    fn opcode(self) -> u8 {
        match self {
            Alu::Add => 0x01,
            Alu::Or => 0x09,
            Alu::And => 0x21,
            Alu::Sub => 0x29,
            Alu::Xor => 0x31,
            Alu::Cmp => 0x39,
        }
    }

    fn ext(self) -> u8 {
        match self {
            Alu::Add => 0,
            Alu::Or => 1,
            Alu::And => 4,
            Alu::Sub => 5,
            Alu::Xor => 6,
            Alu::Cmp => 7,
        }
    }
}

/// Shifts (`D3 /ext` by `cl`, `C1 /ext ib` by an immediate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    /// `shl`
    Shl = 4,
    /// `shr` (logical)
    Shr = 5,
    /// `sar` (arithmetic)
    Sar = 7,
}

/// Scalar double operations (`F2 0F op`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sd {
    /// `addsd`
    Add = 0x58,
    /// `mulsd`
    Mul = 0x59,
    /// `subsd`
    Sub = 0x5C,
    /// `divsd`
    Div = 0x5E,
    /// `sqrtsd`
    Sqrt = 0x51,
    /// `movsd` register to register
    Mov = 0x10,
}

/// The assembler.
#[derive(Debug, Default)]
pub struct Asm {
    /// The code and its labels.
    pub buf: Buffer,
}

impl Asm {
    /// An empty assembler.
    pub fn new() -> Self {
        Self::default()
    }

    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8) {
        let rex = 0x40 | (u8::from(w) << 3) | ((r >> 3) << 2) | ((x >> 3) << 1) | (b >> 3);
        if rex != 0x40 {
            self.buf.byte(rex);
        }
    }

    fn modrm_rr(&mut self, reg: u8, rm: u8) {
        self.buf.byte(0xC0 | ((reg & 7) << 3) | (rm & 7));
    }

    /// ModRM (and SIB and displacement) for `[base + disp]`.
    fn modrm_mem(&mut self, reg: u8, base: Gpr, disp: i32) {
        let base_low = base.0 & 7;
        let (mode, size) = if disp == 0 && base_low != 5 {
            (0, 0)
        } else if i8::try_from(disp).is_ok() {
            (1, 1)
        } else {
            (2, 4)
        };
        self.buf.byte((mode << 6) | ((reg & 7) << 3) | base_low);
        if base_low == 4 {
            self.buf.byte(0x24);
        }
        match size {
            1 => self.buf.byte(disp.to_le_bytes()[0]),
            4 => self.buf.bytes(&disp.to_le_bytes()),
            _ => {}
        }
    }

    /// `mov dst, src` (64-bit).
    pub fn mov_rr(&mut self, dst: Gpr, src: Gpr) {
        self.rex(true, src.0, 0, dst.0);
        self.buf.byte(0x89);
        self.modrm_rr(src.0, dst.0);
    }

    /// `mov dst32, src32` (zero-extends).
    pub fn mov_rr32(&mut self, dst: Gpr, src: Gpr) {
        self.rex(false, src.0, 0, dst.0);
        self.buf.byte(0x89);
        self.modrm_rr(src.0, dst.0);
    }

    /// `mov dst, qword [base + disp]`.
    pub fn load(&mut self, dst: Gpr, base: Gpr, disp: i32) {
        self.rex(true, dst.0, 0, base.0);
        self.buf.byte(0x8B);
        self.modrm_mem(dst.0, base, disp);
    }

    /// `mov qword [base + disp], src`.
    pub fn store(&mut self, base: Gpr, disp: i32, src: Gpr) {
        self.rex(true, src.0, 0, base.0);
        self.buf.byte(0x89);
        self.modrm_mem(src.0, base, disp);
    }

    /// Load a 64-bit constant with the shortest form.
    pub fn mov_ri(&mut self, dst: Gpr, imm: u64) {
        if let Ok(imm) = u32::try_from(imm) {
            self.rex(false, 0, 0, dst.0);
            self.buf.byte(0xB8 + (dst.0 & 7));
            self.buf.u32(imm);
        } else if let Ok(imm) = i32::try_from(imm as i64) {
            self.rex(true, 0, 0, dst.0);
            self.buf.byte(0xC7);
            self.modrm_rr(0, dst.0);
            self.buf.bytes(&imm.to_le_bytes());
        } else {
            self.rex(true, 0, 0, dst.0);
            self.buf.byte(0xB8 + (dst.0 & 7));
            self.buf.bytes(&imm.to_le_bytes());
        }
    }

    /// `op dst, src` on 64 (`wide`) or 32 bits.
    pub fn alu_rr(&mut self, op: Alu, dst: Gpr, src: Gpr, wide: bool) {
        self.rex(wide, src.0, 0, dst.0);
        self.buf.byte(op.opcode());
        self.modrm_rr(src.0, dst.0);
    }

    /// `op dst, imm` (sign-extended immediate) on 64 or 32 bits.
    pub fn alu_ri(&mut self, op: Alu, dst: Gpr, imm: i32, wide: bool) {
        self.rex(wide, 0, 0, dst.0);
        if let Ok(imm) = i8::try_from(imm) {
            self.buf.byte(0x83);
            self.modrm_rr(op.ext(), dst.0);
            self.buf.byte(imm.to_le_bytes()[0]);
        } else {
            self.buf.byte(0x81);
            self.modrm_rr(op.ext(), dst.0);
            self.buf.bytes(&imm.to_le_bytes());
        }
    }

    /// `op qword [base + disp], imm8`.
    pub fn alu_mi8(&mut self, op: Alu, base: Gpr, disp: i32, imm: i8) {
        self.rex(true, 0, 0, base.0);
        self.buf.byte(0x83);
        self.modrm_mem(op.ext(), base, disp);
        self.buf.byte(imm.to_le_bytes()[0]);
    }

    /// `test a, b` (64-bit).
    pub fn test_rr(&mut self, a: Gpr, b: Gpr) {
        self.rex(true, b.0, 0, a.0);
        self.buf.byte(0x85);
        self.modrm_rr(b.0, a.0);
    }

    /// `imul dst, src` (32-bit, sets OF on overflow).
    pub fn imul32(&mut self, dst: Gpr, src: Gpr) {
        self.rex(false, dst.0, 0, src.0);
        self.buf.bytes(&[0x0F, 0xAF]);
        self.modrm_rr(dst.0, src.0);
    }

    /// `shift r, cl` on 64 or 32 bits.
    pub fn shift_cl(&mut self, op: Shift, r: Gpr, wide: bool) {
        self.rex(wide, 0, 0, r.0);
        self.buf.byte(0xD3);
        self.modrm_rr(op as u8, r.0);
    }

    /// `shift r, imm` on 64 or 32 bits.
    pub fn shift_ri(&mut self, op: Shift, r: Gpr, imm: u8, wide: bool) {
        self.rex(wide, 0, 0, r.0);
        self.buf.byte(0xC1);
        self.modrm_rr(op as u8, r.0);
        self.buf.byte(imm);
    }

    /// `movsxd dst, src32`.
    pub fn movsxd(&mut self, dst: Gpr, src: Gpr) {
        self.rex(true, dst.0, 0, src.0);
        self.buf.byte(0x63);
        self.modrm_rr(dst.0, src.0);
    }

    /// `not r32`.
    pub fn not32(&mut self, r: Gpr) {
        self.rex(false, 0, 0, r.0);
        self.buf.byte(0xF7);
        self.modrm_rr(2, r.0);
    }

    /// `cdq` then `idiv r32`: `eax = edx:eax / r`, `edx = remainder`.
    pub fn cdq_idiv32(&mut self, r: Gpr) {
        self.buf.byte(0x99);
        self.rex(false, 0, 0, r.0);
        self.buf.byte(0xF7);
        self.modrm_rr(7, r.0);
    }

    /// `push r`.
    pub fn push(&mut self, r: Gpr) {
        self.rex(false, 0, 0, r.0);
        self.buf.byte(0x50 + (r.0 & 7));
    }

    /// `pop r`.
    pub fn pop(&mut self, r: Gpr) {
        self.rex(false, 0, 0, r.0);
        self.buf.byte(0x58 + (r.0 & 7));
    }

    /// `ret`.
    pub fn ret(&mut self) {
        self.buf.byte(0xC3);
    }

    /// `jmp r`.
    pub fn jmp_r(&mut self, r: Gpr) {
        self.rex(false, 0, 0, r.0);
        self.buf.byte(0xFF);
        self.modrm_rr(4, r.0);
    }

    /// `call qword [base + disp]`.
    pub fn call_m(&mut self, base: Gpr, disp: i32) {
        self.rex(false, 0, 0, base.0);
        self.buf.byte(0xFF);
        self.modrm_mem(2, base, disp);
    }

    /// `jmp label`.
    pub fn jmp(&mut self, label: Label) {
        self.buf.byte(0xE9);
        self.buf.fixup(label, FixupKind::Rel32);
        self.buf.u32(0);
    }

    /// `jcc label`.
    pub fn jcc(&mut self, cc: Cc, label: Label) {
        self.buf.bytes(&[0x0F, 0x80 + cc as u8]);
        self.buf.fixup(label, FixupKind::Rel32);
        self.buf.u32(0);
    }

    fn sse(&mut self, prefix: u8, wide: bool, op: u8, reg: u8, rm: u8) {
        self.buf.byte(prefix);
        self.rex(wide, reg, 0, rm);
        self.buf.bytes(&[0x0F, op]);
        self.modrm_rr(reg, rm);
    }

    /// `movq x, r`.
    pub fn movq_xr(&mut self, x: Xmm, r: Gpr) {
        self.sse(0x66, true, 0x6E, x.0, r.0);
    }

    /// `movq r, x`.
    pub fn movq_rx(&mut self, r: Gpr, x: Xmm) {
        self.sse(0x66, true, 0x7E, x.0, r.0);
    }

    /// `op dst, src` on scalar doubles.
    pub fn sd(&mut self, op: Sd, dst: Xmm, src: Xmm) {
        self.sse(0xF2, false, op as u8, dst.0, src.0);
    }

    /// `ucomisd a, b`.
    pub fn ucomisd(&mut self, a: Xmm, b: Xmm) {
        self.sse(0x66, false, 0x2E, a.0, b.0);
    }

    /// `cvttsd2si r64, x` (truncating; `i64::MIN` when out of range).
    pub fn cvttsd2si(&mut self, r: Gpr, x: Xmm) {
        self.sse(0xF2, true, 0x2C, r.0, x.0);
    }

    /// `cvtsi2sd x, r` from a 64-bit (`wide`) or 32-bit signed integer.
    pub fn cvtsi2sd(&mut self, x: Xmm, r: Gpr, wide: bool) {
        self.sse(0xF2, wide, 0x2A, x.0, r.0);
    }
}

#[cfg(test)]
mod tests {
    use super::reg::*;
    use super::*;

    fn bytes(f: impl FnOnce(&mut Asm)) -> Vec<u8> {
        let mut asm = Asm::new();
        f(&mut asm);
        asm.buf.raw().to_vec()
    }

    // Every expectation below is `llvm-mc --triple=x86_64 --show-encoding`
    // output for the instruction in the comment.
    #[test]
    fn moves_and_memory() {
        assert_eq!(bytes(|a| a.mov_rr(RBX, RDI)), [0x48, 0x89, 0xfb]); // mov rbx, rdi
        assert_eq!(bytes(|a| a.mov_rr(R12, RSI)), [0x49, 0x89, 0xf4]); // mov r12, rsi
        assert_eq!(bytes(|a| a.mov_rr(RCX, R8)), [0x4c, 0x89, 0xc1]); // mov rcx, r8
        assert_eq!(bytes(|a| a.mov_rr32(RAX, RAX)), [0x89, 0xc0]); // mov eax, eax
        assert_eq!(bytes(|a| a.load(RAX, RBX, 0)), [0x48, 0x8b, 0x03]); // mov rax, [rbx]
        assert_eq!(bytes(|a| a.load(RAX, RBX, 8)), [0x48, 0x8b, 0x43, 0x08]); // mov rax, [rbx+8]
        assert_eq!(
            bytes(|a| a.load(R10, RBX, 0x400)),
            [0x4c, 0x8b, 0x93, 0x00, 0x04, 0x00, 0x00]
        ); // mov r10, [rbx+0x400]
        assert_eq!(
            bytes(|a| a.load(RCX, R12, 16)),
            [0x49, 0x8b, 0x4c, 0x24, 0x10]
        ); // mov rcx, [r12+16]
        assert_eq!(bytes(|a| a.load(RAX, R13, 0)), [0x49, 0x8b, 0x45, 0x00]); // mov rax, [r13]
        assert_eq!(bytes(|a| a.store(RBX, 24, RDX)), [0x48, 0x89, 0x53, 0x18]); // mov [rbx+24], rdx
        assert_eq!(bytes(|a| a.store(R13, 8, R11)), [0x4d, 0x89, 0x5d, 0x08]); // mov [r13+8], r11
        assert_eq!(bytes(|a| a.mov_ri(RAX, 7)), [0xb8, 0x07, 0x00, 0x00, 0x00]); // mov eax, 7
        assert_eq!(
            bytes(|a| a.mov_ri(R9, 7)),
            [0x41, 0xb9, 0x07, 0x00, 0x00, 0x00]
        ); // mov r9d, 7
        assert_eq!(
            bytes(|a| a.mov_ri(RAX, u64::MAX)),
            [0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff]
        ); // mov rax, -1
        assert_eq!(
            bytes(|a| a.mov_ri(R14, 0xFFF9_0000_0000_0000)),
            [0x49, 0xbe, 0, 0, 0, 0, 0, 0, 0xf9, 0xff]
        ); // movabs r14, 0xfff9000000000000
    }

    #[test]
    fn integer_operations() {
        assert_eq!(
            bytes(|a| a.alu_rr(Alu::Cmp, RAX, R14, true)),
            [0x4c, 0x39, 0xf0]
        ); // cmp rax, r14
        assert_eq!(bytes(|a| a.alu_rr(Alu::Add, RAX, RCX, false)), [0x01, 0xc8]); // add eax, ecx
        assert_eq!(
            bytes(|a| a.alu_rr(Alu::Xor, R8, R9, false)),
            [0x45, 0x31, 0xc8]
        ); // xor r8d, r9d
        assert_eq!(bytes(|a| a.alu_rr(Alu::And, RDX, RAX, false)), [0x21, 0xc2]); // and edx, eax
        assert_eq!(
            bytes(|a| a.alu_rr(Alu::Or, RAX, RDX, true)),
            [0x48, 0x09, 0xd0]
        ); // or rax, rdx
        assert_eq!(
            bytes(|a| a.alu_rr(Alu::Sub, RSP, RAX, true)),
            [0x48, 0x29, 0xc4]
        ); // sub rsp, rax
        assert_eq!(
            bytes(|a| a.alu_ri(Alu::Sub, RSP, 8, true)),
            [0x48, 0x83, 0xec, 0x08]
        ); // sub rsp, 8
        assert_eq!(
            bytes(|a| a.alu_ri(Alu::Cmp, RAX, 1000, false)),
            [0x81, 0xf8, 0xe8, 0x03, 0x00, 0x00]
        ); // cmp eax, 1000 (the `81 /7` form; llvm-mc picks `3D`, and disassembles this)
        assert_eq!(
            bytes(|a| a.alu_ri(Alu::Add, R10, -1, false)),
            [0x41, 0x83, 0xc2, 0xff]
        ); // add r10d, -1
        assert_eq!(
            bytes(|a| a.alu_mi8(Alu::Or, R12, 40, 1)),
            [0x49, 0x83, 0x4c, 0x24, 0x28, 0x01]
        ); // or qword ptr [r12+40], 1
        assert_eq!(
            bytes(|a| a.alu_mi8(Alu::Sub, R12, 0, 1)),
            [0x49, 0x83, 0x2c, 0x24, 0x01]
        ); // sub qword ptr [r12], 1
        assert_eq!(bytes(|a| a.test_rr(RAX, RAX)), [0x48, 0x85, 0xc0]); // test rax, rax
        assert_eq!(bytes(|a| a.imul32(RAX, RCX)), [0x0f, 0xaf, 0xc1]); // imul eax, ecx
        assert_eq!(bytes(|a| a.imul32(R8, R9)), [0x45, 0x0f, 0xaf, 0xc1]); // imul r8d, r9d
        assert_eq!(bytes(|a| a.shift_cl(Shift::Shl, RAX, false)), [0xd3, 0xe0]); // shl eax, cl
        assert_eq!(bytes(|a| a.shift_cl(Shift::Sar, RDX, false)), [0xd3, 0xfa]); // sar edx, cl
        assert_eq!(
            bytes(|a| a.shift_cl(Shift::Shr, R8, false)),
            [0x41, 0xd3, 0xe8]
        ); // shr r8d, cl
        assert_eq!(
            bytes(|a| a.shift_ri(Shift::Shr, RAX, 48, true)),
            [0x48, 0xc1, 0xe8, 0x30]
        ); // shr rax, 48
        assert_eq!(
            bytes(|a| a.shift_ri(Shift::Shl, RCX, 1, true)),
            [0x48, 0xc1, 0xe1, 0x01]
        ); // shl rcx, 1 (`C1 /4`; llvm-mc picks `D1`, and disassembles this)
        assert_eq!(bytes(|a| a.not32(RAX)), [0xf7, 0xd0]); // not eax
        assert_eq!(bytes(|a| a.movsxd(R11, RAX)), [0x4c, 0x63, 0xd8]); // movsxd r11, eax
        assert_eq!(bytes(|a| a.movsxd(RAX, RCX)), [0x48, 0x63, 0xc1]); // movsxd rax, ecx
        assert_eq!(bytes(|a| a.cdq_idiv32(RCX)), [0x99, 0xf7, 0xf9]); // cdq; idiv ecx
        assert_eq!(bytes(|a| a.cdq_idiv32(R9)), [0x99, 0x41, 0xf7, 0xf9]); // cdq; idiv r9d
    }

    #[test]
    fn control_flow_and_stack() {
        assert_eq!(bytes(|a| a.push(RBX)), [0x53]); // push rbx
        assert_eq!(bytes(|a| a.push(R15)), [0x41, 0x57]); // push r15
        assert_eq!(bytes(|a| a.pop(R12)), [0x41, 0x5c]); // pop r12
        assert_eq!(bytes(|a| a.pop(RBP)), [0x5d]); // pop rbp
        assert_eq!(bytes(Asm::ret), [0xc3]); // ret
        assert_eq!(bytes(|a| a.jmp_r(RCX)), [0xff, 0xe1]); // jmp rcx
        assert_eq!(bytes(|a| a.jmp_r(R9)), [0x41, 0xff, 0xe1]); // jmp r9
        assert_eq!(bytes(|a| a.call_m(R13, 0)), [0x41, 0xff, 0x55, 0x00]); // call [r13]
        assert_eq!(bytes(|a| a.call_m(RDI, 0)), [0xff, 0x17]); // call [rdi]
        // Branches: a forward jcc and a backward jmp.
        let mut asm = Asm::new();
        let top = asm.buf.label();
        let out = asm.buf.label();
        asm.buf.bind(top);
        asm.jcc(Cc::Ae, out); // 6 bytes
        asm.jmp(top); // 5 bytes
        asm.buf.bind(out);
        assert_eq!(
            asm.buf.finish().unwrap(),
            [0x0f, 0x83, 0x05, 0, 0, 0, 0xe9, 0xf5, 0xff, 0xff, 0xff]
        );
    }

    #[test]
    fn sse_operations() {
        assert_eq!(
            bytes(|a| a.movq_xr(Xmm(0), RAX)),
            [0x66, 0x48, 0x0f, 0x6e, 0xc0]
        ); // movq xmm0, rax
        assert_eq!(
            bytes(|a| a.movq_xr(Xmm(1), R10)),
            [0x66, 0x49, 0x0f, 0x6e, 0xca]
        ); // movq xmm1, r10
        assert_eq!(
            bytes(|a| a.movq_rx(RCX, Xmm(0))),
            [0x66, 0x48, 0x0f, 0x7e, 0xc1]
        ); // movq rcx, xmm0
        assert_eq!(
            bytes(|a| a.movq_rx(R11, Xmm(9))),
            [0x66, 0x4d, 0x0f, 0x7e, 0xcb]
        ); // movq r11, xmm9
        assert_eq!(
            bytes(|a| a.sd(Sd::Add, Xmm(0), Xmm(1))),
            [0xf2, 0x0f, 0x58, 0xc1]
        ); // addsd
        assert_eq!(
            bytes(|a| a.sd(Sd::Sub, Xmm(2), Xmm(3))),
            [0xf2, 0x0f, 0x5c, 0xd3]
        ); // subsd xmm2, xmm3
        assert_eq!(
            bytes(|a| a.sd(Sd::Mul, Xmm(0), Xmm(8))),
            [0xf2, 0x41, 0x0f, 0x59, 0xc0]
        ); // mulsd xmm0, xmm8
        assert_eq!(
            bytes(|a| a.sd(Sd::Div, Xmm(9), Xmm(1))),
            [0xf2, 0x44, 0x0f, 0x5e, 0xc9]
        ); // divsd xmm9, xmm1
        assert_eq!(
            bytes(|a| a.sd(Sd::Mov, Xmm(1), Xmm(0))),
            [0xf2, 0x0f, 0x10, 0xc8]
        ); // movsd xmm1, xmm0
        assert_eq!(
            bytes(|a| a.sd(Sd::Sqrt, Xmm(0), Xmm(0))),
            [0xf2, 0x0f, 0x51, 0xc0]
        ); // sqrtsd xmm0, xmm0
        assert_eq!(
            bytes(|a| a.ucomisd(Xmm(1), Xmm(0))),
            [0x66, 0x0f, 0x2e, 0xc8]
        ); // ucomisd xmm1, xmm0
        assert_eq!(
            bytes(|a| a.cvttsd2si(RAX, Xmm(0))),
            [0xf2, 0x48, 0x0f, 0x2c, 0xc0]
        ); // cvttsd2si rax, xmm0
        assert_eq!(
            bytes(|a| a.cvttsd2si(R9, Xmm(10))),
            [0xf2, 0x4d, 0x0f, 0x2c, 0xca]
        ); // cvttsd2si r9, xmm10
        assert_eq!(
            bytes(|a| a.cvtsi2sd(Xmm(0), RAX, false)),
            [0xf2, 0x0f, 0x2a, 0xc0]
        ); // cvtsi2sd xmm0, eax
        assert_eq!(
            bytes(|a| a.cvtsi2sd(Xmm(1), RCX, true)),
            [0xf2, 0x48, 0x0f, 0x2a, 0xc9]
        ); // cvtsi2sd xmm1, rcx
    }
}
