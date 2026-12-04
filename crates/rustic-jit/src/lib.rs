//! Rustic's JavaScript JIT (PERF-03 baseline tier, PERF-04 optimizing
//! tier), in safe Rust.
//!
//! The JIT does not know `rustic-js` types. The engine translates each
//! bytecode function into a list of [`Insn`]s, one per bytecode op and at
//! the same index, so a JIT program counter *is* a bytecode program
//! counter. Ops the JIT does not compile become [`Insn::Exit`]: generated
//! code stops there and hands the frame back to the interpreter, which
//! runs the op and may re-enter the code at a later entry point.
//!
//! Generated code works on a copy of the interpreter frame's registers
//! (`frame`, one NaN-boxed `u64` per register, ADR 0015) and writes every
//! register it changed back into that copy before it returns. It returns
//! the bytecode `pc` at which the interpreter continues. Anything complex
//! (property access, environment slots, globals, non-number operators)
//! is a call to a typed hook the engine supplies; a hook that throws
//! returns [`HOOK_FAILED`] and the code returns `pc + 1` of the throwing
//! op (the interpreter's convention for "the op at `pc - 1` threw").
//!
//! Two tiers produce code through one macro assembler ([`masm`]) for
//! x86-64 and AArch64:
//!
//! - [`baseline`]: one template per op over the frame in memory, number
//!   fast paths inline, type feedback recorded in the scratch buffer.
//! - [`opt`]: the optimizing tier (PERF-04), built on the baseline
//!   tier's type feedback.
//!
//! The executable pages and the call into them are `rustic-jit-mem`
//! (ADR 0117), the only `unsafe` code of the JIT.

pub mod asm;
pub mod baseline;
pub mod masm;
pub mod opt;
pub mod value;

pub use rustic_jit_mem::{
    Abi, Arch, CallError, HOOK_FAILED, Hook, MemError, Unavailable, availability,
    disable_for_process, native_target,
};
use rustic_jit_mem::{ExecutableCode, Layout};

use crate::asm::AsmError;
use crate::masm::Masm;

/// A bytecode register.
pub type Reg = u16;

/// Binary operators the JIT knows (the engine's `in` and `instanceof`
/// become [`Insn::Exit`]). The discriminant is what the
/// [`HOOK_BINARY`] hook receives as its first operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `**`
    Exp,
    /// `<<`
    Shl,
    /// `>>`
    Sar,
    /// `>>>`
    Shr,
    /// `&`
    BitAnd,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `==`
    Eq,
    /// `!=`
    NotEq,
    /// `===`
    StrictEq,
    /// `!==`
    StrictNotEq,
    /// `<`
    Lt,
    /// `<=`
    LtEq,
    /// `>`
    Gt,
    /// `>=`
    GtEq,
}

impl BinOp {
    /// Every operator, in discriminant order.
    pub const ALL: [BinOp; 20] = [
        BinOp::Add,
        BinOp::Sub,
        BinOp::Mul,
        BinOp::Div,
        BinOp::Rem,
        BinOp::Exp,
        BinOp::Shl,
        BinOp::Sar,
        BinOp::Shr,
        BinOp::BitAnd,
        BinOp::BitOr,
        BinOp::BitXor,
        BinOp::Eq,
        BinOp::NotEq,
        BinOp::StrictEq,
        BinOp::StrictNotEq,
        BinOp::Lt,
        BinOp::LtEq,
        BinOp::Gt,
        BinOp::GtEq,
    ];

    /// The operator a hook operand names.
    pub fn from_code(code: u64) -> Option<BinOp> {
        usize::try_from(code)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }

    /// The comparison on two Numbers, for relational and equality
    /// operators (on Numbers `==` and `===` agree).
    pub fn number_condition(self) -> Option<masm::FCond> {
        Some(match self {
            BinOp::Lt => masm::FCond::Lt,
            BinOp::LtEq => masm::FCond::Le,
            BinOp::Gt => masm::FCond::Gt,
            BinOp::GtEq => masm::FCond::Ge,
            BinOp::Eq | BinOp::StrictEq => masm::FCond::Eq,
            BinOp::NotEq | BinOp::StrictNotEq => masm::FCond::Ne,
            _ => return None,
        })
    }

