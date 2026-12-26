//! The interpreter's side of the JIT tiers: baseline (PERF-03; ADR 0117)
//! and optimizing (PERF-04; ADR 0122).
//!
//! A function gets baseline code once it is warm; the baseline code
//! records type feedback. With [`JitTier::Optimizing`], a function that
//! stays hot gets optimized code built from that feedback
//! (`rustic_jit::opt`): it speculates, and a failed guard deoptimizes by
//! returning to the interpreter at the exact op. Repeated
//! deoptimizations throw the optimized code away; the baseline code runs
//! again and collects the feedback that broke the speculation, and the
//! function may be optimized again (at most [`MAX_REOPTIMIZATIONS`]
//! times). The interpreter enters optimized code at loop headers of a
//! running frame (on-stack replacement), not only at function entry.
//!
//! `rustic-jit` compiles a function from a translation of its bytecode
//! ([`translate`]); this module decides when (hotness counters in each
//! [`FunctionCode`]), enters the code from the interpreter, and supplies
//! the hooks generated code calls for everything complex.
//!
//! Generated code runs on a copy of the frame's registers. The copy is
//! written back whenever the code returns, so the interpreter always sees
//! an exact frame and can run the op the code stopped at. Nothing
//! collects while code runs: hooks never reach a collecting safe point
//! (script they run nests inside native depth, where collection is off,
//! and the call-site flag that lets built-in loops collect is cleared on
//! entry), and loop back edges return to the interpreter's own safe point
//! every [`rustic_jit::LOOP_BUDGET`] iterations. So the copy never holds
//! a handle across a collection. Baseline code names no heap values: its
//! constants are numbers, `undefined` and the uninitialized marker, and
//! every heap access goes through a hook.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use rustic_jit::{Arg, Compiled, HOOK_FAILED, Insn, Operand};

use super::bytecode::{BinOp, FunctionCode, Op, UnOp};
use crate::runtime::{
    Abrupt, Agent, BINDING_IMPORT, BINDING_MUTABLE, BINDING_STRICT, ErrorKind, Value,
};

/// Which tiers run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JitTier {
    /// Interpret only (the default, TD-276).
    #[default]
    Off,
    /// The baseline tier.
    Baseline,
    /// The baseline tier, then the optimizing tier for hot functions.
    Optimizing,
}

/// The JIT switch of an agent ([`Agent::set_jit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitConfig {
    /// Which tiers run.
    pub tier: JitTier,
    /// Entries (calls and loop iterations seen by the interpreter)
    /// before a function gets baseline code.
    pub baseline_after: u32,
    /// Hotness (entries plus loop iterations) before a function with
    /// baseline code gets optimized code.
    pub optimize_after: u32,
}

impl Default for JitConfig {
    fn default() -> Self {
        Self {
            tier: JitTier::Off,
            baseline_after: 8,
            optimize_after: 2_000,
        }
    }
}

/// Deoptimizations before a function's optimized code is thrown away.
pub const MAX_DEOPTIMIZATIONS: u32 = 8;

/// Times a function is optimized again after its optimized code was
/// thrown away.
pub const MAX_REOPTIMIZATIONS: u32 = 3;

impl JitConfig {
    /// The configuration `RUSTIC_JIT` asks for: `baseline` (or `on`, `1`),
    /// `eager` (baseline code from a function's first run), `opt` (or
    /// `optimizing`: both tiers); anything else or unset is off.
    pub fn from_env() -> JitConfig {
        static FROM_ENV: OnceLock<JitConfig> = OnceLock::new();
        *FROM_ENV.get_or_init(|| {
            let value = std::env::var("RUSTIC_JIT").unwrap_or_default();
            let mut config = JitConfig::default();
            match value.trim().to_ascii_lowercase().as_str() {
                "baseline" | "1" | "on" => config.tier = JitTier::Baseline,
                "eager" => {
                    config.tier = JitTier::Baseline;
                    config.baseline_after = 1;
                }
                "opt" | "optimizing" => config.tier = JitTier::Optimizing,
                "off" | "0" | "false" | "none" => config.tier = JitTier::Off,
                _ => {}
            }
            config
        })
    }

