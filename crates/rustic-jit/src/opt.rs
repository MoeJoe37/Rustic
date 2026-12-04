//! The optimizing tier (PERF-04): speculative, type-specialized code built
//! from the baseline tier's type feedback.
//!
//! **Speculation.** An arithmetic or comparison op whose baseline feedback
//! saw only Numbers ([`FEEDBACK_NUMBER`] and nothing else) is compiled for
//! Numbers only: a guard checks each operand not already known to be a
//! Number, and the op itself has no hook path.
//!
//! **Types.** A forward analysis over the control-flow graph tracks, for
//! every register, whether it is known to hold a Number or a Boolean
//! ([`Ty`]). Guards, integer constants and arithmetic on Numbers prove
//! Numbers; comparisons and `!` prove Booleans. Proven operands need no
//! check at all: no `br_not_number`, no ToBoolean hook, no TDZ check.
//!
//! **Guard hoisting.** At a loop header the analysis assumes the types the
//! loop body itself guards (and its back edges keep), so those guards move
//! from every iteration to the edges entering the loop: they run once per
//! loop entry instead of once per op per iteration.
//!
//! **Deoptimization.** Every guard that fails leaves the code before the
//! op (or the block) it protects, writing that pc to scratch slot
//! [`SCRATCH_DEOPT`]. Generated code writes every register it changes
//! straight back into the frame copy, so the frame is exactly the
//! interpreter's at that pc and the interpreter simply continues there:
//! no state is reconstructed. The engine counts deoptimizations and,
//! past a limit, throws the code away; the baseline code then runs again,
//! records the feedback that broke the speculation, and the function may
//! be optimized again later.
//!
//! **On-stack replacement.** Each entry pc (function start, loop headers,
//! the ops after calls and exits, exception handlers) has an entry stub
//! that checks the types the code assumes there, so the interpreter can
//! move a running frame into optimized code in the middle of a loop.
//!
//! **Unboxed Numbers.** Within a block, Number results stay in
//! floating-point registers (a small cache over the macro assembler's
//! spare registers) and later ops read them from there instead of
//! reloading and unboxing the frame slot.
//!
//! Inlining is not done (TD-296): calls still leave for the interpreter.

use std::collections::HashMap;

use crate::asm::Label;
use crate::baseline::{self, F0, F1, G0, G1, G2, int_bits};
use crate::masm::{F, FCond, FOp, G, ICond, Masm, Src};
use crate::value::{FALSE, NULL, TRUE, UNDEFINED};
use crate::{
    BinOp, CompileError, Compiled, FEEDBACK_NUMBER, Function, HOOK_UNARY, Insn, Operand, Reg,
    SCRATCH_BUDGET, Tier, UnOp,
};

/// Largest function the optimizing tier compiles, in ops (out-of-line
/// stubs must stay within AArch64 conditional-branch range).
pub const MAX_OPS: usize = 5_000;

/// Largest analysis state (blocks times registers) the tier accepts.
pub const MAX_STATE: usize = 4_000_000;

/// Scratch slot 1: the pc of the last deoptimization, or [`NO_DEOPT`].
pub const SCRATCH_DEOPT: usize = 1;

/// What [`SCRATCH_DEOPT`] holds when no guard failed.
pub const NO_DEOPT: u64 = u64::MAX;

/// Scratch slots optimized code uses: the loop budget and the
/// deoptimization pc.
pub const SCRATCH_SLOTS: usize = 2;

/// Rounds of the type analysis before it settles for what it has.
const MAX_ROUNDS: usize = 32;

/// The first floating-point register used to keep Numbers unboxed
/// (`F(0)` and `F(1)` are temporaries).
const FIRST_CACHED: u8 = 2;

/// What the code knows about a register's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    /// Anything.
    Unknown,
    /// A Number.
    Number,
    /// `true` or `false`.
    Boolean,
}

impl Ty {
    fn meet(self, other: Ty) -> Ty {
        if self == other { self } else { Ty::Unknown }
    }

    /// The type of a constant.
    pub fn of_bits(bits: u64) -> Ty {
        if crate::value::as_number(bits).is_some() {
            Ty::Number
        } else if bits == TRUE || bits == FALSE {
            Ty::Boolean
        } else {
            Ty::Unknown
        }
    }
}