    /// The 32-bit operation of a bitwise operator.
    pub fn int_op(self) -> Option<masm::IOp> {
        Some(match self {
            BinOp::Shl => masm::IOp::Shl,
            BinOp::Sar => masm::IOp::Sar,
            BinOp::Shr => masm::IOp::Shr,
            BinOp::BitAnd => masm::IOp::And,
            BinOp::BitOr => masm::IOp::Or,
            BinOp::BitXor => masm::IOp::Xor,
            _ => return None,
        })
    }

    /// The double operation of an arithmetic operator.
    pub fn float_op(self) -> Option<masm::FOp> {
        Some(match self {
            BinOp::Add => masm::FOp::Add,
            BinOp::Sub => masm::FOp::Sub,
            BinOp::Mul => masm::FOp::Mul,
            BinOp::Div => masm::FOp::Div,
            _ => return None,
        })
    }
}

/// Unary operators the JIT knows. The discriminant is what the
/// [`HOOK_UNARY`] hook receives as its first operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UnOp {
    /// `-`
    Neg,
    /// `+` (ToNumber)
    Plus,
    /// `!`
    Not,
    /// `~`
    BitNot,
    /// ToNumeric
    ToNumeric,
    /// `x + 1`
    Inc,
    /// `x - 1`
    Dec,
}

impl UnOp {
    /// Every operator, in discriminant order.
    pub const ALL: [UnOp; 7] = [
        UnOp::Neg,
        UnOp::Plus,
        UnOp::Not,
        UnOp::BitNot,
        UnOp::ToNumeric,
        UnOp::Inc,
        UnOp::Dec,
    ];

    /// The operator a hook operand names.
    pub fn from_code(code: u64) -> Option<UnOp> {
        usize::try_from(code)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }
}

/// The right operand of a binary operator: a register or a small integer
/// literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operand {
    /// A register.
    Reg(Reg),
    /// An integer literal, as a Number.
    Int(i32),
}

/// An operand of an engine hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arg {
    /// A register's value.
    Reg(Reg),
    /// A constant.
    Imm(u64),
}

/// One bytecode op as the JIT sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Insn {
    /// `dst = value` as a Number.
    Int {
        /// Destination.
        dst: Reg,
        /// The integer.
        value: i32,
    },
    /// `dst = bits` (a constant the code keeps alive).
    Const {
        /// Destination.
        dst: Reg,
        /// The value's bits.
        bits: u64,
    },
    /// `dst = undefined`.
    Undefined {
        /// Destination.
        dst: Reg,
    },
    /// `dst = src`.
    Move {
        /// Destination.
        dst: Reg,
        /// Source.
        src: Reg,
    },
    /// `dst = op src`.
    Unary {
        /// Operator.
        op: UnOp,
        /// Destination.
        dst: Reg,
        /// Operand.
        src: Reg,
    },
    /// `dst = a op b`.
    Binary {
        /// Operator.
        op: BinOp,
        /// Destination.
        dst: Reg,
        /// Left operand.
        a: Reg,
        /// Right operand.
        b: Operand,
    },
    /// Jump.
    Jump {
        /// Target pc.
        target: u32,
    },
    /// Jump if ToBoolean(cond).
    JumpIfTrue {
        /// Condition.
        cond: Reg,
        /// Target pc.
        target: u32,
    },
    /// Jump unless ToBoolean(cond).
    JumpIfFalse {
        /// Condition.
        cond: Reg,
        /// Target pc.
        target: u32,
    },
    /// Jump unless `a op b` (a comparison) holds.
    JumpUnless {
        /// Comparison.
        op: BinOp,
        /// Left operand.
        a: Reg,
        /// Right operand.
        b: Operand,
        /// Target pc.
        target: u32,
    },
    /// Jump if `src` is null or undefined.
    JumpIfNullish {
        /// Tested register.
        src: Reg,
        /// Target pc.
        target: u32,
    },
    /// Jump unless `src` is undefined.
    JumpIfNotUndefined {
        /// Tested register.
        src: Reg,
        /// Target pc.
        target: u32,
    },
    /// Jump if `a` is the Number `value`.
    JumpIfInt {
        /// Tested register.
        a: Reg,
        /// The integer.
        value: i32,
        /// Target pc.
        target: u32,
    },
    /// Jump if `a === b`.
    JumpIfStrictEq {
        /// Left operand.
        a: Reg,
        /// Right operand.
        b: Reg,
        /// Target pc.
        target: u32,
    },
    /// A loop back edge to `target`: a safe point every
    /// [`LOOP_BUDGET`] iterations, where the code returns to the
    /// interpreter at this op.
    Loop {
        /// Loop header pc.
        target: u32,
    },
    /// Throw (by returning to the interpreter here) if `src` holds the
    /// uninitialized marker.
    CheckTdz {
        /// Tested register.
        src: Reg,
    },
    /// Call engine hook `index` (at least [`FIRST_ENGINE_HOOK`]); the
    /// result goes to `dst`. Hooks may run script (getters, proxies) and
    /// may throw.
    Hook {
        /// The hook.
        index: u16,
        /// Destination, if the op has one.
        dst: Option<Reg>,
        /// Operands.
        args: [Arg; 3],
    },
    /// A call: the interpreter performs it. The baseline tier records
    /// the callee for inlining.
    Call {
        /// The callee register.
        callee: Reg,
        /// Destination.
        dst: Reg,
        /// First argument register.
        args: Reg,
        /// Argument count.
        argc: u16,
    },
    /// `return src`: the interpreter performs it. Inlined callees return
    /// through it.
    Return {
        /// Returned register.
        src: Reg,
    },
    /// Anything else: return to the interpreter at this op.
    Exit,
}

