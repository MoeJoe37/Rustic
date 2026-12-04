//! [`Masm`] for AArch64 under AAPCS64 (Linux, Android, macOS, Windows).
//!
//! Pinned (callee-saved, so they survive hook calls): `x19` frame, `x20`
//! scratch, `x21` hook environment, `x22` the Number limit. Internal
//! temporaries: `x16`, `x17` (the intra-procedure-call registers, which
//! no veneer touches here) and `d31`. Allocatable: `x0..x7` and
//! `d0..d4`, all caller-saved. `x18` (the platform register on Apple and
//! Windows) is never used.
//!
//! The prologue is a `bti c` landing pad and signs the link register
//! (`paciasp`); every entry is a `bti j` landing pad for the prologue's
//! `br`. Both are hint-space instructions, no-ops on cores without BTI or
//! pointer authentication.

use super::{F, FCond, FOp, G, ICond, IOp, Masm, Src};
use crate::asm::arm64::{Asm, Cond, D, FOp as AFOp, FP, LR, Op3, SP, X};
use crate::asm::{AsmError, Label};
use crate::value::{CANONICAL_NAN, FIRST_TAG};

const GPRS: [X; 8] = [X(0), X(1), X(2), X(3), X(4), X(5), X(6), X(7)];
const FPRS: [D; 5] = [D(0), D(1), D(2), D(3), D(4)];
const FRAME: X = X(19);
const SCRATCH: X = X(20);
const ENV: X = X(21);
const LIMIT: X = X(22);
const T0: X = X(16);
const T1: X = X(17);
const FT: D = D(31);

/// The AArch64 macro assembler.
#[derive(Debug, Default)]
pub struct Arm64Masm {
    asm: Asm,
    epilogue: Option<Label>,
}

fn g(r: G) -> X {
    GPRS[usize::from(r.0)]
}

fn f(r: F) -> D {
    FPRS[usize::from(r.0)]
}

impl Arm64Masm {
    /// A new assembler.
    pub fn new() -> Self {
        Self::default()
    }

    fn cond(cond: ICond) -> Cond {
        match cond {
            ICond::Eq => Cond::Eq,
            ICond::Ne => Cond::Ne,
            ICond::Lo => Cond::Lo,
            ICond::Hs => Cond::Hs,
            ICond::Lt => Cond::Lt,
            ICond::Ge => Cond::Ge,
            ICond::Le => Cond::Le,
            ICond::Gt => Cond::Gt,
        }
    }

    /// `rt = [base + 8 * index]`, through `T1` when the offset does not
    /// fit the scaled 12-bit immediate.
    fn load_at(&mut self, rt: X, base: X, index: u32) {
        let offset = u64::from(index) * 8;
        if offset < 32768 {
            self.asm.ldr(rt, base, offset as u32);
        } else {
            self.asm.mov_imm(T1, offset);
            self.asm.ldr_rr(rt, base, T1);
        }
    }

    /// `[base + 8 * index] = rt`.
    fn store_at(&mut self, base: X, index: u32, rt: X) {
        let offset = u64::from(index) * 8;
        if offset < 32768 {
            self.asm.str(rt, base, offset as u32);
        } else {
            self.asm.mov_imm(T1, offset);
            self.asm.str_rr(rt, base, T1);
        }
    }
}

impl Masm for Arm64Masm {
    fn gprs(&self) -> u8 {
        GPRS.len() as u8
    }

    fn fprs(&self) -> u8 {
        FPRS.len() as u8
    }

    fn label(&mut self) -> Label {
        self.asm.buf.label()
    }

    fn bind(&mut self, label: Label) {
        self.asm.buf.bind(label);
    }

    fn offset(&self) -> u32 {
        self.asm.buf.offset()
    }

    fn prologue(&mut self) {
        let a = &mut self.asm;
        a.bti_c();
        a.paciasp();
        a.stp_pre(FP, LR, SP, -48);
        a.add_imm(FP, SP, 0);
        a.stp(FRAME, SCRATCH, SP, 16);
        a.stp(ENV, LIMIT, SP, 32);
        a.mov(FRAME, X(0));
        a.mov(SCRATCH, X(1));
        a.mov(ENV, X(2));
        a.mov_imm(LIMIT, FIRST_TAG);
        a.br(X(3));
        let epilogue = a.buf.label();
        a.buf.bind(epilogue);
        a.ldp(FRAME, SCRATCH, SP, 16);
        a.ldp(ENV, LIMIT, SP, 32);
        a.ldp_post(FP, LR, SP, 48);
        a.autiasp();
        a.ret();
        self.epilogue = Some(epilogue);
    }

    fn entry(&mut self) {
        self.asm.bti_j();
    }

