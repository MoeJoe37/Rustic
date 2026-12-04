//! The baseline tier (PERF-03): one machine-code template per bytecode op.
//!
//! Every op reads its operands from the frame copy and writes its result
//! back at once, so the frame is exactly the interpreter's at every op
//! boundary: the code can leave at any op and enter at any entry pc
//! without any state translation. Number operands take inline fast paths;
//! everything else calls the engine's hooks. Each op with a fast path
//! records in `scratch[1 + pc]` which paths ran ([`FEEDBACK_NUMBER`],
//! [`FEEDBACK_OTHER`]), and each call records its callee (or
//! [`FEEDBACK_MEGAMORPHIC`]): the optimizing tier's type feedback.

use crate::asm::Label;
use crate::masm::{F, FCond, FOp, G, ICond, IOp, Masm, Src};
use crate::value::{self, FALSE, NULL, TRUE, UNDEFINED, UNINITIALIZED};
use crate::{
    BinOp, CompileError, Compiled, FEEDBACK_MEGAMORPHIC, FEEDBACK_NUMBER, FEEDBACK_OTHER, Function,
    HOOK_BINARY, HOOK_FAILED, HOOK_TRUTHY, HOOK_UNARY, Insn, Operand, SCRATCH_BUDGET, Tier, UnOp,
};

/// Largest function the baseline tier compiles, in ops.
pub const MAX_OPS: usize = 50_000;

/// The scratch slots a function's baseline code uses: the loop budget
/// and one feedback slot per op.
pub fn scratch_slots(function: &Function) -> usize {
    1 + function.insns.len()
}

/// The feedback slot of op `pc`.
pub fn feedback_slot(pc: usize) -> usize {
    1 + pc
}

/// Every pc where code for `function` can be entered.
pub fn entry_pcs(function: &Function) -> Vec<u32> {
    let len = function.insns.len() as u32;
    let mut pcs = vec![0];
    for (pc, insn) in function.insns.iter().enumerate() {
        if let Insn::Loop { target } = *insn {
            pcs.push(target);
        }
        if insn.exits() {
            pcs.push(pc as u32 + 1);
        }
    }
    pcs.extend(function.extra_entries.iter().copied());
    pcs.retain(|&pc| pc < len);
    pcs.sort_unstable();
    pcs.dedup();
    pcs
}

/// Compile `function` for the host.
pub fn compile(function: &Function) -> Result<Compiled, CompileError> {
    check(function)?;
    let frame_slots = usize::from(function.registers);
    let scratch = scratch_slots(function);
    crate::assemble(Tier::Baseline, frame_slots, scratch, |m| emit(m, function))
}

/// Reject what the tier cannot compile: too large, or operands outside
/// the frame (the code contract's bound on every memory access).
pub(crate) fn check(function: &Function) -> Result<(), CompileError> {
    let len = function.insns.len();
    if len == 0 || len > MAX_OPS {
        return Err(CompileError::Unsupported("function size"));
    }
    let regs = function.registers;
    let reg_ok = |r: u16| r < regs;
    for insn in &function.insns {
        let ok = match *insn {
            Insn::Int { dst, .. } | Insn::Const { dst, .. } | Insn::Undefined { dst } => {
                reg_ok(dst)
            }
            Insn::Move { dst, src } | Insn::Unary { dst, src, .. } => reg_ok(dst) && reg_ok(src),
            Insn::Binary { dst, a, b, .. } => reg_ok(dst) && reg_ok(a) && operand_ok(b, regs),
            Insn::JumpUnless { a, b, .. } => reg_ok(a) && operand_ok(b, regs),
            Insn::JumpIfTrue { cond: r, .. }
            | Insn::JumpIfFalse { cond: r, .. }
            | Insn::JumpIfNullish { src: r, .. }
            | Insn::JumpIfNotUndefined { src: r, .. }
            | Insn::JumpIfInt { a: r, .. }
            | Insn::CheckTdz { src: r }
            | Insn::Return { src: r } => reg_ok(r),
            Insn::JumpIfStrictEq { a, b, .. } => reg_ok(a) && reg_ok(b),
            Insn::Hook { dst, args, .. } => {
                dst.is_none_or(reg_ok)
                    && args.iter().all(|a| match *a {
                        crate::Arg::Reg(r) => reg_ok(r),
                        crate::Arg::Imm(_) => true,
                    })
            }
            Insn::Call {
                callee,
                dst,
                args,
                argc,
            } => {
                reg_ok(callee)
                    && reg_ok(dst)
                    && u32::from(args) + u32::from(argc) <= u32::from(regs)
            }
            Insn::Jump { .. } | Insn::Loop { .. } | Insn::Exit => true,
        };
        let target_ok = insn.target().is_none_or(|t| (t as usize) < len);
        if !ok || !target_ok {
            return Err(CompileError::Unsupported("operand out of range"));
        }
    }
    Ok(())
}