impl Insn {
    /// Where this op may branch to besides the next op.
    pub fn target(&self) -> Option<u32> {
        match *self {
            Insn::Jump { target }
            | Insn::JumpIfTrue { target, .. }
            | Insn::JumpIfFalse { target, .. }
            | Insn::JumpUnless { target, .. }
            | Insn::JumpIfNullish { target, .. }
            | Insn::JumpIfNotUndefined { target, .. }
            | Insn::JumpIfInt { target, .. }
            | Insn::JumpIfStrictEq { target, .. }
            | Insn::Loop { target } => Some(target),
            _ => None,
        }
    }

    /// Whether generated code always leaves at this op, handing it to
    /// the interpreter.
    pub fn exits(&self) -> bool {
        matches!(self, Insn::Call { .. } | Insn::Return { .. } | Insn::Exit)
    }
}

/// A function as the JIT compiles it.
#[derive(Clone, Debug)]
pub struct Function {
    /// One instruction per bytecode op.
    pub insns: Vec<Insn>,
    /// Registers per frame.
    pub registers: u16,
    /// Declared parameters (registers `0..params`).
    pub params: u16,
    /// Extra pcs where the interpreter may enter the code (exception
    /// handler targets, generator resumption points); pc 0, loop headers
    /// and the ops after calls and exits are always entries.
    pub extra_entries: Vec<u32>,
}

/// The hook for a binary operator: `(op, a, b) -> value`.
pub const HOOK_BINARY: u16 = 0;
/// The hook for a unary operator: `(op, a, _) -> value`.
pub const HOOK_UNARY: u16 = 1;
/// ToBoolean: `(a, _, _) -> true or false` as values; never throws.
pub const HOOK_TRUTHY: u16 = 2;
/// The first hook index an engine may use for [`Insn::Hook`].
pub const FIRST_ENGINE_HOOK: u16 = 3;

/// Loop iterations between safe points.
pub const LOOP_BUDGET: u64 = 1024;

/// Scratch slot 0: loop iterations left before the next safe point.
pub const SCRATCH_BUDGET: usize = 0;

/// Feedback bit: a fast (Number) path ran.
pub const FEEDBACK_NUMBER: u64 = 1;
/// Feedback bit: a slow (hook) path ran.
pub const FEEDBACK_OTHER: u64 = 2;
/// The feedback of a call that saw more than one callee.
pub const FEEDBACK_MEGAMORPHIC: u64 = u64::MAX;