    fn load_slot(&mut self, r: G, slot: u16) {
        self.load_at(g(r), FRAME, u32::from(slot));
    }

    fn store_slot(&mut self, slot: u16, r: G) {
        self.store_at(FRAME, u32::from(slot), g(r));
    }

    fn load_scratch(&mut self, r: G, index: u32) {
        self.load_at(g(r), SCRATCH, index);
    }

    fn store_scratch(&mut self, index: u32, r: G) {
        self.store_at(SCRATCH, index, g(r));
    }

    fn or_scratch(&mut self, index: u32, bits: u8) {
        self.load_at(T0, SCRATCH, index);
        self.asm.mov_imm(T1, u64::from(bits));
        self.asm.op3(Op3::Orr, T0, T0, T1, true);
        self.store_at(SCRATCH, index, T0);
    }

    fn dec_scratch_branch_zero(&mut self, index: u32, label: Label) {
        self.load_at(T0, SCRATCH, index);
        self.asm.sub_imm(T0, T0, 1);
        self.store_at(SCRATCH, index, T0);
        self.asm.cbz(T0, label, true);
    }

    fn mov_imm(&mut self, r: G, value: u64) {
        self.asm.mov_imm(g(r), value);
    }

    fn mov(&mut self, dst: G, src: G) {
        if dst != src {
            self.asm.mov(g(dst), g(src));
        }
    }

    fn fmov(&mut self, dst: F, src: F) {
        if dst != src {
            self.asm.fmov_dd(f(dst), f(src));
        }
    }

    fn br_cmp(&mut self, a: G, b: G, cond: ICond, label: Label) {
        self.asm.cmp(g(a), g(b), true);
        self.asm.b_cond(Self::cond(cond), label);
    }

    fn br_cmp_imm(&mut self, a: G, value: u64, cond: ICond, label: Label) {
        if value < 4096 {
            self.asm.cmp_imm(g(a), value as u16, true);
        } else {
            self.asm.mov_imm(T0, value);
            self.asm.cmp(g(a), T0, true);
        }
        self.asm.b_cond(Self::cond(cond), label);
    }

    fn br_cmp32(&mut self, a: G, b: G, cond: ICond, label: Label) {
        self.asm.cmp(g(a), g(b), false);
        self.asm.b_cond(Self::cond(cond), label);
    }

    fn br_not_number(&mut self, r: G, label: Label) {
        self.asm.cmp(g(r), LIMIT, true);
        self.asm.b_cond(Cond::Hs, label);
    }

    fn br_number(&mut self, r: G, label: Label) {
        self.asm.cmp(g(r), LIMIT, true);
        self.asm.b_cond(Cond::Lo, label);
    }

    fn br_tag(&mut self, r: G, tag: u16, label: Label) {
        self.asm.lsr_imm(T0, g(r), 48);
        self.asm.mov_imm(T1, u64::from(tag));
        self.asm.cmp(T0, T1, true);
        self.asm.b_cond(Cond::Eq, label);
    }

    fn br_zero_number(&mut self, r: G, label: Label) {
        self.asm.lsl_imm(T0, g(r), 1);
        self.asm.cbz(T0, label, true);
    }

    fn jump(&mut self, label: Label) {
        self.asm.b(label);
    }

    fn xor_imm(&mut self, r: G, value: u64) {
        self.asm.mov_imm(T0, value);
        self.asm.op3(Op3::Eor, g(r), g(r), T0, true);
    }

    fn op32(&mut self, op: IOp, dst: G, a: G, b: G) {
        let op3 = match op {
            IOp::Add => Op3::Add,
            IOp::Sub => Op3::Sub,
            IOp::And => Op3::And,
            IOp::Or => Op3::Orr,
            IOp::Xor => Op3::Eor,
            IOp::Shl => Op3::Lsl,
            IOp::Sar => Op3::Asr,
            IOp::Shr => Op3::Lsr,
            IOp::Mul => {
                self.asm.smull(T0, g(a), g(b));
                self.asm.mov32(g(dst), T0);
                return;
            }
        };
        // The 32-bit register shifts take the count modulo 32, as
        // JavaScript does.
        self.asm.op3(op3, g(dst), g(a), g(b), false);
    }

    fn op32_checked(&mut self, op: IOp, dst: G, a: G, b: G, overflow: Label) {
        match op {
            IOp::Add | IOp::Sub => {
                let op3 = if op == IOp::Add { Op3::Adds } else { Op3::Subs };
                self.asm.op3(op3, T0, g(a), g(b), false);
                self.asm.b_cond(Cond::Vs, overflow);
            }
            _ => {
                self.asm.smull(T0, g(a), g(b));
                self.asm.cmp_sxtw(T0, T0);
                self.asm.b_cond(Cond::Ne, overflow);
            }
        }
        self.asm.mov32(g(dst), T0);
    }