    /// The default JIT configuration for browser page and isolated-world
    /// agents: respects `RUSTIC_JIT` when set and non-empty, otherwise
    /// enables [`JitTier::Optimizing`]. [`JitConfig::default`] stays
    /// [`JitTier::Off`] for reference differential tests.
    pub fn browser_default() -> JitConfig {
        match std::env::var("RUSTIC_JIT") {
            Ok(value) if !value.trim().is_empty() => Self::from_env(),
            _ => Self {
                tier: JitTier::Optimizing,
                ..Self::default()
            },
        }
    }
}

/// What the tiers have done in an agent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitStats {
    /// Functions compiled by the baseline tier.
    pub baseline_compiles: u64,
    /// Compilations that failed or were refused (the function keeps
    /// being interpreted).
    pub failed_compiles: u64,
    /// Runs of baseline code.
    pub baseline_entries: u64,
    /// Functions compiled by the optimizing tier (re-optimizations
    /// included).
    pub optimized_compiles: u64,
    /// Runs of optimized code.
    pub optimized_entries: u64,
    /// Runs of optimized code that entered a running frame at a pc other
    /// than the function start (on-stack replacement).
    pub osr_entries: u64,
    /// Guards that failed and returned to the interpreter.
    pub deoptimizations: u64,
    /// Optimized code thrown away after repeated deoptimizations.
    pub invalidations: u64,
}

/// Per-agent JIT state, kept in [`super::interp::VmState`].
#[derive(Debug)]
pub(crate) struct JitState {
    config: JitConfig,
    pub(crate) stats: JitStats,
    /// Reused frame copies.
    buffers: Vec<Vec<u64>>,
}

impl Default for JitState {
    fn default() -> Self {
        let mut config = JitConfig::from_env();
        if rustic_jit::availability().is_err() {
            config.tier = JitTier::Off;
        }
        Self {
            config,
            stats: JitStats::default(),
            buffers: Vec::new(),
        }
    }
}

impl JitState {
    /// Whether any tier runs.
    pub(crate) fn enabled(&self) -> bool {
        self.config.tier != JitTier::Off
    }
}

/// Where a function stands with the JIT.
#[derive(Debug, Default)]
enum Code {
    /// Not compiled yet.
    #[default]
    Cold,
    /// The baseline tier refused it, or it uses debugger steps.
    Never,
    /// Baseline code.
    Baseline(Rc<Compiled>),
}

/// JIT state of one compiled function: one pointer in every
/// [`FunctionCode`], allocated the first time the function runs with the
/// JIT on.
#[derive(Debug, Default)]
pub(crate) struct JitSlot {
    data: std::cell::OnceCell<Box<JitData>>,
}

#[derive(Debug, Default)]
struct JitData {
    hotness: Cell<u32>,
    code: RefCell<Code>,
    /// The baseline code's scratch buffer: the loop budget and the type
    /// feedback, kept between runs.
    scratch: RefCell<Vec<u64>>,
    /// Optimized code, if any.
    optimized: RefCell<Option<Rc<Compiled>>>,
    /// The optimized code's scratch buffer.
    optimized_scratch: RefCell<Vec<u64>>,
    /// Deoptimizations of the current optimized code.
    deopts: Cell<u32>,
    /// Optimized code thrown away so far.
    invalidated: Cell<u32>,
}

impl JitSlot {
    fn data(&self) -> &JitData {
        self.data.get_or_init(Box::default)
    }
}

/// What hooks see.
pub(super) struct JitCtx<'a> {
    pub(super) agent: &'a mut Agent,
    pub(super) code: &'a FunctionCode,
    /// The exception a hook threw.
    pub(super) pending: Option<Abrupt>,
}

