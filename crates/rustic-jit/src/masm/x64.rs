//! [`Masm`] for x86-64, System V (Linux, Android, macOS) and Microsoft
//! x64 (Windows) calling conventions.
//!
//! Pinned: `rbx` frame, `r12` scratch, `r13` hook environment, `r14` the
//! Number limit. Internal temporaries: `r11`, `r15`, `xmm5`. Allocatable:
//! `rax rcx rdx r8 r9 r10 rsi rdi` and `xmm0..xmm4` (all volatile under
//! both conventions, except `rsi`/`rdi` on Windows, which the prologue
//! saves).

use super::{F, FCond, FOp, G, ICond, IOp, Masm, Src};
use crate::asm::x64::{Alu, Asm, Cc, Gpr, Sd, Shift, Xmm, reg::*};
use crate::asm::{AsmError, Label};
use crate::value::{CANONICAL_NAN, FIRST_TAG};

const GPRS: [Gpr; 8] = [RAX, RCX, RDX, R8, R9, R10, RSI, RDI];
const FPRS: [Xmm; 5] = [Xmm(0), Xmm(1), Xmm(2), Xmm(3), Xmm(4)];
const FRAME: Gpr = RBX;
const SCRATCH: Gpr = R12;
const ENV: Gpr = R13;
const LIMIT: Gpr = R14;
const T0: Gpr = R11;
const T1: Gpr = R15;
const FT: Xmm = Xmm(5);

/// The x86-64 macro assembler.
#[derive(Debug)]
pub struct X64Masm {
    asm: Asm,
    win64: bool,
    epilogue: Option<Label>,
}

fn g(r: G) -> Gpr {
    GPRS[usize::from(r.0)]
}

fn f(r: F) -> Xmm {
    FPRS[usize::from(r.0)]
}

fn slot_disp(slot: u16) -> i32 {
    i32::from(slot) * 8
}

fn scratch_disp(index: u32) -> i32 {
    // Scratch layouts are bounded far below 2^28 slots by the compiler.
    i32::try_from(index).unwrap_or(i32::MAX / 8) * 8
}

impl X64Masm {
    /// A new assembler; `win64` selects the Microsoft x64 convention.
    pub fn new(win64: bool) -> Self {
        Self {
            asm: Asm::new(),
            win64,
            epilogue: None,
        }
    }

    fn cc(cond: ICond) -> Cc {
        match cond {
            ICond::Eq => Cc::E,
            ICond::Ne => Cc::Ne,
            ICond::Lo => Cc::B,
            ICond::Hs => Cc::Ae,
            ICond::Lt => Cc::L,
            ICond::Ge => Cc::Ge,
            ICond::Le => Cc::Le,
            ICond::Gt => Cc::G,
        }
    }

    fn arg_regs(&self) -> [Gpr; 4] {
        if self.win64 {
            [RCX, RDX, R8, R9]
        } else {
            [RDI, RSI, RDX, RCX]
        }
    }
}