    fn not32(&mut self, dst: G, a: G) {
        self.asm.mvn32(g(dst), g(a));
    }

    fn rem32(&mut self, dst: G, a: G, b: G) {
        self.asm.op3(Op3::Sdiv, T0, g(a), g(b), false);
        self.asm.msub32(g(dst), T0, g(b), g(a));
    }

    fn to_f(&mut self, x: F, r: G) {
        self.asm.fmov_dx(f(x), g(r));
    }

    fn f_to_bits(&mut self, r: G, x: F) {
        self.asm.fmov_xd(g(r), f(x));
    }

    fn f_to_value(&mut self, r: G, x: F) {
        let done = self.asm.buf.label();
        self.asm.fmov_xd(g(r), f(x));
        self.asm.fcmp(f(x), f(x));
        self.asm.b_cond(Cond::Vc, done);
        self.asm.mov_imm(g(r), CANONICAL_NAN);
        self.asm.buf.bind(done);
    }

    fn fop(&mut self, op: FOp, dst: F, a: F, b: F) {
        let op = match op {
            FOp::Add => AFOp::Add,
            FOp::Sub => AFOp::Sub,
            FOp::Mul => AFOp::Mul,
            FOp::Div => AFOp::Div,
        };
        self.asm.fop(op, f(dst), f(a), f(b));
    }

    fn br_fcmp(&mut self, a: F, b: F, cond: FCond, label: Label) {
        // After `fcmp`, unordered sets NZCV to 0011; these conditions are
        // false (plain) or true (`Not*`, `Ne`) for it.
        let cc = match cond {
            FCond::Lt => Cond::Mi,
            FCond::Le => Cond::Ls,
            FCond::Gt => Cond::Gt,
            FCond::Ge => Cond::Ge,
            FCond::Eq => Cond::Eq,
            FCond::Ne => Cond::Ne,
            FCond::NotLt => Cond::Pl,
            FCond::NotLe => Cond::Hi,
            FCond::NotGt => Cond::Le,
            FCond::NotGe => Cond::Lt,
        };
        self.asm.fcmp(f(a), f(b));
        self.asm.b_cond(cc, label);
    }

    fn trunc_or(&mut self, r: G, x: F, fail: Label) {
        // `fcvtzs` saturates (NaN gives 0, which is ToInt32(NaN)): a
        // saturated result is i64::MIN or i64::MAX, where `x - 1` or
        // `x + 1` overflows.
        self.asm.fcvtzs(g(r), f(x));
        self.asm.cmp_imm(g(r), 1, true);
        self.asm.b_cond(Cond::Vs, fail);
        self.asm.cmn_imm(g(r), 1);
        self.asm.b_cond(Cond::Vs, fail);
    }

    fn exact_i32_or(&mut self, r: G, x: F, fail: Label) {
        self.asm.fcvtzs(T0, f(x));
        self.asm.scvtf(FT, T0, true);
        self.asm.fcmp(FT, f(x));
        self.asm.b_cond(Cond::Ne, fail);
        self.asm.cmp_sxtw(T0, T0);
        self.asm.b_cond(Cond::Ne, fail);
        self.asm.mov(g(r), T0);
    }

    fn i32_to_f(&mut self, x: F, r: G) {
        self.asm.scvtf(f(x), g(r), false);
    }

    fn u32_to_f(&mut self, x: F, r: G) {
        self.asm.ucvtf32(f(x), g(r));
    }

    fn call_hook(&mut self, index: u16, args: [Src; 3]) {
        for (i, arg) in args.iter().enumerate() {
            let reg = X(i as u8 + 1);
            match *arg {
                Src::Slot(slot) => self.load_at(reg, FRAME, u32::from(slot)),
                Src::Imm(value) => self.asm.mov_imm(reg, value),
                Src::Scratch(index) => self.load_at(reg, SCRATCH, index),
            }
        }
        self.asm.mov(X(0), ENV);
        self.asm.mov_imm(T0, u64::from(index));
        self.asm
            .str(T0, ENV, rustic_jit_mem::HOOK_ENV_SELECTOR as u32);
        self.asm
            .ldr(T0, ENV, rustic_jit_mem::HOOK_ENV_TRAMPOLINE as u32);
        self.asm.blr(T0);
    }

    fn exit(&mut self, pc: u32) {
        self.asm.mov_imm(X(0), u64::from(pc));
        let epilogue = self.epilogue.expect("prologue emitted first");
        self.asm.b(epilogue);
    }

    fn finish(self) -> Result<Vec<u8>, AsmError> {
        self.asm.buf.finish()
    }
}
