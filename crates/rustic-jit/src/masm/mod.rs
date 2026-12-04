//! The macro assembler both tiers generate code through: one interface,
//! implemented once for x86-64 ([`x64`]) and once for AArch64 ([`arm64`]),
//! so the baseline and optimizing code generators are written once.
//!
//! Registers are small indices into per-architecture tables:
//! [`G`] general-purpose and [`F`] floating-point, all caller-saved (a
//! hook call clobbers every one of them). Each implementation keeps a
//! couple of internal temporaries out of those tables. Three registers are
//! pinned for the whole run: the frame base, the scratch base and the hook
//! environment of the `rustic-jit-mem` code contract, plus a fourth
//! holding [`crate::value::FIRST_TAG`] for the Number check.

use crate::asm::{AsmError, Label};

pub mod arm64;
pub mod x64;

/// A general-purpose register by index; `G(0)` receives hook results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct G(pub u8);

/// A floating-point register by index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct F(pub u8);

/// Integer comparisons (64-bit unless stated).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ICond {
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
    /// Unsigned below.
    Lo,
    /// Unsigned at or above.
    Hs,
    /// Signed less.
    Lt,
    /// Signed greater or equal.
    Ge,
    /// Signed less or equal.
    Le,
    /// Signed greater.
    Gt,
}

/// Floating-point comparisons with IEEE semantics: the plain conditions
/// are false for NaN operands, the `Not` ones (and `Ne`) true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FCond {
    /// `a < b`
    Lt,
    /// `a <= b`
    Le,
    /// `a > b`
    Gt,
    /// `a >= b`
    Ge,
    /// `a == b`
    Eq,
    /// `!(a == b)`
    Ne,
    /// `!(a < b)`
    NotLt,
    /// `!(a <= b)`
    NotLe,
    /// `!(a > b)`
    NotGt,
    /// `!(a >= b)`
    NotGe,
}

impl FCond {
    /// The condition that holds exactly when this one does not.
    pub fn negate(self) -> FCond {
        match self {
            FCond::Lt => FCond::NotLt,
            FCond::Le => FCond::NotLe,
            FCond::Gt => FCond::NotGt,
            FCond::Ge => FCond::NotGe,
            FCond::Eq => FCond::Ne,
            FCond::Ne => FCond::Eq,
            FCond::NotLt => FCond::Lt,
            FCond::NotLe => FCond::Le,
            FCond::NotGt => FCond::Gt,
            FCond::NotGe => FCond::Ge,
        }
    }

    /// Evaluate on two doubles (constant folding and tests).
    pub fn holds(self, a: f64, b: f64) -> bool {
        match self {
            FCond::Lt => a < b,
            FCond::Le => a <= b,
            FCond::Gt => a > b,
            FCond::Ge => a >= b,
            FCond::Eq => a == b,
            FCond::Ne => a != b,
            FCond::NotLt => a.partial_cmp(&b).is_none_or(|o| o.is_ge()),
            FCond::NotLe => a.partial_cmp(&b).is_none_or(|o| o.is_gt()),
            FCond::NotGt => a.partial_cmp(&b).is_none_or(|o| o.is_le()),
            FCond::NotGe => a.partial_cmp(&b).is_none_or(|o| o.is_lt()),
        }
    }
}

/// 32-bit integer operations; results are zero-extended to 64 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IOp {
    /// Wrapping add.
    Add,
    /// Wrapping subtract.
    Sub,
    /// Wrapping multiply.
    Mul,
    /// And.
    And,
    /// Or.
    Or,
    /// Exclusive or.
    Xor,
    /// Shift left by `b & 31`.
    Shl,
    /// Arithmetic shift right by `b & 31`.
    Sar,
    /// Logical shift right by `b & 31`.
    Shr,
}

/// Double operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
}

/// A hook operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    /// A frame register.
    Slot(u16),
    /// A constant.
    Imm(u64),
    /// A scratch slot.
    Scratch(u32),
}