/// Which tier produced code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// PERF-03.
    Baseline,
    /// PERF-04.
    Optimizing,
}

/// Why a function was not compiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompileError {
    /// The executable boundary refused (see [`MemError`]).
    Mem(MemError),
    /// Assembling failed.
    Asm(AsmError),
    /// The function is too large or uses something the tier rejects.
    Unsupported(&'static str),
}

impl From<MemError> for CompileError {
    fn from(e: MemError) -> Self {
        CompileError::Mem(e)
    }
}

impl From<AsmError> for CompileError {
    fn from(e: AsmError) -> Self {
        CompileError::Asm(e)
    }
}

/// Finished code for one function, from either tier.
#[derive(Debug)]
pub struct Compiled {
    code: ExecutableCode,
    /// `(pc, entry index)`, sorted by pc.
    entries: Vec<(u32, u32)>,
    tier: Tier,
    scratch_slots: usize,
}

impl Compiled {
    /// Which tier made the code.
    pub fn tier(&self) -> Tier {
        self.tier
    }

    /// Bytes of machine code.
    pub fn code_len(&self) -> usize {
        self.code.code_len()
    }

    /// The scratch slots the code needs.
    pub fn scratch_slots(&self) -> usize {
        self.scratch_slots
    }

    /// The entry index for `pc`, if the code can start there.
    pub fn entry_for(&self, pc: u32) -> Option<usize> {
        self.entries
            .binary_search_by_key(&pc, |&(p, _)| p)
            .ok()
            .map(|i| self.entries[i].1 as usize)
    }

    /// Run from `entry` on `frame` (the registers) and `scratch`; returns
    /// the pc where the interpreter continues.
    pub fn run<C>(
        &self,
        entry: usize,
        frame: &mut [u64],
        scratch: &mut [u64],
        ctx: &mut C,
        hooks: &[Hook<C>],
    ) -> Result<u32, CallError> {
        let pc = self.code.call(entry, frame, scratch, ctx, hooks)?;
        // Generated code only ever returns a pc it was given.
        Ok(u32::try_from(pc).unwrap_or(u32::MAX))
    }
}

/// Machine code and its entries as `(pc, code offset)`.
pub type Generated = (Vec<u8>, Vec<(u32, u32)>);

/// Emit code with the macro assembler for `arch` and `abi` and return the
/// bytes; `emit` returns `(pc, code offset)` for every entry.
pub fn generate(
    arch: Arch,
    abi: Abi,
    emit: impl FnOnce(&mut dyn Masm) -> Result<Vec<(u32, u32)>, CompileError>,
) -> Result<Generated, CompileError> {
    Ok(match arch {
        Arch::X64 => {
            let mut m = masm::x64::X64Masm::new(abi == Abi::Win64);
            let entries = emit(&mut m)?;
            (m.finish()?, entries)
        }
        Arch::Arm64 => {
            let mut m = masm::arm64::Arm64Masm::new();
            let entries = emit(&mut m)?;
            (m.finish()?, entries)
        }
    })
}

/// Assemble for the host and map the result.
fn assemble(
    tier: Tier,
    frame_slots: usize,
    scratch_slots: usize,
    emit: impl FnOnce(&mut dyn Masm) -> Result<Vec<(u32, u32)>, CompileError>,
) -> Result<Compiled, CompileError> {
    let (arch, abi) = availability().map_err(|e| CompileError::Mem(MemError::Unavailable(e)))?;
    let (bytes, mut offsets) = generate(arch, abi, emit)?;
    offsets.sort_unstable();
    offsets.dedup_by_key(|&mut (pc, _)| pc);
    let code_offsets: Vec<u32> = offsets.iter().map(|&(_, off)| off).collect();
    let entries = offsets
        .iter()
        .enumerate()
        .map(|(i, &(pc, _))| (pc, i as u32))
        .collect();
    let code = ExecutableCode::new(
        &bytes,
        &code_offsets,
        Layout {
            frame_slots,
            scratch_slots,
        },
    )?;
    Ok(Compiled {
        code,
        entries,
        tier,
        scratch_slots,
    })
}

#[cfg(test)]
mod tests;