impl JitCtx<'_> {
    fn fail(&mut self, abrupt: Abrupt) -> u64 {
        self.pending = Some(abrupt);
        HOOK_FAILED
    }

    fn value(&mut self, result: crate::runtime::JsResult<Value>) -> u64 {
        match result {
            Ok(v) => v.bits(),
            Err(e) => self.fail(e),
        }
    }

    fn unit(&mut self, result: crate::runtime::JsResult<()>) -> u64 {
        match result {
            Ok(()) => Value::UNDEFINED.bits(),
            Err(e) => self.fail(e),
        }
    }

    fn env(&self) -> crate::runtime::EnvId {
        self.agent.vm_top_env()
    }
}

fn v(bits: u64) -> Value {
    Value::from_raw(bits)
}

fn bin_op(op: rustic_jit::BinOp) -> BinOp {
    use rustic_jit::BinOp as J;
    match op {
        J::Add => BinOp::Add,
        J::Sub => BinOp::Sub,
        J::Mul => BinOp::Mul,
        J::Div => BinOp::Div,
        J::Rem => BinOp::Rem,
        J::Exp => BinOp::Exp,
        J::Shl => BinOp::Shl,
        J::Sar => BinOp::Sar,
        J::Shr => BinOp::Shr,
        J::BitAnd => BinOp::BitAnd,
        J::BitOr => BinOp::BitOr,
        J::BitXor => BinOp::BitXor,
        J::Eq => BinOp::Eq,
        J::NotEq => BinOp::NotEq,
        J::StrictEq => BinOp::StrictEq,
        J::StrictNotEq => BinOp::StrictNotEq,
        J::Lt => BinOp::Lt,
        J::LtEq => BinOp::LtEq,
        J::Gt => BinOp::Gt,
        J::GtEq => BinOp::GtEq,
    }
}

fn jit_bin_op(op: BinOp) -> Option<rustic_jit::BinOp> {
    use rustic_jit::BinOp as J;
    Some(match op {
        BinOp::Add => J::Add,
        BinOp::Sub => J::Sub,
        BinOp::Mul => J::Mul,
        BinOp::Div => J::Div,
        BinOp::Rem => J::Rem,
        BinOp::Exp => J::Exp,
        BinOp::Shl => J::Shl,
        BinOp::Sar => J::Sar,
        BinOp::Shr => J::Shr,
        BinOp::BitAnd => J::BitAnd,
        BinOp::BitOr => J::BitOr,
        BinOp::BitXor => J::BitXor,
        BinOp::Eq => J::Eq,
        BinOp::NotEq => J::NotEq,
        BinOp::StrictEq => J::StrictEq,
        BinOp::StrictNotEq => J::StrictNotEq,
        BinOp::Lt => J::Lt,
        BinOp::LtEq => J::LtEq,
        BinOp::Gt => J::Gt,
        BinOp::GtEq => J::GtEq,
        BinOp::In | BinOp::Instanceof => return None,
    })
}

fn jit_un_op(op: UnOp) -> Option<rustic_jit::UnOp> {
    use rustic_jit::UnOp as J;
    Some(match op {
        UnOp::Neg => J::Neg,
        UnOp::Plus => J::Plus,
        UnOp::Not => J::Not,
        UnOp::BitNot => J::BitNot,
        UnOp::ToNumeric => J::ToNumeric,
        UnOp::Inc => J::Inc,
        UnOp::Dec => J::Dec,
        UnOp::Typeof | UnOp::ToPropertyKey | UnOp::ToString | UnOp::ToObject => return None,
    })
}

fn h_binary(ctx: &mut JitCtx<'_>, op: u64, a: u64, b: u64) -> u64 {
    let Some(op) = rustic_jit::BinOp::from_code(op) else {
        return HOOK_FAILED;
    };
    let result = ctx.agent.binary(bin_op(op), v(a), v(b));
    ctx.value(result)
}

fn h_unary(ctx: &mut JitCtx<'_>, op: u64, a: u64, _: u64) -> u64 {
    use rustic_jit::UnOp as J;
    let Some(op) = J::from_code(op) else {
        return HOOK_FAILED;
    };
    let op = match op {
        J::Neg => UnOp::Neg,
        J::Plus => UnOp::Plus,
        J::Not => return Value::boolean(!ctx.agent.truthy(v(a))).bits(),
        J::BitNot => UnOp::BitNot,
        J::ToNumeric => UnOp::ToNumeric,
        J::Inc => UnOp::Inc,
        J::Dec => UnOp::Dec,
    };
    let result = ctx.agent.unary(op, v(a));
    ctx.value(result)
}