/// Guards for a set of registers.
type Guards = Vec<(Reg, Ty)>;

fn ty(state: &[Ty], r: Reg) -> Ty {
    state[usize::from(r)]
}

fn operand_ty(state: &[Ty], b: Operand) -> Ty {
    match b {
        Operand::Reg(r) => ty(state, r),
        Operand::Int(_) => Ty::Number,
    }
}

fn operand_reg(b: Operand) -> Option<Reg> {
    match b {
        Operand::Reg(r) => Some(r),
        Operand::Int(_) => None,
    }
}

/// Whether the baseline code of op `pc` only ever took its Number path.
fn number_feedback(feedback: &[u64], pc: usize) -> bool {
    feedback.get(baseline::feedback_slot(pc)).copied() == Some(FEEDBACK_NUMBER)
}

/// The registers op `pc` speculates hold Numbers.
fn speculated(insn: &Insn, pc: usize, feedback: &[u64]) -> [Option<Reg>; 2] {
    if !number_feedback(feedback, pc) {
        return [None, None];
    }
    match *insn {
        Insn::Binary { a, b, .. } | Insn::JumpUnless { a, b, .. } => [Some(a), operand_reg(b)],
        Insn::Unary { op, src, .. } if op != UnOp::Not => [Some(src), None],
        _ => [None, None],
    }
}

/// The types after an op (on every path out of it that stays in the
/// code): its speculation guards passed, and its result written.
fn effect(insn: &Insn, spec: [Option<Reg>; 2], state: &mut [Ty]) {
    for r in spec.into_iter().flatten() {
        state[usize::from(r)] = Ty::Number;
    }
    match *insn {
        Insn::Int { dst, .. } => state[usize::from(dst)] = Ty::Number,
        Insn::Const { dst, bits } => state[usize::from(dst)] = Ty::of_bits(bits),
        Insn::Undefined { dst } => state[usize::from(dst)] = Ty::Unknown,
        Insn::Move { dst, src } => state[usize::from(dst)] = ty(state, src),
        Insn::Unary { op, dst, src } => {
            let t = if op == UnOp::Not {
                Ty::Boolean
            } else if ty(state, src) == Ty::Number {
                // `-`, `+`, `~`, ToNumeric, `++` and `--` of a Number.
                Ty::Number
            } else {
                Ty::Unknown
            };
            state[usize::from(dst)] = t;
        }
        Insn::Binary { op, dst, a, b } => {
            let numbers = ty(state, a) == Ty::Number && operand_ty(state, b) == Ty::Number;
            let t = if op.number_condition().is_some() {
                // Relational and equality operators always give Booleans.
                Ty::Boolean
            } else if numbers {
                Ty::Number
            } else {
                Ty::Unknown
            };
            state[usize::from(dst)] = t;
        }
        Insn::Hook { dst: Some(dst), .. } => state[usize::from(dst)] = Ty::Unknown,
        _ => {}
    }
}

/// The register an op writes.
fn destination(insn: &Insn) -> Option<Reg> {
    match *insn {
        Insn::Int { dst, .. }
        | Insn::Const { dst, .. }
        | Insn::Undefined { dst }
        | Insn::Move { dst, .. }
        | Insn::Unary { dst, .. }
        | Insn::Binary { dst, .. }
        | Insn::Call { dst, .. } => Some(dst),
        Insn::Hook { dst, .. } => dst,
        _ => None,
    }
}

/// Whether control can continue to the next op inside the code.
fn falls_through(insn: &Insn) -> bool {
    !matches!(insn, Insn::Jump { .. } | Insn::Loop { .. }) && !insn.exits()
}

/// How a block is reached from the end of another.
#[derive(Clone, Copy, Debug)]
enum Edge {
    /// A jump or fall-through: the types flow unchanged.
    Flow,
    /// The interpreter performed a call and re-enters: only its
    /// destination changed.
    Resume(Reg),
    /// The interpreter ran an op the code does not know and re-enters:
    /// nothing is known.
    Fresh,
}