impl Masm for X64Masm {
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
        let [frame, scratch, env, target] = self.arg_regs();
        let a = &mut self.asm;
        a.push(RBP);
        a.mov_rr(RBP, RSP);
        for r in [RBX, R12, R13, R14, R15] {
            a.push(r);
        }
        if self.win64 {
            a.push(RSI);
            a.push(RDI);
            // 32 bytes of shadow space for hook calls, plus alignment.
            a.alu_ri(Alu::Sub, RSP, 40, true);
        } else {
            a.alu_ri(Alu::Sub, RSP, 8, true);
        }
        a.mov_rr(FRAME, frame);
        a.mov_rr(SCRATCH, scratch);
        a.mov_rr(ENV, env);
        a.mov_ri(LIMIT, FIRST_TAG);
        a.jmp_r(target);
        let epilogue = a.buf.label();
        a.buf.bind(epilogue);
        if self.win64 {
            a.alu_ri(Alu::Add, RSP, 40, true);
            a.pop(RDI);
            a.pop(RSI);
        } else {
            a.alu_ri(Alu::Add, RSP, 8, true);
        }
        for r in [R15, R14, R13, R12, RBX] {
            a.pop(r);
        }
        a.pop(RBP);
        a.ret();
        self.epilogue = Some(epilogue);
    }

    fn entry(&mut self) {}

    fn load_slot(&mut self, r: G, slot: u16) {
        self.asm.load(g(r), FRAME, slot_disp(slot));
    }

    fn store_slot(&mut self, slot: u16, r: G) {
        self.asm.store(FRAME, slot_disp(slot), g(r));
    }

    fn load_scratch(&mut self, r: G, index: u32) {
        self.asm.load(g(r), SCRATCH, scratch_disp(index));
    }

    fn store_scratch(&mut self, index: u32, r: G) {
        self.asm.store(SCRATCH, scratch_disp(index), g(r));
    }

    fn or_scratch(&mut self, index: u32, bits: u8) {
        self.asm
            .alu_mi8(Alu::Or, SCRATCH, scratch_disp(index), bits as i8);
    }

    fn dec_scratch_branch_zero(&mut self, index: u32, label: Label) {
        self.asm.alu_mi8(Alu::Sub, SCRATCH, scratch_disp(index), 1);
        self.asm.jcc(Cc::E, label);
    }

    fn mov_imm(&mut self, r: G, value: u64) {
        self.asm.mov_ri(g(r), value);
    }

    fn mov(&mut self, dst: G, src: G) {
        if dst != src {
            self.asm.mov_rr(g(dst), g(src));
        }
    }

    fn fmov(&mut self, dst: F, src: F) {
        if dst != src {
            self.asm.sd(Sd::Mov, f(dst), f(src));
        }
    }

    fn br_cmp(&mut self, a: G, b: G, cond: ICond, label: Label) {
        self.asm.alu_rr(Alu::Cmp, g(a), g(b), true);
        self.asm.jcc(Self::cc(cond), label);
    }

    fn br_cmp_imm(&mut self, a: G, value: u64, cond: ICond, label: Label) {
        if let Ok(small) = i32::try_from(value as i64) {
            self.asm.alu_ri(Alu::Cmp, g(a), small, true);
        } else {
            self.asm.mov_ri(T0, value);
            self.asm.alu_rr(Alu::Cmp, g(a), T0, true);
        }
        self.asm.jcc(Self::cc(cond), label);
    }

    fn br_cmp32(&mut self, a: G, b: G, cond: ICond, label: Label) {
        self.asm.alu_rr(Alu::Cmp, g(a), g(b), false);
        self.asm.jcc(Self::cc(cond), label);
    }

    fn br_not_number(&mut self, r: G, label: Label) {
        self.asm.alu_rr(Alu::Cmp, g(r), LIMIT, true);
        self.asm.jcc(Cc::Ae, label);
    }

    fn br_number(&mut self, r: G, label: Label) {
        self.asm.alu_rr(Alu::Cmp, g(r), LIMIT, true);
        self.asm.jcc(Cc::B, label);
    }

    fn br_tag(&mut self, r: G, tag: u16, label: Label) {
        self.asm.mov_rr(T0, g(r));
        self.asm.shift_ri(Shift::Shr, T0, 48, true);
        self.asm.alu_ri(Alu::Cmp, T0, i32::from(tag), true);
        self.asm.jcc(Cc::E, label);
    }

    fn br_zero_number(&mut self, r: G, label: Label) {
        self.asm.mov_rr(T0, g(r));
        self.asm.shift_ri(Shift::Shl, T0, 1, true);
        self.asm.jcc(Cc::E, label);
    }

    fn jump(&mut self, label: Label) {
        self.asm.jmp(label);
    }

    fn xor_imm(&mut self, r: G, value: u64) {
        self.asm.mov_ri(T0, value);
        self.asm.alu_rr(Alu::Xor, g(r), T0, true);
    }

    fn op32(&mut self, op: IOp, dst: G, a: G, b: G) {
        let alu = match op {
            IOp::Add => Some(Alu::Add),
            IOp::Sub => Some(Alu::Sub),
            IOp::And => Some(Alu::And),
            IOp::Or => Some(Alu::Or),
            IOp::Xor => Some(Alu::Xor),
            _ => None,
        };
        if let Some(alu) = alu {
            self.asm.mov_rr32(T0, g(a));
            self.asm.alu_rr(alu, T0, g(b), false);
            self.asm.mov_rr32(g(dst), T0);
            return;
        }
        if op == IOp::Mul {
            self.asm.mov_rr32(T0, g(a));
            self.asm.imul32(T0, g(b));
            self.asm.mov_rr32(g(dst), T0);
            return;
        }
        let shift = match op {
            IOp::Shl => Shift::Shl,
            IOp::Sar => Shift::Sar,
            _ => Shift::Shr,
        };
        // The count must be in cl: park rcx in r15 unless it is the count.
        self.asm.mov_rr32(T0, g(a));
        let saved = g(b) != RCX;
        if saved {
            self.asm.mov_rr(T1, RCX);
            self.asm.mov_rr32(RCX, g(b));
        }
        self.asm.shift_cl(shift, T0, false);
        if saved {
            self.asm.mov_rr(RCX, T1);
        }
        self.asm.mov_rr32(g(dst), T0);
    }

    fn op32_checked(&mut self, op: IOp, dst: G, a: G, b: G, overflow: Label) {
        self.asm.mov_rr32(T0, g(a));
        match op {
            IOp::Add => self.asm.alu_rr(Alu::Add, T0, g(b), false),
            IOp::Sub => self.asm.alu_rr(Alu::Sub, T0, g(b), false),
            _ => self.asm.imul32(T0, g(b)),
        }
        self.asm.jcc(Cc::O, overflow);
        self.asm.mov_rr32(g(dst), T0);
    }

    fn not32(&mut self, dst: G, a: G) {
        self.asm.mov_rr32(T0, g(a));
        self.asm.not32(T0);
        self.asm.mov_rr32(g(dst), T0);
    }

    fn rem32(&mut self, dst: G, a: G, b: G) {
        self.asm.mov_rr32(T0, g(b));
        self.asm.mov_rr32(RAX, g(a));
        self.asm.cdq_idiv32(T0);
        self.asm.mov_rr32(g(dst), RDX);
    }

    fn to_f(&mut self, x: F, r: G) {
        self.asm.movq_xr(f(x), g(r));
    }

    fn f_to_bits(&mut self, r: G, x: F) {
        self.asm.movq_rx(g(r), f(x));
    }

    fn f_to_value(&mut self, r: G, x: F) {
        let done = self.asm.buf.label();
        self.asm.movq_rx(g(r), f(x));
        self.asm.ucomisd(f(x), f(x));
        self.asm.jcc(Cc::Np, done);
        self.asm.mov_ri(g(r), CANONICAL_NAN);
        self.asm.buf.bind(done);
    }

    fn fop(&mut self, op: FOp, dst: F, a: F, b: F) {
        let sd = match op {
            FOp::Add => Sd::Add,
            FOp::Sub => Sd::Sub,
            FOp::Mul => Sd::Mul,
            FOp::Div => Sd::Div,
        };
        if dst == a {
            self.asm.sd(sd, f(dst), f(b));
        } else if dst == b {
            self.asm.sd(Sd::Mov, FT, f(a));
            self.asm.sd(sd, FT, f(b));
            self.asm.sd(Sd::Mov, f(dst), FT);
        } else {
            self.asm.sd(Sd::Mov, f(dst), f(a));
            self.asm.sd(sd, f(dst), f(b));
        }
    }

    fn br_fcmp(&mut self, a: F, b: F, cond: FCond, label: Label) {
        let (x, y, cc) = match cond {
            FCond::Gt => (a, b, Cc::A),
            FCond::Ge => (a, b, Cc::Ae),
            FCond::Lt => (b, a, Cc::A),
            FCond::Le => (b, a, Cc::Ae),
            FCond::NotGt => (a, b, Cc::Be),
            FCond::NotGe => (a, b, Cc::B),
            FCond::NotLt => (b, a, Cc::Be),
            FCond::NotLe => (b, a, Cc::B),
            FCond::Eq => {
                let skip = self.asm.buf.label();
                self.asm.ucomisd(f(a), f(b));
                self.asm.jcc(Cc::P, skip);
                self.asm.jcc(Cc::E, label);
                self.asm.buf.bind(skip);
                return;
            }
            FCond::Ne => {
                self.asm.ucomisd(f(a), f(b));
                self.asm.jcc(Cc::P, label);
                self.asm.jcc(Cc::Ne, label);
                return;
            }
        };
        self.asm.ucomisd(f(x), f(y));
        self.asm.jcc(cc, label);
    }

    fn trunc_or(&mut self, r: G, x: F, fail: Label) {
        self.asm.cvttsd2si(g(r), f(x));
        // `r - 1` overflows exactly for i64::MIN, the "indefinite" result.
        self.asm.alu_ri(Alu::Cmp, g(r), 1, true);
        self.asm.jcc(Cc::O, fail);
    }

    fn exact_i32_or(&mut self, r: G, x: F, fail: Label) {
        self.asm.cvttsd2si(g(r), f(x));
        self.asm.cvtsi2sd(FT, g(r), true);
        self.asm.ucomisd(FT, f(x));
        self.asm.jcc(Cc::P, fail);
        self.asm.jcc(Cc::Ne, fail);
        self.asm.movsxd(T0, g(r));
        self.asm.alu_rr(Alu::Cmp, T0, g(r), true);
        self.asm.jcc(Cc::Ne, fail);
    }

    fn i32_to_f(&mut self, x: F, r: G) {
        self.asm.cvtsi2sd(f(x), g(r), false);
    }

    fn u32_to_f(&mut self, x: F, r: G) {
        self.asm.mov_rr32(T0, g(r));
        self.asm.cvtsi2sd(f(x), T0, true);
    }

    fn call_hook(&mut self, index: u16, args: [Src; 3]) {
        let regs = self.arg_regs();
        for (arg, &reg) in args.iter().zip(&regs[1..]) {
            match *arg {
                Src::Slot(slot) => self.asm.load(reg, FRAME, slot_disp(slot)),
                Src::Imm(value) => self.asm.mov_ri(reg, value),
                Src::Scratch(index) => self.asm.load(reg, SCRATCH, scratch_disp(index)),
            }
        }
        self.asm.mov_ri(T0, u64::from(index));
        self.asm.store(ENV, rustic_jit_mem::HOOK_ENV_SELECTOR, T0);
        self.asm.mov_rr(regs[0], ENV);
        self.asm.call_m(ENV, rustic_jit_mem::HOOK_ENV_TRAMPOLINE);
    }

    fn exit(&mut self, pc: u32) {
        self.asm.mov_ri(RAX, u64::from(pc));
        let epilogue = self.epilogue.expect("prologue emitted first");
        self.asm.jmp(epilogue);
    }

    fn finish(self) -> Result<Vec<u8>, AsmError> {
        self.asm.buf.finish()
    }
}