fn h_truthy(ctx: &mut JitCtx<'_>, a: u64, _: u64, _: u64) -> u64 {
    Value::boolean(ctx.agent.truthy(v(a))).bits()
}

fn h_get_named(ctx: &mut JitCtx<'_>, site: u64, object: u64, _: u64) -> u64 {
    let result = ctx.agent.get_named(ctx.code, site as u16, v(object));
    ctx.value(result)
}

fn h_set_named(ctx: &mut JitCtx<'_>, site: u64, object: u64, value: u64) -> u64 {
    let result = ctx
        .agent
        .set_named(ctx.code, site as u16, v(object), v(value));
    ctx.unit(result)
}

fn h_get_prop(ctx: &mut JitCtx<'_>, object: u64, key: u64, _: u64) -> u64 {
    let (o, k) = (v(object), v(key));
    if let Some(value) = ctx.agent.element_fast(o, k) {
        return value.bits();
    }
    let result = ctx.agent.get_property(o, k);
    ctx.value(result)
}

fn h_set_prop(ctx: &mut JitCtx<'_>, object: u64, key: u64, value: u64) -> u64 {
    let (o, k, value) = (v(object), v(key), v(value));
    if ctx.agent.set_element_fast(o, k, value) {
        return Value::UNDEFINED.bits();
    }
    let result = ctx.agent.set_property(o, k, value, ctx.code.strict);
    ctx.unit(result)
}

fn unpack_slot(packed: u64) -> (u16, u16) {
    ((packed >> 16) as u16, packed as u16)
}

fn h_get_slot(ctx: &mut JitCtx<'_>, packed: u64, checked: u64, _: u64) -> u64 {
    let (hops, slot) = unpack_slot(packed);
    let scope = ctx.agent.env_outer_n(ctx.env(), hops);
    let value = ctx.agent.env_slot(scope, slot);
    if checked != 0 && value == Value::UNINITIALIZED {
        let (name, _) = ctx.agent.env_slot_binding(scope, slot);
        let error = ctx.agent.tdz_error(name);
        return ctx.fail(error);
    }
    value.bits()
}

/// `Op::SetSlot` (`init == 0`) and `Op::InitSlot`, as the interpreter
/// runs them.
fn h_set_slot(ctx: &mut JitCtx<'_>, packed: u64, value: u64, init: u64) -> u64 {
    let (hops, slot) = unpack_slot(packed);
    let agent = &mut *ctx.agent;
    let scope = agent.env_outer_n(agent.vm_top_env(), hops);
    if init != 0 {
        agent.set_env_slot(scope, slot, v(value));
        return Value::UNDEFINED.bits();
    }
    let (name, flags) = agent.env_slot_binding(scope, slot);
    if flags & BINDING_IMPORT != 0 {
        let result = agent.type_error::<()>("assignment to an imported binding");
        return ctx.unit(result);
    }
    if agent.env_slot(scope, slot) == Value::UNINITIALIZED {
        let error = agent.tdz_error(name);
        return ctx.fail(error);
    }
    if flags & BINDING_MUTABLE != 0 {
        agent.set_env_slot(scope, slot, v(value));
    } else if ctx.code.strict || flags & BINDING_STRICT != 0 {
        let text = format!(
            "assignment to constant variable {}",
            agent.heap.string(name).to_text()
        );
        let error = agent.throw(ErrorKind::TypeError, &text);
        return ctx.fail(error);
    }
    Value::UNDEFINED.bits()
}

fn h_get_global(ctx: &mut JitCtx<'_>, site: u64, _: u64, _: u64) -> u64 {
    let result = ctx.agent.get_global(ctx.code, site as u16);
    ctx.value(result)
}