/// The type analysis of one function.
#[derive(Clone, Debug)]
pub struct Analysis {
    /// Whether each pc starts a block.
    leader: Vec<bool>,
    /// The types assumed at the start of each block (`None` elsewhere).
    entry: Vec<Option<Vec<Ty>>>,
    /// Each op's speculated registers.
    spec: Vec<[Option<Reg>; 2]>,
    unknown: Vec<Ty>,
}

impl Analysis {
    /// The types the code assumes when it reaches `pc` (everything
    /// [`Ty::Unknown`] inside a block or where nothing reaches).
    pub fn types_at(&self, pc: usize) -> &[Ty] {
        self.entry
            .get(pc)
            .and_then(|t| t.as_deref())
            .unwrap_or(&self.unknown)
    }

    /// The registers op `pc` speculates hold Numbers.
    pub fn speculated(&self, pc: usize) -> [Option<Reg>; 2] {
        self.spec.get(pc).copied().unwrap_or([None, None])
    }

    /// Whether `pc` starts a block.
    pub fn is_leader(&self, pc: usize) -> bool {
        self.leader.get(pc).copied().unwrap_or(false)
    }
}

fn meet_into(acc: &mut Option<Vec<Ty>>, state: Vec<Ty>) {
    match acc.take() {
        None => *acc = Some(state),
        Some(mut have) => {
            for (a, b) in have.iter_mut().zip(&state) {
                *a = a.meet(*b);
            }
            *acc = Some(have);
        }
    }
}