fn operand_ok(b: Operand, regs: u16) -> bool {
    match b {
        Operand::Reg(r) => r < regs,
        Operand::Int(_) => true,
    }
}

pub(crate) const G0: G = G(0);
pub(crate) const G1: G = G(1);
pub(crate) const G2: G = G(2);
const G3: G = G(3);
const G4: G = G(4);
const G5: G = G(5);
pub(crate) const F0: F = F(0);
pub(crate) const F1: F = F(1);

/// The bits of a small integer as a Number.
pub(crate) fn int_bits(value: i32) -> u64 {
    value::number(f64::from(value))
}

fn src_of(b: Operand) -> Src {
    match b {
        Operand::Reg(r) => Src::Slot(r),
        Operand::Int(v) => Src::Imm(int_bits(v)),
    }
}

/// The per-op templates. The optimizing tier reuses them, with
/// `record` off, for the ops it does not specialize.
pub(crate) struct Emitter<'a> {
    pub(crate) m: &'a mut dyn Masm,
    pub(crate) labels: Vec<Label>,
    /// Whether to write type feedback (the baseline tier does; the
    /// optimizing tier's feedback is frozen).
    pub(crate) record: bool,
}

impl Emitter<'_> {
    fn load_operand(&mut self, g: G, b: Operand) {
        match b {
            Operand::Reg(r) => self.m.load_slot(g, r),
            Operand::Int(v) => self.m.mov_imm(g, int_bits(v)),
        }
    }

    /// After a hook call: leave with `pc + 1` if it threw.
    pub(crate) fn check_hook(&mut self, pc: u32) {
        let ok = self.m.label();
        self.m.br_cmp_imm(G0, HOOK_FAILED, ICond::Ne, ok);
        self.m.exit(pc + 1);
        self.m.bind(ok);
    }

    fn feedback(&mut self, pc: usize, bits: u64) {
        if !self.record {
            return;
        }
        self.m.or_scratch(feedback_slot(pc) as u32, bits as u8);
    }

    /// Branch to `truthy` or `falsy` on ToBoolean of register `slot`.
    pub(crate) fn branch_truthy(&mut self, slot: u16, truthy: Label, falsy: Label) {
        let not_number = self.m.label();
        self.m.load_slot(G1, slot);
        self.m.br_cmp_imm(G1, TRUE, ICond::Eq, truthy);
        self.m.br_cmp_imm(G1, FALSE, ICond::Eq, falsy);
        self.m.br_not_number(G1, not_number);
        // A Number is falsy when it is ±0 or NaN.
        self.m.br_zero_number(G1, falsy);
        self.m.to_f(F0, G1);
        self.m.br_fcmp(F0, F0, FCond::Ne, falsy);
        self.m.jump(truthy);
        self.m.bind(not_number);
        self.m.br_cmp_imm(G1, UNDEFINED, ICond::Eq, falsy);
        self.m.br_cmp_imm(G1, NULL, ICond::Eq, falsy);
        self.m
            .call_hook(HOOK_TRUTHY, [Src::Slot(slot), Src::Imm(0), Src::Imm(0)]);
        self.m.br_cmp_imm(G0, TRUE, ICond::Eq, truthy);
        self.m.jump(falsy);
    }

    pub(crate) fn binary(&mut self, pc: usize, op: BinOp, dst: u16, a: u16, b: Operand) {
        let slow = self.m.label();
        let done = self.m.label();
        self.m.load_slot(G1, a);
        self.load_operand(G2, b);
        self.m.br_not_number(G1, slow);
        if matches!(b, Operand::Reg(_)) {
            self.m.br_not_number(G2, slow);
        }
        let mut fast = true;
        if let Some(fop) = op.float_op() {
            self.m.to_f(F0, G1);
            self.m.to_f(F1, G2);
            self.m.fop(fop, F0, F0, F1);
            self.m.f_to_value(G0, F0);
        } else if let Some(iop) = op.int_op() {
            self.m.to_f(F0, G1);
            self.m.trunc_or(G3, F0, slow);
            self.m.to_f(F1, G2);
            self.m.trunc_or(G4, F1, slow);
            self.m.op32(iop, G5, G3, G4);
            if iop == IOp::Shr {
                self.m.u32_to_f(F0, G5);
            } else {
                self.m.i32_to_f(F0, G5);
            }
            self.m.f_to_bits(G0, F0);
        } else if let Some(cond) = op.number_condition() {
            let holds = self.m.label();
            self.m.to_f(F0, G1);
            self.m.to_f(F1, G2);
            self.m.mov_imm(G0, TRUE);
            self.m.br_fcmp(F0, F1, cond, holds);
            self.m.mov_imm(G0, FALSE);
            self.m.bind(holds);
        } else if op == BinOp::Rem {
            // Non-negative int32 dividend (not -0) and positive int32
            // divisor: the remainder is an integer of the dividend's sign.
            self.m
                .br_cmp_imm(G1, 0x8000_0000_0000_0000, ICond::Hs, slow);
            self.m.to_f(F0, G1);
            self.m.exact_i32_or(G3, F0, slow);
            self.m.to_f(F1, G2);
            self.m.exact_i32_or(G4, F1, slow);
            self.m.br_cmp_imm(G4, 0, ICond::Le, slow);
            self.m.rem32(G5, G3, G4);
            self.m.i32_to_f(F0, G5);
            self.m.f_to_bits(G0, F0);
        } else {
            fast = false;
            self.m.jump(slow);
        }
        if fast {
            self.m.store_slot(dst, G0);
            self.feedback(pc, FEEDBACK_NUMBER);
            self.m.jump(done);
        }
        self.m.bind(slow);
        self.feedback(pc, FEEDBACK_OTHER);
        self.m
            .call_hook(HOOK_BINARY, [Src::Imm(op as u64), Src::Slot(a), src_of(b)]);
        self.check_hook(pc as u32);
        self.m.store_slot(dst, G0);
        self.m.bind(done);
    }

    pub(crate) fn unary(&mut self, pc: usize, op: UnOp, dst: u16, src: u16) {
        let slow = self.m.label();
        let done = self.m.label();
        if op == UnOp::Not {
            let truthy = self.m.label();
            let falsy = self.m.label();
            self.branch_truthy(src, truthy, falsy);
            self.m.bind(truthy);
            self.m.mov_imm(G0, FALSE);
            self.m.jump(done);
            self.m.bind(falsy);
            self.m.mov_imm(G0, TRUE);
            self.m.bind(done);
            self.m.store_slot(dst, G0);
            return;
        }
        self.m.load_slot(G1, src);
        self.m.br_not_number(G1, slow);
        match op {
            UnOp::Neg => {
                self.m.xor_imm(G1, 0x8000_0000_0000_0000);
                self.m.to_f(F0, G1);
                self.m.f_to_value(G0, F0);
            }
            UnOp::Plus | UnOp::ToNumeric => self.m.mov(G0, G1),
            UnOp::Inc | UnOp::Dec => {
                self.m.to_f(F0, G1);
                self.m.mov_imm(G2, 1f64.to_bits());
                self.m.to_f(F1, G2);
                let fop = if op == UnOp::Inc { FOp::Add } else { FOp::Sub };
                self.m.fop(fop, F0, F0, F1);
                self.m.f_to_value(G0, F0);
            }
            UnOp::BitNot => {
                self.m.to_f(F0, G1);
                self.m.trunc_or(G3, F0, slow);
                self.m.not32(G5, G3);
                self.m.i32_to_f(F0, G5);
                self.m.f_to_bits(G0, F0);
            }
            UnOp::Not => unreachable!("handled above"),
        }
        self.m.store_slot(dst, G0);
        self.feedback(pc, FEEDBACK_NUMBER);
        self.m.jump(done);
        self.m.bind(slow);
        self.feedback(pc, FEEDBACK_OTHER);
        self.m.call_hook(
            HOOK_UNARY,
            [Src::Imm(op as u64), Src::Slot(src), Src::Imm(0)],
        );
        self.check_hook(pc as u32);
        self.m.store_slot(dst, G0);
        self.m.bind(done);
    }

    pub(crate) fn jump_unless(&mut self, pc: usize, op: BinOp, a: u16, b: Operand, target: Label) {
        let slow = self.m.label();
        let next = self.m.label();
        self.m.load_slot(G1, a);
        self.load_operand(G2, b);
        if let Some(cond) = op.number_condition() {
            self.m.br_not_number(G1, slow);
            if matches!(b, Operand::Reg(_)) {
                self.m.br_not_number(G2, slow);
            }
            self.m.to_f(F0, G1);
            self.m.to_f(F1, G2);
            self.feedback(pc, FEEDBACK_NUMBER);
            self.m.br_fcmp(F0, F1, cond.negate(), target);
            self.m.jump(next);
        }
        self.m.bind(slow);
        self.feedback(pc, FEEDBACK_OTHER);
        self.m
            .call_hook(HOOK_BINARY, [Src::Imm(op as u64), Src::Slot(a), src_of(b)]);
        self.check_hook(pc as u32);
        self.m.br_cmp_imm(G0, TRUE, ICond::Ne, target);
        self.m.bind(next);
    }

    fn insn(&mut self, pc: usize, insn: Insn) {
        let pc32 = pc as u32;
        match insn {
            Insn::Int { dst, value } => {
                self.m.mov_imm(G0, int_bits(value));
                self.m.store_slot(dst, G0);
            }
            Insn::Const { dst, bits } => {
                self.m.mov_imm(G0, bits);
                self.m.store_slot(dst, G0);
            }
            Insn::Undefined { dst } => {
                self.m.mov_imm(G0, UNDEFINED);
                self.m.store_slot(dst, G0);
            }
            Insn::Move { dst, src } => {
                self.m.load_slot(G0, src);
                self.m.store_slot(dst, G0);
            }
            Insn::Unary { op, dst, src } => self.unary(pc, op, dst, src),
            Insn::Binary { op, dst, a, b } => self.binary(pc, op, dst, a, b),
            Insn::Jump { target } => {
                let label = self.labels[target as usize];
                self.m.jump(label);
            }
            Insn::JumpIfTrue { cond, target } | Insn::JumpIfFalse { cond, target } => {
                let target_label = self.labels[target as usize];
                let next = self.m.label();
                if matches!(insn, Insn::JumpIfTrue { .. }) {
                    self.branch_truthy(cond, target_label, next);
                } else {
                    self.branch_truthy(cond, next, target_label);
                }
                self.m.bind(next);
            }
            Insn::JumpUnless { op, a, b, target } => {
                let label = self.labels[target as usize];
                self.jump_unless(pc, op, a, b, label);
            }
            Insn::JumpIfNullish { src, target } => {
                let label = self.labels[target as usize];
                self.m.load_slot(G1, src);
                self.m.br_cmp_imm(G1, UNDEFINED, ICond::Eq, label);
                self.m.br_cmp_imm(G1, NULL, ICond::Eq, label);
            }
            Insn::JumpIfNotUndefined { src, target } => {
                let label = self.labels[target as usize];
                self.m.load_slot(G1, src);
                self.m.br_cmp_imm(G1, UNDEFINED, ICond::Ne, label);
            }
            Insn::JumpIfInt { a, value, target } => {
                let label = self.labels[target as usize];
                let next = self.m.label();
                self.m.load_slot(G1, a);
                self.m.br_not_number(G1, next);
                self.m.to_f(F0, G1);
                self.m.mov_imm(G2, int_bits(value));
                self.m.to_f(F1, G2);
                self.m.br_fcmp(F0, F1, FCond::Eq, label);
                self.m.bind(next);
            }
            Insn::JumpIfStrictEq { a, b, target } => {
                let label = self.labels[target as usize];
                self.jump_unless(pc, BinOp::StrictNotEq, a, Operand::Reg(b), label);
            }
            Insn::Loop { target } => {
                let safepoint = self.m.label();
                let label = self.labels[target as usize];
                self.m
                    .dec_scratch_branch_zero(SCRATCH_BUDGET as u32, safepoint);
                self.m.jump(label);
                self.m.bind(safepoint);
                self.m.exit(pc32);
            }
            Insn::CheckTdz { src } => {
                let ok = self.m.label();
                self.m.load_slot(G1, src);
                self.m.br_cmp_imm(G1, UNINITIALIZED, ICond::Ne, ok);
                self.m.exit(pc32);
                self.m.bind(ok);
            }
            Insn::Hook { index, dst, args } => {
                let srcs = args.map(|a| match a {
                    crate::Arg::Reg(r) => Src::Slot(r),
                    crate::Arg::Imm(v) => Src::Imm(v),
                });
                self.m.call_hook(index, srcs);
                self.check_hook(pc32);
                if let Some(dst) = dst {
                    self.m.store_slot(dst, G0);
                }
            }
            Insn::Call { callee, .. } => {
                // Remember the callee: the first one seen, or "many".
                let slot = feedback_slot(pc) as u32;
                let record = self.m.label();
                let leave = self.m.label();
                self.m.load_slot(G1, callee);
                self.m.load_scratch(G2, slot);
                self.m.br_cmp_imm(G2, 0, ICond::Eq, record);
                self.m.br_cmp(G2, G1, ICond::Eq, leave);
                self.m.mov_imm(G1, FEEDBACK_MEGAMORPHIC);
                self.m.bind(record);
                self.m.store_scratch(slot, G1);
                self.m.bind(leave);
                self.m.exit(pc32);
            }
            Insn::Return { .. } | Insn::Exit => self.m.exit(pc32),
        }
    }
}

/// Generate the code (for any architecture); returns the entries.
pub(crate) fn emit(m: &mut dyn Masm, function: &Function) -> Result<Vec<(u32, u32)>, CompileError> {
    check(function)?;
    let entries = entry_pcs(function);
    m.prologue();
    let labels: Vec<Label> = (0..function.insns.len()).map(|_| m.label()).collect();
    let mut e = Emitter {
        m,
        labels,
        record: true,
    };
    let mut offsets = Vec::with_capacity(entries.len());
    let mut next_entry = entries.iter().peekable();
    for (pc, &insn) in function.insns.iter().enumerate() {
        let label = e.labels[pc];
        e.m.bind(label);
        if next_entry.peek() == Some(&&(pc as u32)) {
            next_entry.next();
            offsets.push((pc as u32, e.m.offset()));
            e.m.entry();
        }
        e.insn(pc, insn);
    }
    // Falling off the end: the interpreter reports it.
    e.m.exit(function.insns.len() as u32);
    Ok(offsets)
}