fn h_set_global(ctx: &mut JitCtx<'_>, site: u64, value: u64, _: u64) -> u64 {
    let result = ctx.agent.set_global(ctx.code, site as u16, v(value));
    ctx.unit(result)
}

const H_GET_NAMED: u16 = rustic_jit::FIRST_ENGINE_HOOK;
const H_SET_NAMED: u16 = H_GET_NAMED + 1;
const H_GET_PROP: u16 = H_GET_NAMED + 2;
const H_SET_PROP: u16 = H_GET_NAMED + 3;
const H_GET_SLOT: u16 = H_GET_NAMED + 4;
const H_SET_SLOT: u16 = H_GET_NAMED + 5;
const H_GET_GLOBAL: u16 = H_GET_NAMED + 6;
const H_SET_GLOBAL: u16 = H_GET_NAMED + 7;

/// The hook table, in index order.
pub(super) fn hooks<'a>() -> [rustic_jit::Hook<JitCtx<'a>>; 11] {
    type H<'a> = rustic_jit::Hook<JitCtx<'a>>;
    [
        h_binary as H<'a>,
        h_unary as H<'a>,
        h_truthy as H<'a>,
        h_get_named as H<'a>,
        h_set_named as H<'a>,
        h_get_prop as H<'a>,
        h_set_prop as H<'a>,
        h_get_slot as H<'a>,
        h_set_slot as H<'a>,
        h_get_global as H<'a>,
        h_set_global as H<'a>,
    ]
}

/// Whether the JIT may compile `code` at all.
fn compilable(code: &FunctionCode) -> bool {
    code.debug.is_none() && code.ops.len() <= rustic_jit::baseline::MAX_OPS
}

/// The JIT's view of `code`: one instruction per op.
pub(super) fn translate(code: &FunctionCode) -> rustic_jit::Function {
    let insns = code
        .ops
        .iter()
        .enumerate()
        .map(|(pc, op)| translate_op(code, pc, jit_view(op.get())))
        .collect();
    rustic_jit::Function {
        insns,
        registers: code.registers,
        params: code.params,
        extra_entries: code.handlers.iter().map(|h| h.target).collect(),
    }
}

/// The op the JIT compiles for `op`: quickened ops as their generic op
/// (PERF-02), and superinstructions as their first op, since the second op
/// of a fused pair stays in place after it (ADR 0120).
fn jit_view(op: Op) -> Op {
    match super::fast_path::generic(op) {
        Op::MoveGetNamed { dst, src, .. } | Op::MoveMove { dst, src, .. } => Op::Move { dst, src },
        Op::BinaryMove { op, dst, a, b, .. } => Op::Binary { op, dst, a, b },
        Op::IntMove { dst, value, .. } => Op::Int { dst, value },
        Op::ConstMove { dst, index, .. } => Op::Const { dst, index },
        Op::IncLoop { dst, src, .. } => Op::Unary {
            op: UnOp::Inc,
            dst,
            src,
        },
        other => other,
    }
}