/// The operations the code generators emit.
pub trait Masm {
    /// General-purpose registers available to code generators.
    fn gprs(&self) -> u8;
    /// Floating-point registers available to code generators.
    fn fprs(&self) -> u8;
    /// A new label.
    fn label(&mut self) -> Label;
    /// Bind a label here.
    fn bind(&mut self, label: Label);
    /// The current code offset.
    fn offset(&self) -> u32;
    /// Emit the prologue (offset 0) and the shared epilogue.
    fn prologue(&mut self);
    /// Mark an entry point (an ARM64 `bti j` landing pad).
    fn entry(&mut self);
    /// `g = frame[slot]`.
    fn load_slot(&mut self, g: G, slot: u16);
    /// `frame[slot] = g`.
    fn store_slot(&mut self, slot: u16, g: G);
    /// `g = scratch[index]`.
    fn load_scratch(&mut self, g: G, index: u32);
    /// `scratch[index] = g`.
    fn store_scratch(&mut self, index: u32, g: G);
    /// `scratch[index] |= bits`.
    fn or_scratch(&mut self, index: u32, bits: u8);
    /// Branch if `--scratch[index] == 0`.
    fn dec_scratch_branch_zero(&mut self, index: u32, label: Label);
    /// `g = value`.
    fn mov_imm(&mut self, g: G, value: u64);
    /// `dst = src`.
    fn mov(&mut self, dst: G, src: G);
    /// `dst = src`.
    fn fmov(&mut self, dst: F, src: F);
    /// Branch if `a cond b` (64-bit).
    fn br_cmp(&mut self, a: G, b: G, cond: ICond, label: Label);
    /// Branch if `a cond value` (64-bit).
    fn br_cmp_imm(&mut self, a: G, value: u64, cond: ICond, label: Label);
    /// Branch if `a cond b` on the low 32 bits.
    fn br_cmp32(&mut self, a: G, b: G, cond: ICond, label: Label);
    /// Branch if `g` holds no Number.
    fn br_not_number(&mut self, g: G, label: Label);
    /// Branch if `g` holds a Number.
    fn br_number(&mut self, g: G, label: Label);
    /// Branch if the top 16 bits of `g` are `tag`.
    fn br_tag(&mut self, g: G, tag: u16, label: Label);
    /// Branch if `g` holds +0 or -0 (the Number bits with the sign
    /// ignored are zero).
    fn br_zero_number(&mut self, g: G, label: Label);
    /// Jump.
    fn jump(&mut self, label: Label);
    /// `g ^= value` (64-bit).
    fn xor_imm(&mut self, g: G, value: u64);
    /// `dst = a op b` on 32 bits.
    fn op32(&mut self, op: IOp, dst: G, a: G, b: G);
    /// `dst = a op b` on 32 bits for `Add`, `Sub` or `Mul`, branching to
    /// `overflow` (with `dst` unspecified) on signed overflow.
    fn op32_checked(&mut self, op: IOp, dst: G, a: G, b: G, overflow: Label);
    /// `dst = !a` on 32 bits.
    fn not32(&mut self, dst: G, a: G);
    /// `dst = a % b` for `a >= 0` and `b > 0` (32-bit); may clobber
    /// `G(0)` and `G(2)`.
    fn rem32(&mut self, dst: G, a: G, b: G);
    /// `f = from_bits(g)`.
    fn to_f(&mut self, f: F, g: G);
    /// `g = to_bits(f)`.
    fn f_to_bits(&mut self, g: G, f: F);
    /// `g = to_bits(f)` with NaN canonicalized (a Number value).
    fn f_to_value(&mut self, g: G, f: F);
    /// `dst = a op b`.
    fn fop(&mut self, op: FOp, dst: F, a: F, b: F);
    /// Branch if `a cond b`.
    fn br_fcmp(&mut self, a: F, b: F, cond: FCond, label: Label);
    /// `g = trunc(f)` as a 64-bit integer whose low 32 bits are
    /// ToInt32(f); branch to `fail` where the truncation does not fit
    /// (and, on x86-64, for NaN).
    fn trunc_or(&mut self, g: G, f: F, fail: Label);
    /// `g = f` as a sign-extended 32-bit integer if `f` is integral and
    /// in the int32 range (-0 counts as 0); otherwise branch to `fail`.
    fn exact_i32_or(&mut self, g: G, f: F, fail: Label);
    /// `f = g` read as a signed 32-bit integer.
    fn i32_to_f(&mut self, f: F, g: G);
    /// `f = g` read as an unsigned 32-bit integer.
    fn u32_to_f(&mut self, f: F, g: G);
    /// Call hook `index` with three operands; the result lands in `G(0)`.
    fn call_hook(&mut self, index: u16, args: [Src; 3]);
    /// Return `pc` to the caller.
    fn exit(&mut self, pc: u32);
    /// Finish: resolve labels and return the code.
    fn finish(self) -> Result<Vec<u8>, AsmError>
    where
        Self: Sized;
}