/// Analyze `function` with the baseline code's scratch buffer as its
/// feedback.
pub fn analyze(function: &Function, feedback: &[u64]) -> Result<Analysis, CompileError> {
    let insns = &function.insns;
    let n = insns.len();
    let regs = usize::from(function.registers);
    let spec: Vec<[Option<Reg>; 2]> = insns
        .iter()
        .enumerate()
        .map(|(pc, insn)| speculated(insn, pc, feedback))
        .collect();

    // Blocks.
    let mut leader = vec![false; n];
    let mut fresh = vec![false; n];
    if n > 0 {
        leader[0] = true;
        fresh[0] = true;
    }
    for &e in &function.extra_entries {
        if let Some(l) = leader.get_mut(e as usize) {
            *l = true;
            fresh[e as usize] = true;
        }
    }
    let mut header = vec![false; n];
    let mut latch = vec![0usize; n];
    for (pc, insn) in insns.iter().enumerate() {
        if let Some(t) = insn.target() {
            leader[t as usize] = true;
        }
        if let Insn::Loop { target } = *insn {
            let t = target as usize;
            header[t] = true;
            latch[t] = latch[t].max(pc);
        }
        if (insn.target().is_some() || insn.exits()) && pc + 1 < n {
            leader[pc + 1] = true;
        }
    }
    let starts: Vec<usize> = (0..n).filter(|&pc| leader[pc]).collect();
    if starts.len().saturating_mul(regs.max(1)) > MAX_STATE {
        return Err(CompileError::Unsupported("analysis too large"));
    }
    let end_of = |i: usize| starts.get(i + 1).copied().unwrap_or(n) - 1;

    // Registers each loop guards as Numbers in its body before writing
    // them (values carried around the loop, not temporaries): the types
    // a loop header may assume ahead of its entry edges.
    let mut guarded: HashMap<usize, Vec<bool>> = HashMap::new();
    for (h, _) in header.iter().enumerate().filter(|&(_, &is)| is) {
        let mut g = vec![false; regs];
        let mut written = vec![false; regs];
        let last = latch[h].max(h);
        for (insn, s) in insns[h..=last].iter().zip(&spec[h..=last]) {
            for r in s.iter().flatten() {
                let r = usize::from(*r);
                if !written[r] {
                    g[r] = true;
                }
            }
            if let Some(dst) = destination(insn) {
                written[usize::from(dst)] = true;
            }
        }
        guarded.insert(h, g);
    }

    // Incoming edges of each block: (end pc of the source block, kind).
    let mut incoming: Vec<Vec<(usize, Edge)>> = vec![Vec::new(); n];
    for i in 0..starts.len() {
        let end = end_of(i);
        let insn = &insns[end];
        if let Some(t) = insn.target() {
            incoming[t as usize].push((end, Edge::Flow));
        }
        if end + 1 < n {
            if falls_through(insn) {
                incoming[end + 1].push((end, Edge::Flow));
            } else if let Insn::Call { dst, .. } = *insn {
                incoming[end + 1].push((end, Edge::Resume(dst)));
            } else if matches!(insn, Insn::Exit) {
                incoming[end + 1].push((end, Edge::Fresh));
            }
        }
    }

    let mut entry: Vec<Option<Vec<Ty>>> = vec![None; n];
    let mut outs: Vec<Option<Vec<Ty>>> = vec![None; n];
    for _ in 0..MAX_ROUNDS {
        let mut changed = false;
        for (i, &s) in starts.iter().enumerate() {
            // The types every incoming edge brings.
            let mut forward: Option<Vec<Ty>> = fresh[s].then(|| vec![Ty::Unknown; regs]);
            let mut back: Option<Vec<Ty>> = None;
            for &(from, edge) in &incoming[s] {
                let state = match edge {
                    Edge::Fresh => vec![Ty::Unknown; regs],
                    Edge::Flow => match &outs[from] {
                        Some(out) => out.clone(),
                        None => continue,
                    },
                    Edge::Resume(dst) => match &outs[from] {
                        Some(out) => {
                            let mut st = out.clone();
                            st[usize::from(dst)] = Ty::Unknown;
                            st
                        }
                        None => continue,
                    },
                };
                if header[s] && from >= s {
                    meet_into(&mut back, state);
                } else {
                    meet_into(&mut forward, state);
                }
            }
            let new = if header[s] {
                // A loop header assumes what its back edges keep and its
                // body guards anyway; entry edges check it once.
                let g = &guarded[&s];
                Some(
                    (0..regs)
                        .map(|r| {
                            let fwd = forward.as_ref().map_or(Ty::Unknown, |f| f[r]);
                            match &back {
                                None if g[r] => Ty::Number,
                                None => fwd,
                                Some(b) if g[r] && b[r] == Ty::Number => Ty::Number,
                                Some(b) if b[r] == fwd => fwd,
                                Some(_) => Ty::Unknown,
                            }
                        })
                        .collect(),
                )
            } else {
                forward
            };
            if new != entry[s] {
                entry[s] = new;
                changed = true;
            }
            let end = end_of(i);
            let out = entry[s].as_ref().map(|st| {
                let mut st = st.clone();
                for (pc, insn) in insns.iter().enumerate().take(end + 1).skip(s) {
                    effect(insn, spec[pc], &mut st);
                }
                st
            });
            if out != outs[end] {
                outs[end] = out;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(Analysis {
        leader,
        entry,
        spec,
        unknown: vec![Ty::Unknown; regs],
    })
}

/// Compile `function` with the optimizing tier, speculating on the type
/// feedback in `feedback` (the scratch buffer of its baseline code).
pub fn compile(function: &Function, feedback: &[u64]) -> Result<Compiled, CompileError> {
    baseline::check(function)?;
    if function.insns.len() > MAX_OPS {
        return Err(CompileError::Unsupported("function size"));
    }
    let analysis = analyze(function, feedback)?;
    let frame_slots = usize::from(function.registers);
    crate::assemble(Tier::Optimizing, frame_slots, SCRATCH_SLOTS, |m| {
        emit(m, function, &analysis)
    })
}

struct Emitter<'a, 'b> {
    m: &'a mut dyn Masm,
    analysis: &'b Analysis,
    /// The label of each op.
    labels: Vec<Label>,
    /// Deoptimization stubs to emit, by pc.
    deopt_at: HashMap<u32, Label>,
    deopts: Vec<(u32, Label)>,
    /// Edges that need guards: (label, guards, target pc).
    trampolines: Vec<(Label, Guards, u32)>,
    /// Which register each spare floating-point register holds unboxed.
    cache: Vec<Option<Reg>>,
    victim: usize,
}

impl Emitter<'_, '_> {
    /// The baseline templates, without feedback.
    fn generic(&mut self) -> baseline::Emitter<'_> {
        baseline::Emitter {
            m: &mut *self.m,
            labels: Vec::new(),
            record: false,
        }
    }

    /// The deoptimization stub for `pc`.
    fn deopt(&mut self, pc: u32) -> Label {
        if let Some(&label) = self.deopt_at.get(&pc) {
            return label;
        }
        let label = self.m.label();
        self.deopt_at.insert(pc, label);
        self.deopts.push((pc, label));
        label
    }

    /// Branch to `fail` unless register `r` holds a value of type `t`.
    fn guard(&mut self, r: Reg, t: Ty, fail: Label) {
        match t {
            Ty::Number => {
                self.m.load_slot(G1, r);
                self.m.br_not_number(G1, fail);
            }
            Ty::Boolean => {
                let ok = self.m.label();
                self.m.load_slot(G1, r);
                self.m.br_cmp_imm(G1, TRUE, ICond::Eq, ok);
                self.m.br_cmp_imm(G1, FALSE, ICond::Ne, fail);
                self.m.bind(ok);
            }
            Ty::Unknown => {}
        }
    }

    fn guard_all(&mut self, guards: Guards, fail: Label) {
        for (r, t) in guards {
            self.guard(r, t, fail);
        }
    }

    /// What going from `state` to `target` must check.
    fn needed(&self, state: &[Ty], target: u32) -> Guards {
        self.analysis
            .types_at(target as usize)
            .iter()
            .zip(state)
            .enumerate()
            .filter(|&(_, (want, have))| *want != Ty::Unknown && want != have)
            .map(|(r, (want, _))| (r as Reg, *want))
            .collect()
    }

    /// The label a branch from `state` to `target` jumps to: the target
    /// itself, or a trampoline that checks what the target assumes.
    fn edge(&mut self, state: &[Ty], target: u32) -> Label {
        let guards = self.needed(state, target);
        if guards.is_empty() {
            return self.labels[target as usize];
        }
        let label = self.m.label();
        self.trampolines.push((label, guards, target));
        label
    }

    /// Fall through from `state` into the block at `target`.
    fn fall_into(&mut self, state: &[Ty], target: u32) {
        let guards = self.needed(state, target);
        if !guards.is_empty() {
            let fail = self.deopt(target);
            self.guard_all(guards, fail);
        }
    }

    fn forget(&mut self, r: Reg) {
        for c in &mut self.cache {
            if *c == Some(r) {
                *c = None;
            }
        }
    }

    /// Forget every unboxed Number (a block start, or a hook call that
    /// clobbered the registers).
    fn clear(&mut self) {
        for c in &mut self.cache {
            *c = None;
        }
    }

    fn cached(&self, r: Reg) -> Option<F> {
        self.cache
            .iter()
            .position(|&c| c == Some(r))
            .map(|i| F(FIRST_CACHED + i as u8))
    }

    /// Keep the Number in `f` (now also in register `r`'s slot) unboxed.
    fn remember(&mut self, r: Reg, f: F) {
        self.forget(r);
        if self.cache.is_empty() {
            return;
        }
        let i = self.victim % self.cache.len();
        self.victim = self.victim.wrapping_add(1);
        let to = F(FIRST_CACHED + i as u8);
        self.m.fmov(to, f);
        self.cache[i] = Some(r);
    }

    /// The Number in register `r` (known to hold one) in a floating-point
    /// register: its unboxed copy, or loaded into `into` through `via`.
    fn number(&mut self, r: Reg, into: F, via: G) -> F {
        if let Some(f) = self.cached(r) {
            return f;
        }
        self.m.load_slot(via, r);
        self.m.to_f(into, via);
        into
    }

    fn number_operand(&mut self, b: Operand, into: F, via: G) -> F {
        match b {
            Operand::Reg(r) => self.number(r, into, via),
            Operand::Int(v) => {
                self.m.mov_imm(via, int_bits(v));
                self.m.to_f(into, via);
                into
            }
        }
    }

    /// `f = +0`.
    fn zero(&mut self, f: F) {
        self.m.mov_imm(G2, 0);
        self.m.to_f(f, G2);
    }

    /// Write the Number in `f` (a temporary) to `dst`.
    fn store_number(&mut self, dst: Reg, f: F) {
        self.m.f_to_value(G0, f);
        self.m.store_slot(dst, G0);
        self.remember(dst, f);
    }

    /// Write `G(0)` to `dst`.
    fn store(&mut self, dst: Reg) {
        self.m.store_slot(dst, G0);
        self.forget(dst);
    }

    fn binary(&mut self, pc: usize, op: BinOp, dst: Reg, a: Reg, b: Operand, state: &[Ty]) {
        let numbers = ty(state, a) == Ty::Number && operand_ty(state, b) == Ty::Number;
        let float = op.float_op().filter(|_| numbers);
        let condition = op.number_condition().filter(|_| numbers);
        if let Some(fop) = float {
            let fa = self.number(a, F0, G1);
            let fb = self.number_operand(b, F1, G2);
            self.m.fop(fop, F0, fa, fb);
            self.store_number(dst, F0);
        } else if let Some(cond) = condition {
            let fa = self.number(a, F0, G1);
            let fb = self.number_operand(b, F1, G2);
            let holds = self.m.label();
            self.m.mov_imm(G0, TRUE);
            self.m.br_fcmp(fa, fb, cond, holds);
            self.m.mov_imm(G0, FALSE);
            self.m.bind(holds);
            self.store(dst);
        } else {
            // Integer operators, `%` and `**` (on Numbers: the template's
            // fast path, or its hook for out-of-range operands), and
            // anything on operands of unknown type.
            self.generic().binary(pc, op, dst, a, b);
            self.clear();
        }
    }

    fn unary(&mut self, pc: usize, op: UnOp, dst: Reg, src: Reg, state: &[Ty]) {
        let src_ty = ty(state, src);
        match (op, src_ty) {
            (UnOp::Not, Ty::Boolean) => {
                self.m.load_slot(G0, src);
                self.m.xor_imm(G0, 1);
                self.store(dst);
            }
            (UnOp::Not, Ty::Number) => {
                let x = self.number(src, F0, G1);
                let falsy = self.m.label();
                let done = self.m.label();
                self.zero(F1);
                self.m.br_fcmp(x, F1, FCond::Eq, falsy);
                self.m.br_fcmp(x, x, FCond::Ne, falsy);
                self.m.mov_imm(G0, FALSE);
                self.m.jump(done);
                self.m.bind(falsy);
                self.m.mov_imm(G0, TRUE);
                self.m.bind(done);
                self.store(dst);
            }
            (UnOp::Neg, Ty::Number) => {
                self.m.load_slot(G1, src);
                self.m.xor_imm(G1, 0x8000_0000_0000_0000);
                self.m.to_f(F0, G1);
                self.store_number(dst, F0);
            }
            (UnOp::Plus | UnOp::ToNumeric, Ty::Number) => {
                if dst != src {
                    self.m.load_slot(G0, src);
                    self.store(dst);
                }
            }
            (UnOp::Inc | UnOp::Dec, Ty::Number) => {
                let x = self.number(src, F0, G1);
                self.m.mov_imm(G2, 1f64.to_bits());
                self.m.to_f(F1, G2);
                let fop = if op == UnOp::Inc { FOp::Add } else { FOp::Sub };
                self.m.fop(fop, F0, x, F1);
                self.store_number(dst, F0);
            }
            (UnOp::BitNot, Ty::Number) => {
                let slow = self.m.label();
                let done = self.m.label();
                let x = self.number(src, F0, G1);
                self.m.trunc_or(G(3), x, slow);
                self.m.not32(G(5), G(3));
                self.m.i32_to_f(F0, G(5));
                self.m.f_to_bits(G0, F0);
                self.m.store_slot(dst, G0);
                self.m.jump(done);
                self.m.bind(slow);
                self.m.call_hook(
                    HOOK_UNARY,
                    [Src::Imm(op as u64), Src::Slot(src), Src::Imm(0)],
                );
                self.generic().check_hook(pc as u32);
                self.m.store_slot(dst, G0);
                self.m.bind(done);
                self.clear();
            }
            _ => {
                self.generic().unary(pc, op, dst, src);
                self.clear();
            }
        }
    }

    /// Branch on ToBoolean of `cond`.
    fn branch(&mut self, cond: Reg, truthy: Label, falsy: Label, state: &[Ty]) {
        match ty(state, cond) {
            Ty::Boolean => {
                self.m.load_slot(G1, cond);
                self.m.br_cmp_imm(G1, TRUE, ICond::Eq, truthy);
                self.m.jump(falsy);
            }
            Ty::Number => {
                let x = self.number(cond, F0, G1);
                self.zero(F1);
                self.m.br_fcmp(x, F1, FCond::Eq, falsy);
                self.m.br_fcmp(x, x, FCond::Ne, falsy);
                self.m.jump(truthy);
            }
            Ty::Unknown => self.generic().branch_truthy(cond, truthy, falsy),
        }
    }

    fn op(&mut self, pc: usize, insn: Insn, state: &mut [Ty]) {
        let pc32 = pc as u32;
        // Speculation: leave for the interpreter, before the op, unless
        // its operands are Numbers.
        let spec = self.analysis.speculated(pc);
        let unproven: Vec<Reg> = spec
            .into_iter()
            .flatten()
            .filter(|&r| ty(state, r) != Ty::Number)
            .collect();
        if !unproven.is_empty() {
            let fail = self.deopt(pc32);
            for r in unproven {
                self.guard(r, Ty::Number, fail);
                state[usize::from(r)] = Ty::Number;
            }
        }
        match insn {
            Insn::Int { dst, value } => {
                self.m.mov_imm(G0, int_bits(value));
                self.store(dst);
            }
            Insn::Const { dst, bits } => {
                self.m.mov_imm(G0, bits);
                self.store(dst);
            }
            Insn::Undefined { dst } => {
                self.m.mov_imm(G0, UNDEFINED);
                self.store(dst);
            }
            Insn::Move { dst, src } => {
                if dst != src {
                    self.m.load_slot(G0, src);
                    self.store(dst);
                }
            }
            Insn::Unary { op, dst, src } => self.unary(pc, op, dst, src, state),
            Insn::Binary { op, dst, a, b } => self.binary(pc, op, dst, a, b, state),
            Insn::Jump { target } => {
                let label = self.edge(state, target);
                self.m.jump(label);
            }
            Insn::JumpIfTrue { cond, target } | Insn::JumpIfFalse { cond, target } => {
                let taken = self.edge(state, target);
                let next = self.m.label();
                if matches!(insn, Insn::JumpIfTrue { .. }) {
                    self.branch(cond, taken, next, state);
                } else {
                    self.branch(cond, next, taken, state);
                }
                self.m.bind(next);
            }
            Insn::JumpUnless { op, a, b, target } => {
                let label = self.edge(state, target);
                let numbers = ty(state, a) == Ty::Number && operand_ty(state, b) == Ty::Number;
                match op.number_condition() {
                    Some(cond) if numbers => {
                        let fa = self.number(a, F0, G1);
                        let fb = self.number_operand(b, F1, G2);
                        self.m.br_fcmp(fa, fb, cond.negate(), label);
                    }
                    _ => self.generic().jump_unless(pc, op, a, b, label),
                }
            }
            Insn::JumpIfNullish { src, target } => {
                let label = self.edge(state, target);
                if ty(state, src) == Ty::Unknown {
                    self.m.load_slot(G1, src);
                    self.m.br_cmp_imm(G1, UNDEFINED, ICond::Eq, label);
                    self.m.br_cmp_imm(G1, NULL, ICond::Eq, label);
                }
            }
            Insn::JumpIfNotUndefined { src, target } => {
                let label = self.edge(state, target);
                if ty(state, src) == Ty::Unknown {
                    self.m.load_slot(G1, src);
                    self.m.br_cmp_imm(G1, UNDEFINED, ICond::Ne, label);
                } else {
                    self.m.jump(label);
                }
            }
            Insn::JumpIfInt { a, value, target } => {
                let label = self.edge(state, target);
                let next = self.m.label();
                if ty(state, a) == Ty::Number {
                    let x = self.number(a, F0, G1);
                    self.m.mov_imm(G2, int_bits(value));
                    self.m.to_f(F1, G2);
                    self.m.br_fcmp(x, F1, FCond::Eq, label);
                } else if ty(state, a) == Ty::Unknown {
                    self.m.load_slot(G1, a);
                    self.m.br_not_number(G1, next);
                    self.m.to_f(F0, G1);
                    self.m.mov_imm(G2, int_bits(value));
                    self.m.to_f(F1, G2);
                    self.m.br_fcmp(F0, F1, FCond::Eq, label);
                }
                self.m.bind(next);
            }
            Insn::JumpIfStrictEq { a, b, target } => {
                let label = self.edge(state, target);
                self.generic()
                    .jump_unless(pc, BinOp::StrictNotEq, a, Operand::Reg(b), label);
            }
            Insn::Loop { target } => {
                let safepoint = self.m.label();
                let label = self.edge(state, target);
                self.m
                    .dec_scratch_branch_zero(SCRATCH_BUDGET as u32, safepoint);
                self.m.jump(label);
                self.m.bind(safepoint);
                self.m.exit(pc32);
            }
            Insn::CheckTdz { src } => {
                // A Number or a Boolean is never the uninitialized marker.
                if ty(state, src) == Ty::Unknown {
                    let ok = self.m.label();
                    self.m.load_slot(G1, src);
                    self.m
                        .br_cmp_imm(G1, crate::value::UNINITIALIZED, ICond::Ne, ok);
                    self.m.exit(pc32);
                    self.m.bind(ok);
                }
            }
            Insn::Hook { index, dst, args } => {
                let srcs = args.map(|a| match a {
                    crate::Arg::Reg(r) => Src::Slot(r),
                    crate::Arg::Imm(v) => Src::Imm(v),
                });
                self.m.call_hook(index, srcs);
                self.clear();
                self.generic().check_hook(pc32);
                if let Some(dst) = dst {
                    self.m.store_slot(dst, G0);
                }
            }
            Insn::Call { .. } | Insn::Return { .. } | Insn::Exit => self.m.exit(pc32),
        }
    }
}

/// Generate the code (for any architecture); returns the entries.
pub(crate) fn emit(
    m: &mut dyn Masm,
    function: &Function,
    analysis: &Analysis,
) -> Result<Vec<(u32, u32)>, CompileError> {
    baseline::check(function)?;
    m.prologue();
    let labels: Vec<Label> = (0..function.insns.len()).map(|_| m.label()).collect();
    let cached = usize::from(m.fprs().saturating_sub(FIRST_CACHED));
    let mut e = Emitter {
        m,
        analysis,
        labels,
        deopt_at: HashMap::new(),
        deopts: Vec::new(),
        trampolines: Vec::new(),
        cache: vec![None; cached],
        victim: 0,
    };
    let mut state: Vec<Ty> = analysis.types_at(0).to_vec();
    let mut previous: Option<Insn> = None;
    for (pc, &insn) in function.insns.iter().enumerate() {
        if analysis.is_leader(pc) {
            if previous.as_ref().is_some_and(falls_through) {
                e.fall_into(&state, pc as u32);
            }
            state = analysis.types_at(pc).to_vec();
            e.clear();
        }
        let label = e.labels[pc];
        e.m.bind(label);
        e.op(pc, insn, &mut state);
        effect(&insn, analysis.speculated(pc), &mut state);
        previous = Some(insn);
    }
    // Falling off the end: the interpreter reports it.
    e.m.exit(function.insns.len() as u32);

    // Entry stubs: the interpreter moves a running frame into the code
    // here (on-stack replacement) once the types the code assumes hold.
    let mut offsets = Vec::new();
    for pc in baseline::entry_pcs(function) {
        offsets.push((pc, e.m.offset()));
        e.m.entry();
        let guards: Guards = analysis
            .types_at(pc as usize)
            .iter()
            .enumerate()
            .filter(|&(_, t)| *t != Ty::Unknown)
            .map(|(r, t)| (r as Reg, *t))
            .collect();
        if !guards.is_empty() {
            let fail = e.deopt(pc);
            e.guard_all(guards, fail);
        }
        let body = e.labels[pc as usize];
        e.m.jump(body);
    }

    // Edges whose target assumes more than the source proved.
    for (label, guards, target) in std::mem::take(&mut e.trampolines) {
        e.m.bind(label);
        let fail = e.deopt(target);
        e.guard_all(guards, fail);
        let body = e.labels[target as usize];
        e.m.jump(body);
    }

    // Deoptimization: note where, and let the interpreter run from there.
    for (pc, label) in std::mem::take(&mut e.deopts) {
        e.m.bind(label);
        e.m.mov_imm(G0, u64::from(pc));
        e.m.store_scratch(SCRATCH_DEOPT as u32, G0);
        e.m.exit(pc);
    }
    Ok(offsets)
}