fn translate_op(code: &FunctionCode, pc: usize, op: Op) -> Insn {
    let packed = |hops: u16, slot: u16| Arg::Imm((u64::from(hops) << 16) | u64::from(slot));
    let none = Arg::Imm(0);
    let hook = |index, dst, args| Insn::Hook { index, dst, args };
    match op {
        Op::Const { dst, index } => Insn::Const {
            dst,
            bits: code.constants[index as usize].bits(),
        },
        Op::Undefined { dst } => Insn::Undefined { dst },
        Op::Uninit { dst } => Insn::Const {
            dst,
            bits: Value::UNINITIALIZED.bits(),
        },
        Op::Int { dst, value } => Insn::Int { dst, value },
        Op::Move { dst, src } => Insn::Move { dst, src },
        Op::CheckTdz { src, .. } => Insn::CheckTdz { src },
        Op::Unary { op, dst, src } => match jit_un_op(op) {
            Some(op) => Insn::Unary { op, dst, src },
            None => Insn::Exit,
        },
        Op::Binary { op, dst, a, b } => match jit_bin_op(op) {
            Some(op) => Insn::Binary {
                op,
                dst,
                a,
                b: Operand::Reg(b),
            },
            None => Insn::Exit,
        },
        Op::BinaryInt { op, dst, a, value } => match jit_bin_op(op) {
            Some(op) => Insn::Binary {
                op,
                dst,
                a,
                b: Operand::Int(value),
            },
            None => Insn::Exit,
        },
        Op::Jump { target } => Insn::Jump { target },
        Op::Nop => Insn::Jump {
            target: pc as u32 + 1,
        },
        Op::JumpIfTrue { cond, target } => Insn::JumpIfTrue { cond, target },
        Op::JumpIfFalse { cond, target } => Insn::JumpIfFalse { cond, target },
        Op::JumpUnless { op, a, b, target } => match jit_bin_op(op) {
            Some(op) if op.number_condition().is_some() => Insn::JumpUnless {
                op,
                a,
                b: Operand::Reg(b),
                target,
            },
            _ => Insn::Exit,
        },
        Op::JumpUnlessInt {
            op,
            a,
            value,
            target,
        } => match jit_bin_op(op) {
            Some(op) if op.number_condition().is_some() => Insn::JumpUnless {
                op,
                a,
                b: Operand::Int(value),
                target,
            },
            _ => Insn::Exit,
        },
        Op::JumpIfNullish { src, target } => Insn::JumpIfNullish { src, target },
        Op::JumpIfNotUndefined { src, target } => Insn::JumpIfNotUndefined { src, target },
        Op::JumpIfInt { a, value, target } => Insn::JumpIfInt { a, value, target },
        Op::JumpIfStrictEq { a, b, target } => Insn::JumpIfStrictEq { a, b, target },
        Op::Loop { target } => Insn::Loop { target },
        Op::GetNamed { dst, object, site } => hook(
            H_GET_NAMED,
            Some(dst),
            [Arg::Imm(u64::from(site)), Arg::Reg(object), none],
        ),
        Op::SetNamed {
            object,
            site,
            value,
        } => hook(
            H_SET_NAMED,
            None,
            [Arg::Imm(u64::from(site)), Arg::Reg(object), Arg::Reg(value)],
        ),
        Op::GetProp { dst, object, key } => hook(
            H_GET_PROP,
            Some(dst),
            [Arg::Reg(object), Arg::Reg(key), none],
        ),
        Op::SetProp { object, key, value } => hook(
            H_SET_PROP,
            None,
            [Arg::Reg(object), Arg::Reg(key), Arg::Reg(value)],
        ),
        Op::GetSlot { dst, hops, slot } => hook(
            H_GET_SLOT,
            Some(dst),
            [packed(hops, slot), Arg::Imm(1), none],
        ),
        Op::GetSlotRaw { dst, hops, slot } => {
            hook(H_GET_SLOT, Some(dst), [packed(hops, slot), none, none])
        }
        Op::SetSlot { src, hops, slot } => {
            hook(H_SET_SLOT, None, [packed(hops, slot), Arg::Reg(src), none])
        }
        Op::InitSlot { src, hops, slot } => hook(
            H_SET_SLOT,
            None,
            [packed(hops, slot), Arg::Reg(src), Arg::Imm(1)],
        ),
        Op::GetGlobal { dst, site } => hook(
            H_GET_GLOBAL,
            Some(dst),
            [Arg::Imm(u64::from(site)), none, none],
        ),
        Op::SetGlobal { src, site } => hook(
            H_SET_GLOBAL,
            None,
            [Arg::Imm(u64::from(site)), Arg::Reg(src), none],
        ),
        Op::Call {
            dst,
            callee,
            args,
            argc,
            ..
        } => Insn::Call {
            callee,
            dst,
            args,
            argc,
        },
        // A call with an inline cache (PERF-02): `this` below the callee,
        // the arguments above it.
        Op::CallIc {
            dst, callee, argc, ..
        } => Insn::Call {
            callee,
            dst,
            args: callee.wrapping_add(1),
            argc,
        },
        Op::Return { src } => Insn::Return { src },
        _ => Insn::Exit,
    }
}

impl Agent {
    /// Turn the JIT tiers on or off for this agent (the default comes
    /// from `RUSTIC_JIT`). On a platform without a JIT this keeps them
    /// off.
    pub fn set_jit(&mut self, mut config: JitConfig) {
        if rustic_jit::availability().is_err() {
            config.tier = JitTier::Off;
        }
        self.vm.jit.config = config;
    }

    /// The JIT configuration in force.
    pub fn jit_config(&self) -> JitConfig {
        self.vm.jit.config
    }

    /// What the JIT tiers have done so far.
    pub fn jit_stats(&self) -> JitStats {
        self.vm.jit.stats
    }

    /// The lexical environment of the running frame.
    fn vm_top_env(&self) -> crate::runtime::EnvId {
        self.vm_frame_env()
    }

    /// Run compiled code for the frame at `base` from `pc` if there is
    /// code that can start there, compiling it first once the function
    /// is hot. Returns the pc to interpret from, or the exception and
    /// the interpreter's fault pc.
    pub(super) fn jit_enter(
        &mut self,
        code: &FunctionCode,
        base: usize,
        pc: usize,
    ) -> Result<usize, (Abrupt, usize)> {
        if self.debug.is_some() || !compilable(code) {
            return Ok(pc);
        }
        let slot = code.jit.data();
        let hot = slot.hotness.get().saturating_add(1);
        slot.hotness.set(hot);
        let config = self.vm.jit.config;
        let compiled = {
            let mut state = slot.code.borrow_mut();
            if matches!(*state, Code::Cold) && hot >= config.baseline_after {
                *state = match rustic_jit::baseline::compile(&translate(code)) {
                    Ok(compiled) => {
                        self.vm.jit.stats.baseline_compiles += 1;
                        let scratch = compiled.scratch_slots();
                        *slot.scratch.borrow_mut() = vec![0; scratch];
                        Code::Baseline(Rc::new(compiled))
                    }
                    Err(_) => {
                        self.vm.jit.stats.failed_compiles += 1;
                        Code::Never
                    }
                };
            }
            match &*state {
                Code::Baseline(compiled) => Rc::clone(compiled),
                _ => return Ok(pc),
            }
        };
        let optimized = if config.tier == JitTier::Optimizing {
            self.optimized_enter(code, base, pc, hot)
        } else {
            None
        };
        if let Some(result) = optimized {
            return result;
        }
        let Some(entry) = compiled.entry_for(pc as u32) else {
            return Ok(pc);
        };
        // The scratch buffer is taken for the run: a nested run of the
        // same function (through a getter) gets a fresh one.
        let mut scratch = std::mem::take(&mut *slot.scratch.borrow_mut());
        if scratch.len() < compiled.scratch_slots() {
            scratch = vec![0; compiled.scratch_slots()];
        }
        let budget = self.loop_budget();
        scratch[rustic_jit::SCRATCH_BUDGET] = budget;
        self.vm.jit.stats.baseline_entries += 1;
        let result = self.run_compiled(&compiled, entry, code, base, &mut scratch);
        let used = budget - scratch[rustic_jit::SCRATCH_BUDGET].min(budget);
        slot.hotness
            .set(slot.hotness.get().saturating_add(used as u32));
        *slot.scratch.borrow_mut() = scratch;
        result
    }

    /// Run optimized code for the frame at `base` from `pc`, optimizing
    /// the function first once it is hot enough; `None` when there is no
    /// optimized code that can start at `pc` (the baseline code runs).
    fn optimized_enter(
        &mut self,
        code: &FunctionCode,
        base: usize,
        pc: usize,
        hot: u32,
    ) -> Option<Result<usize, (Abrupt, usize)>> {
        let slot = code.jit.data();
        let config = self.vm.jit.config;
        let missing = slot.optimized.borrow().is_none();
        if missing && hot >= config.optimize_after && slot.invalidated.get() <= MAX_REOPTIMIZATIONS
        {
            // The baseline scratch buffer is empty while an outer run of
            // the same function holds it; optimize later then.
            let compiled = {
                let feedback = slot.scratch.borrow();
                if feedback.is_empty() {
                    None
                } else {
                    Some(rustic_jit::opt::compile(&translate(code), &feedback))
                }
            };
            match compiled {
                Some(Ok(compiled)) => {
                    self.vm.jit.stats.optimized_compiles += 1;
                    slot.deopts.set(0);
                    *slot.optimized.borrow_mut() = Some(Rc::new(compiled));
                }
                Some(Err(_)) => {
                    self.vm.jit.stats.failed_compiles += 1;
                    // Never try again.
                    slot.invalidated.set(MAX_REOPTIMIZATIONS + 1);
                }
                None => {}
            }
        }
        let compiled = slot.optimized.borrow().clone()?;
        let entry = compiled.entry_for(pc as u32)?;
        let mut scratch = std::mem::take(&mut *slot.optimized_scratch.borrow_mut());
        if scratch.len() < compiled.scratch_slots() {
            scratch = vec![0; compiled.scratch_slots()];
        }
        let budget = self.loop_budget();
        scratch[rustic_jit::SCRATCH_BUDGET] = budget;
        scratch[rustic_jit::opt::SCRATCH_DEOPT] = rustic_jit::opt::NO_DEOPT;
        self.vm.jit.stats.optimized_entries += 1;
        if pc != 0 {
            self.vm.jit.stats.osr_entries += 1;
        }
        let result = self.run_compiled(&compiled, entry, code, base, &mut scratch);
        let used = budget - scratch[rustic_jit::SCRATCH_BUDGET].min(budget);
        slot.hotness
            .set(slot.hotness.get().saturating_add(used as u32));
        if scratch[rustic_jit::opt::SCRATCH_DEOPT] != rustic_jit::opt::NO_DEOPT {
            self.vm.jit.stats.deoptimizations += 1;
            let deopts = slot.deopts.get() + 1;
            slot.deopts.set(deopts);
            if deopts >= MAX_DEOPTIMIZATIONS {
                // Back to baseline code, which records the feedback that
                // broke the speculation; optimize again once hot.
                *slot.optimized.borrow_mut() = None;
                slot.invalidated.set(slot.invalidated.get() + 1);
                slot.hotness.set(0);
                self.vm.jit.stats.invalidations += 1;
            }
        }
        *slot.optimized_scratch.borrow_mut() = scratch;
        Some(result)
    }

    /// Iterations between loop safe points: one when a step budget
    /// counts every safe point.
    fn loop_budget(&self) -> u64 {
        if self.step_budget().is_some() {
            1
        } else {
            rustic_jit::LOOP_BUDGET
        }
    }

    /// Copy the frame in, run, copy it back.
    fn run_compiled(
        &mut self,
        compiled: &Compiled,
        entry: usize,
        code: &FunctionCode,
        base: usize,
        scratch: &mut [u64],
    ) -> Result<usize, (Abrupt, usize)> {
        let registers = usize::from(code.registers);
        let mut frame = self.vm.jit.buffers.pop().unwrap_or_default();
        frame.clear();
        frame.extend(
            self.vm.stack[base..base + registers]
                .iter()
                .map(|v| v.bits()),
        );
        // Built-in loops the hooks reach must not collect.
        self.vm_clear_safe_site();
        let mut ctx = JitCtx {
            agent: self,
            code,
            pending: None,
        };
        let hooks = hooks();
        let exit = compiled.run(entry, &mut frame, scratch, &mut ctx, &hooks);
        let pending = ctx.pending.take();
        for (slot, &bits) in self.vm.stack[base..base + registers].iter_mut().zip(&frame) {
            *slot = Value::from_raw(bits);
        }
        self.vm.jit.buffers.push(frame);
        let exit = match exit {
            Ok(pc) => pc as usize,
            // The code checks its own layout; this cannot happen.
            Err(_) => return Ok(0),
        };
        match pending {
            Some(abrupt) => Err((abrupt, exit)),
            None => Ok(exit),
        }
    }
}
