//! Safe-Rust WebAssembly execution acceleration tier (`wasm.accelerate`).
//!
//! Compiles validated function bodies on demand into a compact, flat bytecode
//! stream ([`CompiledFunction`]) with:
//! - pre-resolved flat branch targets (eliminating structured control-frame
//!   stack pushes/pops for `block`, `loop`, `if`, `else`, `end`, `br`, `br_if`,
//!   `br_table`, and `br_on_*`),
//! - compile-time maximum operand-stack depth and control-depth analysis for
//!   one-shot frame reservation instead of per-push limit/reserve checks,
//! - direct unboxed numeric fast paths for hot `i32`/`i64`/`f32`/`f64`
//!   operations with bit-exact IEEE-754 NaN canonicalization,
//! - direct cached memory-0 load/store paths avoiding per-access `RefCell`
//!   borrows,
//! - peephole-fused superinstructions (loop increments, local-compare-and-branch,
//!   local arithmetic, and local-indexed loads) guarded by branch-target bitmaps,
//! - amortized cancellation polling with exact work-budget accounting, and
//! - zero-duplication delegation to [`machine::Machine`] for rare/complex leaf
//!   instructions (SIMD, atomics, GC, bulk memory/tables, host dispatch) and
//!   automatic fallback to [`ExecutionTier::Reference`] when tight budget
//!   headroom requires step-by-step boundary offsets.

use std::cell::RefCell;

use rustic_base::CancellationToken;

use super::exception;
use super::machine::{self, BoundaryValue, Machine};
use super::*;
use crate::Immediate;
use crate::validate::numeric::{AtomicKind, atomic_access};

/// Polling cadence for [`CancellationToken`] inside straight-line accelerated
/// code. Backward branches and function calls also poll immediately.
const CANCEL_POLL_INTERVAL: u32 = 1024;

/// Maximum local count for which a pre-zeroed template slice is cached on
/// [`CompiledFunction`]. Larger local frames initialize lazily from groups.
const INLINE_ZERO_LOCALS_LIMIT: usize = 64;

/// Minimum budget headroom required to enter the accelerated tier without
/// delegating directly to the deterministic reference interpreter for exact
/// step-level boundary offsets.
const MIN_ACCEL_CONTROL_FRAMES: usize = 64;
const MIN_ACCEL_VALUES: usize = 256;
const MIN_ACCEL_WORK: usize = 256;

/// Pre-resolved target of a structured branch or exception catch clause.
#[derive(Clone, Copy, Debug)]
struct BranchTarget {
    pc: u32,
    keep: u16,
    drop: u16,
    pop_tries: u16,
}

#[derive(Clone, Copy, Debug)]
struct OpMeta {
    offset: u32,
}

#[derive(Clone, Debug)]
struct CompiledTryCatch {
    tag: Option<u32>,
    reference: bool,
    target: BranchTarget,
}

#[derive(Clone, Debug)]
struct CompiledTryTable {
    params: usize,
    catches: Vec<CompiledTryCatch>,
}

/// Compact flat bytecode instruction for the accelerated execution tier.
#[derive(Clone, Copy, Debug)]
enum Op {
    // Control flow & calls
    Unreachable,
    Return,
    BrSimple(u32),
    Br(u32),
    BrIfSimple(u32),
    BrIf(u32),
    BrIfZeroSimple(u32),
    BrTable(u32),
    BrOnNull(u32),
    BrOnNonNull(u32),
    BrOnCast { target: u32, orig_pc: u32 },
    BrOnCastFail { target: u32, orig_pc: u32 },
    EnterTry(u32),
    LeaveTry,
    Throw(u32),
    ThrowRef,
    Call(u32),
    TailCall(u32),
    CallIndirect { ty: u32, table: u32 },
    TailCallIndirect { ty: u32, table: u32 },
    CallRef(u32),
    TailCallRef(u32),

    // Stack, locals, globals
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),

    // Constants
    I32Const(i32),
    I64Const(i64),
    F32Const(u32),
    F64Const(u64),

    // Fast i32 arithmetic & comparisons
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,

    // Fast i64 arithmetic & comparisons
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemS,
    I64RemU,
    I64And,
    I64Or,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rotl,
    I64Rotr,

    // Fast f32/f64 arithmetic & comparisons (with bit-exact NaN canonicalization)
    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,

    // Fast integer conversions
    I32WrapI64,
    I64ExtendI32S,
    I64ExtendI32U,

    // Fast memory-0 loads/stores (direct LinearMemory access without RefCell borrow)
    I32Load0(u64),
    I32Load8U0(u64),
    I32Load8S0(u64),
    I32Load16U0(u64),
    I32Load16S0(u64),
    I64Load0(u64),
    F32Load0(u64),
    F64Load0(u64),
    I32Store0(u64),
    I32Store80(u64),
    I32Store160(u64),
    I64Store0(u64),
    F32Store0(u64),
    F64Store0(u64),

    // Peephole-fused superinstructions
    LocalGetLocalGet(u32, u32),
    LocalGetI32Const(u32, i32),
    LocalGetSetLocal(u32, u32),
    I32ConstSetLocal(u32, i32),
    I64ConstSetLocal(u32, i64),
    LocalGetI32AddConst(u32, i32),
    LocalGetI32SubConst(u32, i32),
    LocalGetI64AddConst(u32, i32),
    LocalGetI64SubConst(u32, i32),
    LocalGetI32AddConstSet { src: u16, dst: u16, imm: i32 },
    LocalGetI32AddConstTee { src: u16, dst: u16, imm: i32 },
    LocalGetI64AddConstSet { src: u16, dst: u16, imm: i32 },
    LocalGetLocalGetI32Add(u32, u32),
    LocalGetLocalGetI32Sub(u32, u32),
    LocalGetLocalGetI32Mul(u32, u32),
    LocalGetLocalGetI64Add(u32, u32),
    LocalGetI32Load0 { local: u32, offset: u32 },
    LocalGetI32Load8U0 { local: u32, offset: u32 },
    LocalGetF64Load0 { local: u32, offset: u32 },
    I32LtSBrIf(u32),
    I32LeSBrIf(u32),
    I32GtSBrIf(u32),
    I32GeSBrIf(u32),
    I32LtUBrIf(u32),
    I32GeUBrIf(u32),
    I32EqBrIf(u32),
    I32NeBrIf(u32),
    I32EqzBrIf(u32),
    I32LtSBrIfZero(u32),
    I32LeSBrIfZero(u32),
    I32GtSBrIfZero(u32),
    I32GeSBrIfZero(u32),
    I32EqzBrIfZero(u32),
    LocalGetLocalGetI32LtSBrIf { a: u16, b: u16, target: u32 },
    LocalGetLocalGetI32LtUBrIf { a: u16, b: u16, target: u32 },
    LocalGetLocalGetI32LeSBrIf { a: u16, b: u16, target: u32 },
    LocalGetLocalGetI32GeSBrIf { a: u16, b: u16, target: u32 },
    LocalGetI32ConstLtSBrIf { local: u16, imm: i16, target: u32 },
    LocalGetI32ConstGeSBrIf { local: u16, imm: i16, target: u32 },
    LocalGetI64EqzBrIfZero { local: u32, target: u32 },

    // Generic leaf instruction delegated to Machine::step without duplication.
    Slow(u32),
}

impl Op {
    /// Original WebAssembly instruction count represented by this op, used to
    /// preserve exact work-budget accounting across fused superinstructions.
    #[inline(always)]
    fn work_cost(self) -> usize {
        match self {
            Self::LocalGetLocalGet(..)
            | Self::LocalGetI32Const(..)
            | Self::LocalGetSetLocal(..)
            | Self::I32ConstSetLocal(..)
            | Self::I64ConstSetLocal(..)
            | Self::LocalGetI32Load0 { .. }
            | Self::LocalGetI32Load8U0 { .. }
            | Self::LocalGetF64Load0 { .. }
            | Self::I32LtSBrIf(_)
            | Self::I32LeSBrIf(_)
            | Self::I32GtSBrIf(_)
            | Self::I32GeSBrIf(_)
            | Self::I32LtUBrIf(_)
            | Self::I32GeUBrIf(_)
            | Self::I32EqBrIf(_)
            | Self::I32NeBrIf(_)
            | Self::I32EqzBrIf(_)
            | Self::I32LtSBrIfZero(_)
            | Self::I32LeSBrIfZero(_)
            | Self::I32GtSBrIfZero(_)
            | Self::I32GeSBrIfZero(_)
            | Self::I32EqzBrIfZero(_) => 2,
            Self::LocalGetI32AddConst(..)
            | Self::LocalGetI32SubConst(..)
            | Self::LocalGetI64AddConst(..)
            | Self::LocalGetI64SubConst(..)
            | Self::LocalGetLocalGetI32Add(..)
            | Self::LocalGetLocalGetI32Sub(..)
            | Self::LocalGetLocalGetI32Mul(..)
            | Self::LocalGetLocalGetI64Add(..)
            | Self::LocalGetI64EqzBrIfZero { .. } => 3,
            Self::LocalGetI32AddConstSet { .. }
            | Self::LocalGetI32AddConstTee { .. }
            | Self::LocalGetI64AddConstSet { .. }
            | Self::LocalGetLocalGetI32LtSBrIf { .. }
            | Self::LocalGetLocalGetI32LtUBrIf { .. }
            | Self::LocalGetLocalGetI32LeSBrIf { .. }
            | Self::LocalGetLocalGetI32GeSBrIf { .. }
            | Self::LocalGetI32ConstLtSBrIf { .. }
            | Self::LocalGetI32ConstGeSBrIf { .. } => 4,
            _ => 1,
        }
    }
}

/// Lazily compiled accelerated bytecode for one local function.
pub(super) struct CompiledFunction {
    ops: Vec<Op>,
    meta: Vec<OpMeta>,
    branch_targets: Vec<BranchTarget>,
    branch_tables: Vec<Vec<BranchTarget>>,
    try_tables: Vec<CompiledTryTable>,
    params: usize,
    locals: usize,
    results: usize,
    zero_locals: Option<Vec<Slot>>,
    max_stack: usize,
    max_control_depth: usize,
}

enum PatchSite {
    OpBrSimple(usize),
    OpBrIfSimple(usize),
    BranchTarget(usize),
    BranchTableEntry(usize, usize),
    TryCatchTarget(usize, usize),
}

struct CompileBlock {
    height: usize,
    params: usize,
    results: usize,
    is_loop: bool,
    is_try: bool,
    outer_unreachable: bool,
    loop_pc: u32,
    pending_end: Vec<PatchSite>,
    if_skip: Option<usize>,
    else_skip: Option<usize>,
}

/// Compile a validated [`PreparedFunction`] into a [`CompiledFunction`].
/// Returns `None` if memory reservation fails or any bytecode index exceeds
/// compact bounds, in which case callers fall back cleanly to the reference
/// interpreter.
pub(super) fn compile_function(
    executable: &Executable<'_, '_>,
    prepared: &PreparedFunction<'_>,
    state: &State<'_>,
) -> Option<CompiledFunction> {
    let instructions = &prepared.function.instructions;
    let sig = executable.signature(prepared.function.type_index);
    let params = sig.params.len();
    let results = sig.results.len();
    let locals = prepared.locals;

    let mut ops = Vec::new();
    let mut meta = Vec::new();
    let mut branch_targets = Vec::new();
    let mut branch_tables: Vec<Vec<BranchTarget>> = Vec::new();
    let mut try_tables: Vec<CompiledTryTable> = Vec::new();
    ops.try_reserve(instructions.len()).ok()?;
    meta.try_reserve(instructions.len()).ok()?;

    let mut blocks = Vec::new();
    blocks.try_reserve(16).ok()?;
    blocks.push(CompileBlock {
        height: 0,
        params,
        results,
        is_loop: false,
        is_try: false,
        outer_unreachable: false,
        loop_pc: 0,
        pending_end: Vec::new(),
        if_skip: None,
        else_skip: None,
    });

    let mut cur_height: usize = 0;
    let mut max_stack: usize = params.max(results);
    let mut max_control_depth: usize = 1;
    let mut unreachable_code = false;
    let mut target_pcs: Vec<usize> = Vec::new();

    let emit = |ops: &mut Vec<Op>,
                meta: &mut Vec<OpMeta>,
                op: Op,
                offset: usize,
                _orig_pc: usize|
     -> Option<usize> {
        let idx = ops.len();
        ops.try_reserve(1).ok()?;
        meta.try_reserve(1).ok()?;
        ops.push(op);
        meta.push(OpMeta {
            offset: u32::try_from(offset).ok()?,
        });
        Some(idx)
    };

    let compute_branch = |blocks: &[CompileBlock],
                          depth: u32,
                          stack_height: usize,
                          skip_innermost: bool|
     -> Option<(usize, BranchTarget, bool)> {
        let len = blocks.len();
        let offset_from_top = depth as usize + usize::from(skip_innermost);
        let target_idx = len.checked_sub(1 + offset_from_top)?;
        let target = &blocks[target_idx];
        let arity = if target.is_loop {
            target.params
        } else {
            target.results
        };
        let drop = stack_height.checked_sub(target.height + arity)?;
        let start_try_scan = if target.is_loop {
            target_idx + 1
        } else {
            target_idx
        };
        let end_try_scan = if skip_innermost { len - 1 } else { len };
        let pop_tries = blocks[start_try_scan..end_try_scan]
            .iter()
            .filter(|b| b.is_try)
            .count();
        let bt = BranchTarget {
            pc: target.loop_pc,
            keep: u16::try_from(arity).ok()?,
            drop: u16::try_from(drop).ok()?,
            pop_tries: u16::try_from(pop_tries).ok()?,
        };
        Some((target_idx, bt, target.is_loop))
    };

    let heap = state.heap.borrow();
    let has_mem0 = !state.memories.is_empty();

    for (orig_pc, instr) in instructions.iter().enumerate() {
        let offset = instr.offset;
        match (instr.opcode, &instr.immediate) {
            (Opcode::Core(0x00), _) => {
                if !unreachable_code {
                    emit(&mut ops, &mut meta, Op::Unreachable, offset, orig_pc)?;
                    unreachable_code = true;
                }
            }
            (Opcode::Core(0x01), _) => {
                // `nop` — skip emitting unless it's a control boundary.
            }
            (Opcode::Core(0x02), Immediate::Block(block)) => {
                let (b_params, b_results) = executable.block_arity(*block);
                let height = if unreachable_code {
                    0
                } else {
                    cur_height.checked_sub(b_params)?
                };
                blocks.try_reserve(1).ok()?;
                blocks.push(CompileBlock {
                    height,
                    params: b_params,
                    results: b_results,
                    is_loop: false,
                    is_try: false,
                    outer_unreachable: unreachable_code,
                    loop_pc: 0,
                    pending_end: Vec::new(),
                    if_skip: None,
                    else_skip: None,
                });
                max_control_depth = max_control_depth.max(blocks.len());
            }
            (Opcode::Core(0x03), Immediate::Block(block)) => {
                let (b_params, b_results) = executable.block_arity(*block);
                let height = if unreachable_code {
                    0
                } else {
                    cur_height.checked_sub(b_params)?
                };
                let loop_pc = u32::try_from(ops.len()).ok()?;
                target_pcs.try_reserve(1).ok()?;
                target_pcs.push(ops.len());
                blocks.try_reserve(1).ok()?;
                blocks.push(CompileBlock {
                    height,
                    params: b_params,
                    results: b_results,
                    is_loop: true,
                    is_try: false,
                    outer_unreachable: unreachable_code,
                    loop_pc,
                    pending_end: Vec::new(),
                    if_skip: None,
                    else_skip: None,
                });
                max_control_depth = max_control_depth.max(blocks.len());
            }
            (Opcode::Core(0x04), Immediate::Block(block)) => {
                let (b_params, b_results) = executable.block_arity(*block);
                let (height, skip_idx) = if unreachable_code {
                    (0, None)
                } else {
                    cur_height = cur_height.checked_sub(1)?;
                    let h = cur_height.checked_sub(b_params)?;
                    let idx = emit(&mut ops, &mut meta, Op::BrIfZeroSimple(0), offset, orig_pc)?;
                    (h, Some(idx))
                };
                blocks.try_reserve(1).ok()?;
                blocks.push(CompileBlock {
                    height,
                    params: b_params,
                    results: b_results,
                    is_loop: false,
                    is_try: false,
                    outer_unreachable: unreachable_code,
                    loop_pc: 0,
                    pending_end: Vec::new(),
                    if_skip: skip_idx,
                    else_skip: None,
                });
                max_control_depth = max_control_depth.max(blocks.len());
            }
            (Opcode::Core(0x1f), Immediate::TryTable { block, catches }) => {
                let (b_params, b_results) = executable.block_arity(*block);
                let height = if unreachable_code {
                    0
                } else {
                    cur_height.checked_sub(b_params)?
                };
                blocks.try_reserve(1).ok()?;
                blocks.push(CompileBlock {
                    height,
                    params: b_params,
                    results: b_results,
                    is_loop: false,
                    is_try: true,
                    outer_unreachable: unreachable_code,
                    loop_pc: 0,
                    pending_end: Vec::new(),
                    if_skip: None,
                    else_skip: None,
                });
                max_control_depth = max_control_depth.max(blocks.len());
                if !unreachable_code {
                    let tt_idx = try_tables.len();
                    let mut compiled_catches = Vec::new();
                    compiled_catches.try_reserve_exact(catches.len()).ok()?;
                    for (c_idx, catch) in catches.iter().enumerate() {
                        let tag_params = catch
                            .tag
                            .map_or(0, |t| executable.tag_signature(t).params.len());
                        let pushed = tag_params + usize::from(catch.reference);
                        let stack_after = height.checked_add(pushed)?;
                        max_stack = max_stack.max(stack_after);
                        let (target_idx, bt, is_loop) =
                            compute_branch(&blocks, catch.label, stack_after, true)?;
                        compiled_catches.push(CompiledTryCatch {
                            tag: catch.tag,
                            reference: catch.reference,
                            target: bt,
                        });
                        if !is_loop {
                            blocks[target_idx].pending_end.try_reserve(1).ok()?;
                            blocks[target_idx]
                                .pending_end
                                .push(PatchSite::TryCatchTarget(tt_idx, c_idx));
                        }
                    }
                    try_tables.try_reserve(1).ok()?;
                    try_tables.push(CompiledTryTable {
                        params: b_params,
                        catches: compiled_catches,
                    });
                    emit(
                        &mut ops,
                        &mut meta,
                        Op::EnterTry(u32::try_from(tt_idx).ok()?),
                        offset,
                        orig_pc,
                    )?;
                }
            }
            (Opcode::Core(0x05), _) => {
                let else_skip = if !unreachable_code {
                    Some(emit(&mut ops, &mut meta, Op::BrSimple(0), offset, orig_pc)?)
                } else {
                    None
                };
                let else_pc = u32::try_from(ops.len()).ok()?;
                let frame = blocks.last_mut()?;
                if let Some(if_idx) = frame.if_skip.take() {
                    target_pcs.try_reserve(1).ok()?;
                    target_pcs.push(ops.len());
                    ops[if_idx] = Op::BrIfZeroSimple(else_pc);
                }
                frame.else_skip = else_skip;
                cur_height = frame.height + frame.params;
                unreachable_code = frame.outer_unreachable;
            }
            (Opcode::Core(0x0b), _) => {
                let frame = blocks.pop()?;
                if blocks.is_empty() {
                    // Function-level `end`
                    let end_pc = u32::try_from(ops.len()).ok()?;
                    target_pcs.try_reserve(1).ok()?;
                    target_pcs.push(ops.len());
                    patch_sites(
                        &frame.pending_end,
                        end_pc,
                        &mut ops,
                        &mut branch_targets,
                        &mut branch_tables,
                        &mut try_tables,
                    );
                    emit(&mut ops, &mut meta, Op::Return, offset, orig_pc)?;
                    break;
                }
                if frame.is_try && !unreachable_code {
                    emit(&mut ops, &mut meta, Op::LeaveTry, offset, orig_pc)?;
                }
                let end_pc = u32::try_from(ops.len()).ok()?;
                let needs_target = !frame.pending_end.is_empty()
                    || frame.if_skip.is_some()
                    || frame.else_skip.is_some();
                if needs_target {
                    target_pcs.try_reserve(1).ok()?;
                    target_pcs.push(ops.len());
                }
                if let Some(if_idx) = frame.if_skip {
                    ops[if_idx] = Op::BrIfZeroSimple(end_pc);
                }
                if let Some(else_idx) = frame.else_skip {
                    ops[else_idx] = Op::BrSimple(end_pc);
                }
                patch_sites(
                    &frame.pending_end,
                    end_pc,
                    &mut ops,
                    &mut branch_targets,
                    &mut branch_tables,
                    &mut try_tables,
                );
                cur_height = frame.height + frame.results;
                max_stack = max_stack.max(cur_height);
                unreachable_code = frame.outer_unreachable;
            }
            (Opcode::Core(0x0c), Immediate::Index(depth)) => {
                if !unreachable_code {
                    let (target_idx, bt, is_loop) =
                        compute_branch(&blocks, *depth, cur_height, false)?;
                    if bt.drop == 0 && bt.pop_tries == 0 {
                        let op_idx =
                            emit(&mut ops, &mut meta, Op::BrSimple(bt.pc), offset, orig_pc)?;
                        if !is_loop {
                            blocks[target_idx].pending_end.try_reserve(1).ok()?;
                            blocks[target_idx]
                                .pending_end
                                .push(PatchSite::OpBrSimple(op_idx));
                        }
                    } else {
                        let bt_idx = branch_targets.len();
                        branch_targets.try_reserve(1).ok()?;
                        branch_targets.push(bt);
                        emit(
                            &mut ops,
                            &mut meta,
                            Op::Br(u32::try_from(bt_idx).ok()?),
                            offset,
                            orig_pc,
                        )?;
                        if !is_loop {
                            blocks[target_idx].pending_end.try_reserve(1).ok()?;
                            blocks[target_idx]
                                .pending_end
                                .push(PatchSite::BranchTarget(bt_idx));
                        }
                    }
                    unreachable_code = true;
                }
            }
            (Opcode::Core(0x0d), Immediate::Index(depth)) => {
                if !unreachable_code {
                    cur_height = cur_height.checked_sub(1)?;
                    let (target_idx, bt, is_loop) =
                        compute_branch(&blocks, *depth, cur_height, false)?;
                    if bt.drop == 0 && bt.pop_tries == 0 {
                        let op_idx =
                            emit(&mut ops, &mut meta, Op::BrIfSimple(bt.pc), offset, orig_pc)?;
                        if !is_loop {
                            blocks[target_idx].pending_end.try_reserve(1).ok()?;
                            blocks[target_idx]
                                .pending_end
                                .push(PatchSite::OpBrIfSimple(op_idx));
                        }
                    } else {
                        let bt_idx = branch_targets.len();
                        branch_targets.try_reserve(1).ok()?;
                        branch_targets.push(bt);
                        emit(
                            &mut ops,
                            &mut meta,
                            Op::BrIf(u32::try_from(bt_idx).ok()?),
                            offset,
                            orig_pc,
                        )?;
                        if !is_loop {
                            blocks[target_idx].pending_end.try_reserve(1).ok()?;
                            blocks[target_idx]
                                .pending_end
                                .push(PatchSite::BranchTarget(bt_idx));
                        }
                    }
                }
            }
            (Opcode::Core(0x0e), Immediate::BranchTable { targets, default }) => {
                if !unreachable_code {
                    cur_height = cur_height.checked_sub(1)?;
                    let table_idx = branch_tables.len();
                    let mut entries = Vec::new();
                    entries.try_reserve_exact(targets.len() + 1).ok()?;
                    for (e_idx, &depth) in
                        targets.iter().chain(std::iter::once(default)).enumerate()
                    {
                        let (target_idx, bt, is_loop) =
                            compute_branch(&blocks, depth, cur_height, false)?;
                        entries.push(bt);
                        if !is_loop {
                            blocks[target_idx].pending_end.try_reserve(1).ok()?;
                            blocks[target_idx]
                                .pending_end
                                .push(PatchSite::BranchTableEntry(table_idx, e_idx));
                        }
                    }
                    branch_tables.try_reserve(1).ok()?;
                    branch_tables.push(entries);
                    emit(
                        &mut ops,
                        &mut meta,
                        Op::BrTable(u32::try_from(table_idx).ok()?),
                        offset,
                        orig_pc,
                    )?;
                    unreachable_code = true;
                }
            }
            (Opcode::Core(0x0f), _) => {
                if !unreachable_code {
                    emit(&mut ops, &mut meta, Op::Return, offset, orig_pc)?;
                    unreachable_code = true;
                }
            }
            (Opcode::Core(0x08), Immediate::Index(tag)) => {
                if !unreachable_code {
                    emit(&mut ops, &mut meta, Op::Throw(*tag), offset, orig_pc)?;
                    unreachable_code = true;
                }
            }
            (Opcode::Core(0x0a), _) => {
                if !unreachable_code {
                    emit(&mut ops, &mut meta, Op::ThrowRef, offset, orig_pc)?;
                    unreachable_code = true;
                }
            }
            (Opcode::Core(0x10), Immediate::Index(func)) => {
                if !unreachable_code {
                    let callee_sig = executable.function_signature(*func as usize);
                    cur_height = cur_height
                        .checked_sub(callee_sig.params.len())?
                        .checked_add(callee_sig.results.len())?;
                    max_stack = max_stack.max(cur_height);
                    emit(&mut ops, &mut meta, Op::Call(*func), offset, orig_pc)?;
                }
            }
            (Opcode::Core(0x12), Immediate::Index(func)) => {
                if !unreachable_code {
                    emit(&mut ops, &mut meta, Op::TailCall(*func), offset, orig_pc)?;
                    unreachable_code = true;
                }
            }
            (op @ Opcode::Core(0x11 | 0x13), Immediate::Indices(ty, table)) => {
                if !unreachable_code {
                    if op == Opcode::Core(0x11) {
                        let callee_sig = executable.signature(*ty);
                        cur_height = cur_height
                            .checked_sub(callee_sig.params.len() + 1)?
                            .checked_add(callee_sig.results.len())?;
                        max_stack = max_stack.max(cur_height);
                        emit(
                            &mut ops,
                            &mut meta,
                            Op::CallIndirect {
                                ty: *ty,
                                table: *table,
                            },
                            offset,
                            orig_pc,
                        )?;
                    } else {
                        emit(
                            &mut ops,
                            &mut meta,
                            Op::TailCallIndirect {
                                ty: *ty,
                                table: *table,
                            },
                            offset,
                            orig_pc,
                        )?;
                        unreachable_code = true;
                    }
                }
            }
            (op @ Opcode::Core(0x14 | 0x15), Immediate::Index(ty)) => {
                if !unreachable_code {
                    if op == Opcode::Core(0x14) {
                        let callee_sig = executable.signature(*ty);
                        cur_height = cur_height
                            .checked_sub(callee_sig.params.len() + 1)?
                            .checked_add(callee_sig.results.len())?;
                        max_stack = max_stack.max(cur_height);
                        emit(&mut ops, &mut meta, Op::CallRef(*ty), offset, orig_pc)?;
                    } else {
                        emit(&mut ops, &mut meta, Op::TailCallRef(*ty), offset, orig_pc)?;
                        unreachable_code = true;
                    }
                }
            }
            (Opcode::Core(0xd5), Immediate::Index(depth)) => {
                if !unreachable_code {
                    // br_on_null: if null, pop ref (height - 1) and branch; else keep ref (height).
                    let branch_h = cur_height.checked_sub(1)?;
                    let (target_idx, bt, is_loop) =
                        compute_branch(&blocks, *depth, branch_h, false)?;
                    let bt_idx = branch_targets.len();
                    branch_targets.try_reserve(1).ok()?;
                    branch_targets.push(bt);
                    emit(
                        &mut ops,
                        &mut meta,
                        Op::BrOnNull(u32::try_from(bt_idx).ok()?),
                        offset,
                        orig_pc,
                    )?;
                    if !is_loop {
                        blocks[target_idx].pending_end.try_reserve(1).ok()?;
                        blocks[target_idx]
                            .pending_end
                            .push(PatchSite::BranchTarget(bt_idx));
                    }
                }
            }
            (Opcode::Core(0xd6), Immediate::Index(depth)) => {
                if !unreachable_code {
                    // br_on_non_null: if non-null, branch keeping ref (height); else pop ref (height - 1).
                    let (target_idx, bt, is_loop) =
                        compute_branch(&blocks, *depth, cur_height, false)?;
                    let bt_idx = branch_targets.len();
                    branch_targets.try_reserve(1).ok()?;
                    branch_targets.push(bt);
                    emit(
                        &mut ops,
                        &mut meta,
                        Op::BrOnNonNull(u32::try_from(bt_idx).ok()?),
                        offset,
                        orig_pc,
                    )?;
                    if !is_loop {
                        blocks[target_idx].pending_end.try_reserve(1).ok()?;
                        blocks[target_idx]
                            .pending_end
                            .push(PatchSite::BranchTarget(bt_idx));
                    }
                    cur_height = cur_height.checked_sub(1)?;
                }
            }
            (Opcode::Gc(code @ (24 | 25)), Immediate::BranchCast { label, .. }) => {
                if !unreachable_code {
                    let (target_idx, bt, is_loop) =
                        compute_branch(&blocks, *label, cur_height, false)?;
                    let bt_idx = branch_targets.len();
                    branch_targets.try_reserve(1).ok()?;
                    branch_targets.push(bt);
                    let orig = u32::try_from(orig_pc).ok()?;
                    let target = u32::try_from(bt_idx).ok()?;
                    let op = if code == 24 {
                        Op::BrOnCast {
                            target,
                            orig_pc: orig,
                        }
                    } else {
                        Op::BrOnCastFail {
                            target,
                            orig_pc: orig,
                        }
                    };
                    emit(&mut ops, &mut meta, op, offset, orig_pc)?;
                    if !is_loop {
                        blocks[target_idx].pending_end.try_reserve(1).ok()?;
                        blocks[target_idx]
                            .pending_end
                            .push(PatchSite::BranchTarget(bt_idx));
                    }
                }
            }
            _ => {
                if unreachable_code {
                    continue;
                }
                let (pops, pushes) = leaf_stack_effect(instr, &heap)?;
                cur_height = cur_height.checked_sub(pops)?.checked_add(pushes)?;
                max_stack = max_stack.max(cur_height);
                let op = lower_leaf(instr, orig_pc, has_mem0)?;
                emit(&mut ops, &mut meta, op, offset, orig_pc)?;
            }
        }
    }

    // Pass 2: Peephole fusion across non-target boundaries, then remap all PCs.
    let mut is_target = vec![false; ops.len() + 1];
    for &pc in &target_pcs {
        if pc < is_target.len() {
            is_target[pc] = true;
        }
    }
    let (fused_ops, fused_meta, remap) = peephole_fuse(&ops, &meta, &is_target)?;
    let remap_pc = |old: u32| -> u32 { remap[old as usize] };

    let mut ops = fused_ops;
    for op in &mut ops {
        match op {
            Op::BrSimple(t)
            | Op::BrIfSimple(t)
            | Op::BrIfZeroSimple(t)
            | Op::I32LtSBrIf(t)
            | Op::I32LeSBrIf(t)
            | Op::I32GtSBrIf(t)
            | Op::I32GeSBrIf(t)
            | Op::I32LtUBrIf(t)
            | Op::I32GeUBrIf(t)
            | Op::I32EqBrIf(t)
            | Op::I32NeBrIf(t)
            | Op::I32EqzBrIf(t)
            | Op::I32LtSBrIfZero(t)
            | Op::I32LeSBrIfZero(t)
            | Op::I32GtSBrIfZero(t)
            | Op::I32GeSBrIfZero(t)
            | Op::I32EqzBrIfZero(t)
            | Op::LocalGetLocalGetI32LtSBrIf { target: t, .. }
            | Op::LocalGetLocalGetI32LtUBrIf { target: t, .. }
            | Op::LocalGetLocalGetI32LeSBrIf { target: t, .. }
            | Op::LocalGetLocalGetI32GeSBrIf { target: t, .. }
            | Op::LocalGetI32ConstLtSBrIf { target: t, .. }
            | Op::LocalGetI32ConstGeSBrIf { target: t, .. }
            | Op::LocalGetI64EqzBrIfZero { target: t, .. } => {
                *t = remap_pc(*t);
            }
            _ => {}
        }
    }
    for bt in &mut branch_targets {
        bt.pc = remap_pc(bt.pc);
    }
    for table in &mut branch_tables {
        for bt in table {
            bt.pc = remap_pc(bt.pc);
        }
    }
    for tt in &mut try_tables {
        for catch in &mut tt.catches {
            catch.target.pc = remap_pc(catch.target.pc);
        }
    }

    let zero_locals = if locals <= INLINE_ZERO_LOCALS_LIMIT {
        let mut zeros = Vec::new();
        zeros.try_reserve_exact(locals).ok()?;
        for group in &prepared.function.locals {
            zeros.resize(
                zeros.len() + group.count as usize,
                Slot::zero(group.value_type),
            );
        }
        Some(zeros)
    } else {
        None
    };

    Some(CompiledFunction {
        ops,
        meta: fused_meta,
        branch_targets,
        branch_tables,
        try_tables,
        params,
        locals,
        results,
        zero_locals,
        max_stack,
        max_control_depth,
    })
}

fn patch_sites(
    sites: &[PatchSite],
    target_pc: u32,
    ops: &mut [Op],
    branch_targets: &mut [BranchTarget],
    branch_tables: &mut [Vec<BranchTarget>],
    try_tables: &mut [CompiledTryTable],
) {
    for site in sites {
        match *site {
            PatchSite::OpBrSimple(i) => ops[i] = Op::BrSimple(target_pc),
            PatchSite::OpBrIfSimple(i) => ops[i] = Op::BrIfSimple(target_pc),
            PatchSite::BranchTarget(i) => branch_targets[i].pc = target_pc,
            PatchSite::BranchTableEntry(t, e) => branch_tables[t][e].pc = target_pc,
            PatchSite::TryCatchTarget(t, c) => try_tables[t].catches[c].target.pc = target_pc,
        }
    }
}

fn leaf_stack_effect(instr: &Instruction, heap: &gc::Heap) -> Option<(usize, usize)> {
    if let Some((params, _result)) = effect(instr.opcode) {
        return Some((params.len(), 1));
    }
    match (instr.opcode, &instr.immediate) {
        (Opcode::Core(0x1a), _) => Some((1, 0)),
        (Opcode::Core(0x1b | 0x1c), _) => Some((3, 1)),
        (Opcode::Core(0x20 | 0x23 | 0x3f | 0xd0 | 0xd2), _) | (Opcode::Misc(16), _) => Some((0, 1)),
        (Opcode::Core(0x21 | 0x24), _) => Some((1, 0)),
        (
            Opcode::Core(0x22 | 0x25 | 0x28..=0x35 | 0x40 | 0xd1 | 0xd4)
            | Opcode::Simd(0x00..=0x0a | 0x5c | 0x5d),
            _,
        ) => Some((1, 1)),
        (Opcode::Core(0x26 | 0x36..=0x3e) | Opcode::Simd(0x0b | 0x58..=0x5b), _) => Some((2, 0)),
        (Opcode::Core(0xd3) | Opcode::Misc(15) | Opcode::Simd(0x54..=0x57), _) => Some((2, 1)),
        (Opcode::Misc(8 | 10 | 11 | 12 | 14 | 17), _) => Some((3, 0)),
        (Opcode::Misc(9 | 13), _) | (Opcode::Atomic(0x03), _) => Some((0, 0)),
        (Opcode::Atomic(code), _) => {
            let (_, _, kind) = atomic_access(code)?;
            Some(match kind {
                AtomicKind::Load => (1, 1),
                AtomicKind::Store => (2, 0),
                AtomicKind::Rmw(_) | AtomicKind::Notify => (2, 1),
                AtomicKind::Wait | AtomicKind::CompareExchange => (3, 1),
            })
        }
        (Opcode::Gc(0), Immediate::Index(ty)) => Some((heap.struct_fields(*ty).len(), 1)),
        (Opcode::Gc(1), _) => Some((0, 1)),
        (Opcode::Gc(2..=4 | 7 | 15 | 20..=23 | 26..=30), _) => Some((1, 1)),
        (Opcode::Gc(5), _) => Some((2, 0)),
        (Opcode::Gc(6 | 9..=13), _) => Some((2, 1)),
        (Opcode::Gc(8), Immediate::Indices(_, len)) => Some((*len as usize, 1)),
        (Opcode::Gc(14), _) => Some((3, 0)),
        (Opcode::Gc(16 | 18 | 19), _) => Some((4, 0)),
        (Opcode::Gc(17), _) => Some((5, 0)),
        _ => None,
    }
}

fn lower_leaf(instr: &Instruction, orig_pc: usize, has_mem0: bool) -> Option<Op> {
    let slow = Op::Slow(u32::try_from(orig_pc).ok()?);
    let op = match (instr.opcode, &instr.immediate) {
        (Opcode::Core(0x1a), _) => Op::Drop,
        (Opcode::Core(0x1b | 0x1c), _) => Op::Select,
        (Opcode::Core(0x20), Immediate::Index(i)) => Op::LocalGet(*i),
        (Opcode::Core(0x21), Immediate::Index(i)) => Op::LocalSet(*i),
        (Opcode::Core(0x22), Immediate::Index(i)) => Op::LocalTee(*i),
        (Opcode::Core(0x23), Immediate::Index(i)) => Op::GlobalGet(*i),
        (Opcode::Core(0x24), Immediate::Index(i)) => Op::GlobalSet(*i),
        (
            Opcode::Core(0x28),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Load0(*offset),
        (
            Opcode::Core(0x29),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I64Load0(*offset),
        (
            Opcode::Core(0x2a),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::F32Load0(*offset),
        (
            Opcode::Core(0x2b),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::F64Load0(*offset),
        (
            Opcode::Core(0x2c),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Load8S0(*offset),
        (
            Opcode::Core(0x2d),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Load8U0(*offset),
        (
            Opcode::Core(0x2e),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Load16S0(*offset),
        (
            Opcode::Core(0x2f),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Load16U0(*offset),
        (
            Opcode::Core(0x36),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Store0(*offset),
        (
            Opcode::Core(0x37),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I64Store0(*offset),
        (
            Opcode::Core(0x38),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::F32Store0(*offset),
        (
            Opcode::Core(0x39),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::F64Store0(*offset),
        (
            Opcode::Core(0x3a),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Store80(*offset),
        (
            Opcode::Core(0x3b),
            Immediate::Memory {
                memory: 0, offset, ..
            },
        ) if has_mem0 => Op::I32Store160(*offset),
        (Opcode::Core(0x41), Immediate::I32(v)) => Op::I32Const(*v),
        (Opcode::Core(0x42), Immediate::I64(v)) => Op::I64Const(*v),
        (Opcode::Core(0x43), Immediate::F32(v)) => Op::F32Const(*v),
        (Opcode::Core(0x44), Immediate::F64(v)) => Op::F64Const(*v),
        (Opcode::Core(0x45), _) => Op::I32Eqz,
        (Opcode::Core(0x46), _) => Op::I32Eq,
        (Opcode::Core(0x47), _) => Op::I32Ne,
        (Opcode::Core(0x48), _) => Op::I32LtS,
        (Opcode::Core(0x49), _) => Op::I32LtU,
        (Opcode::Core(0x4a), _) => Op::I32GtS,
        (Opcode::Core(0x4b), _) => Op::I32GtU,
        (Opcode::Core(0x4c), _) => Op::I32LeS,
        (Opcode::Core(0x4d), _) => Op::I32LeU,
        (Opcode::Core(0x4e), _) => Op::I32GeS,
        (Opcode::Core(0x4f), _) => Op::I32GeU,
        (Opcode::Core(0x50), _) => Op::I64Eqz,
        (Opcode::Core(0x51), _) => Op::I64Eq,
        (Opcode::Core(0x52), _) => Op::I64Ne,
        (Opcode::Core(0x53), _) => Op::I64LtS,
        (Opcode::Core(0x54), _) => Op::I64LtU,
        (Opcode::Core(0x55), _) => Op::I64GtS,
        (Opcode::Core(0x56), _) => Op::I64GtU,
        (Opcode::Core(0x57), _) => Op::I64LeS,
        (Opcode::Core(0x58), _) => Op::I64LeU,
        (Opcode::Core(0x59), _) => Op::I64GeS,
        (Opcode::Core(0x5a), _) => Op::I64GeU,
        (Opcode::Core(0x5b), _) => Op::F32Eq,
        (Opcode::Core(0x5c), _) => Op::F32Ne,
        (Opcode::Core(0x5d), _) => Op::F32Lt,
        (Opcode::Core(0x5e), _) => Op::F32Gt,
        (Opcode::Core(0x5f), _) => Op::F32Le,
        (Opcode::Core(0x60), _) => Op::F32Ge,
        (Opcode::Core(0x61), _) => Op::F64Eq,
        (Opcode::Core(0x62), _) => Op::F64Ne,
        (Opcode::Core(0x63), _) => Op::F64Lt,
        (Opcode::Core(0x64), _) => Op::F64Gt,
        (Opcode::Core(0x65), _) => Op::F64Le,
        (Opcode::Core(0x66), _) => Op::F64Ge,
        (Opcode::Core(0x67), _) => Op::I32Clz,
        (Opcode::Core(0x68), _) => Op::I32Ctz,
        (Opcode::Core(0x69), _) => Op::I32Popcnt,
        (Opcode::Core(0x6a), _) => Op::I32Add,
        (Opcode::Core(0x6b), _) => Op::I32Sub,
        (Opcode::Core(0x6c), _) => Op::I32Mul,
        (Opcode::Core(0x6d), _) => Op::I32DivS,
        (Opcode::Core(0x6e), _) => Op::I32DivU,
        (Opcode::Core(0x6f), _) => Op::I32RemS,
        (Opcode::Core(0x70), _) => Op::I32RemU,
        (Opcode::Core(0x71), _) => Op::I32And,
        (Opcode::Core(0x72), _) => Op::I32Or,
        (Opcode::Core(0x73), _) => Op::I32Xor,
        (Opcode::Core(0x74), _) => Op::I32Shl,
        (Opcode::Core(0x75), _) => Op::I32ShrS,
        (Opcode::Core(0x76), _) => Op::I32ShrU,
        (Opcode::Core(0x77), _) => Op::I32Rotl,
        (Opcode::Core(0x78), _) => Op::I32Rotr,
        (Opcode::Core(0x7c), _) => Op::I64Add,
        (Opcode::Core(0x7d), _) => Op::I64Sub,
        (Opcode::Core(0x7e), _) => Op::I64Mul,
        (Opcode::Core(0x7f), _) => Op::I64DivS,
        (Opcode::Core(0x80), _) => Op::I64DivU,
        (Opcode::Core(0x81), _) => Op::I64RemS,
        (Opcode::Core(0x82), _) => Op::I64RemU,
        (Opcode::Core(0x83), _) => Op::I64And,
        (Opcode::Core(0x84), _) => Op::I64Or,
        (Opcode::Core(0x85), _) => Op::I64Xor,
        (Opcode::Core(0x86), _) => Op::I64Shl,
        (Opcode::Core(0x87), _) => Op::I64ShrS,
        (Opcode::Core(0x88), _) => Op::I64ShrU,
        (Opcode::Core(0x89), _) => Op::I64Rotl,
        (Opcode::Core(0x8a), _) => Op::I64Rotr,
        (Opcode::Core(0x92), _) => Op::F32Add,
        (Opcode::Core(0x93), _) => Op::F32Sub,
        (Opcode::Core(0x94), _) => Op::F32Mul,
        (Opcode::Core(0x95), _) => Op::F32Div,
        (Opcode::Core(0xa0), _) => Op::F64Add,
        (Opcode::Core(0xa1), _) => Op::F64Sub,
        (Opcode::Core(0xa2), _) => Op::F64Mul,
        (Opcode::Core(0xa3), _) => Op::F64Div,
        (Opcode::Core(0xa7), _) => Op::I32WrapI64,
        (Opcode::Core(0xac), _) => Op::I64ExtendI32S,
        (Opcode::Core(0xad), _) => Op::I64ExtendI32U,
        _ => slow,
    };
    Some(op)
}

fn peephole_fuse(
    ops: &[Op],
    meta: &[OpMeta],
    is_target: &[bool],
) -> Option<(Vec<Op>, Vec<OpMeta>, Vec<u32>)> {
    let n = ops.len();
    let mut out_ops = Vec::new();
    let mut out_meta = Vec::new();
    let mut remap = vec![0u32; n + 1];
    out_ops.try_reserve(n).ok()?;
    out_meta.try_reserve(n).ok()?;

    let mut i = 0usize;
    while i < n {
        let new_pc = u32::try_from(out_ops.len()).ok()?;
        remap[i] = new_pc;

        // 4-op superinstructions (only if none of i+1, i+2, i+3 is a branch target)
        if i + 3 < n && !is_target[i + 1] && !is_target[i + 2] && !is_target[i + 3] {
            let fused4 = match (ops[i], ops[i + 1], ops[i + 2], ops[i + 3]) {
                (Op::LocalGet(src), Op::I32Const(imm), Op::I32Add, Op::LocalSet(dst)) => {
                    if let (Ok(s), Ok(d)) = (u16::try_from(src), u16::try_from(dst)) {
                        Some((
                            Op::LocalGetI32AddConstSet {
                                src: s,
                                dst: d,
                                imm,
                            },
                            meta[i],
                        ))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(src), Op::I32Const(imm), Op::I32Sub, Op::LocalSet(dst)) => {
                    if let (Ok(s), Ok(d)) = (u16::try_from(src), u16::try_from(dst)) {
                        Some((
                            Op::LocalGetI32AddConstSet {
                                src: s,
                                dst: d,
                                imm: imm.wrapping_neg(),
                            },
                            meta[i],
                        ))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(src), Op::I32Const(imm), Op::I32Add, Op::LocalTee(dst)) => {
                    if let (Ok(s), Ok(d)) = (u16::try_from(src), u16::try_from(dst)) {
                        Some((
                            Op::LocalGetI32AddConstTee {
                                src: s,
                                dst: d,
                                imm,
                            },
                            meta[i],
                        ))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(src), Op::I64Const(imm), Op::I64Add, Op::LocalSet(dst)) => {
                    if let (Ok(s), Ok(d), Ok(c)) =
                        (u16::try_from(src), u16::try_from(dst), i32::try_from(imm))
                    {
                        Some((
                            Op::LocalGetI64AddConstSet {
                                src: s,
                                dst: d,
                                imm: c,
                            },
                            meta[i],
                        ))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(src), Op::I64Const(imm), Op::I64Sub, Op::LocalSet(dst)) => {
                    if let (Ok(s), Ok(d), Ok(c)) = (
                        u16::try_from(src),
                        u16::try_from(dst),
                        i32::try_from(imm.wrapping_neg()),
                    ) {
                        Some((
                            Op::LocalGetI64AddConstSet {
                                src: s,
                                dst: d,
                                imm: c,
                            },
                            meta[i],
                        ))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(a), Op::LocalGet(b), Op::I32LtS, Op::BrIfSimple(target)) => {
                    if let (Ok(a), Ok(b)) = (u16::try_from(a), u16::try_from(b)) {
                        Some((Op::LocalGetLocalGetI32LtSBrIf { a, b, target }, meta[i]))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(a), Op::LocalGet(b), Op::I32LtU, Op::BrIfSimple(target)) => {
                    if let (Ok(a), Ok(b)) = (u16::try_from(a), u16::try_from(b)) {
                        Some((Op::LocalGetLocalGetI32LtUBrIf { a, b, target }, meta[i]))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(a), Op::LocalGet(b), Op::I32LeS, Op::BrIfSimple(target)) => {
                    if let (Ok(a), Ok(b)) = (u16::try_from(a), u16::try_from(b)) {
                        Some((Op::LocalGetLocalGetI32LeSBrIf { a, b, target }, meta[i]))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(a), Op::LocalGet(b), Op::I32GeS, Op::BrIfSimple(target)) => {
                    if let (Ok(a), Ok(b)) = (u16::try_from(a), u16::try_from(b)) {
                        Some((Op::LocalGetLocalGetI32GeSBrIf { a, b, target }, meta[i]))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(local), Op::I32Const(imm), Op::I32LtS, Op::BrIfSimple(target)) => {
                    if let (Ok(l), Ok(c)) = (u16::try_from(local), i16::try_from(imm)) {
                        Some((
                            Op::LocalGetI32ConstLtSBrIf {
                                local: l,
                                imm: c,
                                target,
                            },
                            meta[i],
                        ))
                    } else {
                        None
                    }
                }
                (Op::LocalGet(local), Op::I32Const(imm), Op::I32GeS, Op::BrIfSimple(target)) => {
                    if let (Ok(l), Ok(c)) = (u16::try_from(local), i16::try_from(imm)) {
                        Some((
                            Op::LocalGetI32ConstGeSBrIf {
                                local: l,
                                imm: c,
                                target,
                            },
                            meta[i],
                        ))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some((op, m)) = fused4 {
                remap[i + 1] = new_pc;
                remap[i + 2] = new_pc;
                remap[i + 3] = new_pc;
                out_ops.push(op);
                out_meta.push(m);
                i += 4;
                continue;
            }
        }

        // 3-op superinstructions
        if i + 2 < n && !is_target[i + 1] && !is_target[i + 2] {
            let fused3 = match (ops[i], ops[i + 1], ops[i + 2]) {
                (Op::LocalGet(a), Op::LocalGet(b), Op::I32Add) => {
                    Some((Op::LocalGetLocalGetI32Add(a, b), meta[i]))
                }
                (Op::LocalGet(a), Op::LocalGet(b), Op::I32Sub) => {
                    Some((Op::LocalGetLocalGetI32Sub(a, b), meta[i]))
                }
                (Op::LocalGet(a), Op::LocalGet(b), Op::I32Mul) => {
                    Some((Op::LocalGetLocalGetI32Mul(a, b), meta[i]))
                }
                (Op::LocalGet(a), Op::LocalGet(b), Op::I64Add) => {
                    Some((Op::LocalGetLocalGetI64Add(a, b), meta[i]))
                }
                (Op::LocalGet(l), Op::I32Const(c), Op::I32Add) => {
                    Some((Op::LocalGetI32AddConst(l, c), meta[i]))
                }
                (Op::LocalGet(l), Op::I32Const(c), Op::I32Sub) => {
                    Some((Op::LocalGetI32SubConst(l, c), meta[i]))
                }
                (Op::LocalGet(l), Op::I64Const(c), Op::I64Add) => i32::try_from(c)
                    .ok()
                    .map(|imm| (Op::LocalGetI64AddConst(l, imm), meta[i])),
                (Op::LocalGet(l), Op::I64Const(c), Op::I64Sub) => i32::try_from(c)
                    .ok()
                    .map(|imm| (Op::LocalGetI64SubConst(l, imm), meta[i])),
                (Op::LocalGet(local), Op::I64Eqz, Op::BrIfZeroSimple(target)) => {
                    Some((Op::LocalGetI64EqzBrIfZero { local, target }, meta[i]))
                }
                _ => None,
            };
            if let Some((op, m)) = fused3 {
                remap[i + 1] = new_pc;
                remap[i + 2] = new_pc;
                out_ops.push(op);
                out_meta.push(m);
                i += 3;
                continue;
            }
        }

        // 2-op superinstructions
        if i + 1 < n && !is_target[i + 1] {
            let fused2 = match (ops[i], ops[i + 1]) {
                (Op::LocalGet(a), Op::LocalGet(b)) => Some((Op::LocalGetLocalGet(a, b), meta[i])),
                (Op::LocalGet(l), Op::I32Const(c)) => Some((Op::LocalGetI32Const(l, c), meta[i])),
                (Op::LocalGet(s), Op::LocalSet(d)) => Some((Op::LocalGetSetLocal(s, d), meta[i])),
                (Op::I32Const(c), Op::LocalSet(l)) => Some((Op::I32ConstSetLocal(l, c), meta[i])),
                (Op::I64Const(c), Op::LocalSet(l)) => Some((Op::I64ConstSetLocal(l, c), meta[i])),
                (Op::LocalGet(local), Op::I32Load0(off)) => u32::try_from(off)
                    .ok()
                    .map(|offset| (Op::LocalGetI32Load0 { local, offset }, meta[i + 1])),
                (Op::LocalGet(local), Op::I32Load8U0(off)) => u32::try_from(off)
                    .ok()
                    .map(|offset| (Op::LocalGetI32Load8U0 { local, offset }, meta[i + 1])),
                (Op::LocalGet(local), Op::F64Load0(off)) => u32::try_from(off)
                    .ok()
                    .map(|offset| (Op::LocalGetF64Load0 { local, offset }, meta[i + 1])),
                (Op::I32LtS, Op::BrIfSimple(t)) => Some((Op::I32LtSBrIf(t), meta[i])),
                (Op::I32LeS, Op::BrIfSimple(t)) => Some((Op::I32LeSBrIf(t), meta[i])),
                (Op::I32GtS, Op::BrIfSimple(t)) => Some((Op::I32GtSBrIf(t), meta[i])),
                (Op::I32GeS, Op::BrIfSimple(t)) => Some((Op::I32GeSBrIf(t), meta[i])),
                (Op::I32LtU, Op::BrIfSimple(t)) => Some((Op::I32LtUBrIf(t), meta[i])),
                (Op::I32GeU, Op::BrIfSimple(t)) => Some((Op::I32GeUBrIf(t), meta[i])),
                (Op::I32Eq, Op::BrIfSimple(t)) => Some((Op::I32EqBrIf(t), meta[i])),
                (Op::I32Ne, Op::BrIfSimple(t)) => Some((Op::I32NeBrIf(t), meta[i])),
                (Op::I32Eqz, Op::BrIfSimple(t)) => Some((Op::I32EqzBrIf(t), meta[i])),
                (Op::I32LtS, Op::BrIfZeroSimple(t)) => Some((Op::I32LtSBrIfZero(t), meta[i])),
                (Op::I32LeS, Op::BrIfZeroSimple(t)) => Some((Op::I32LeSBrIfZero(t), meta[i])),
                (Op::I32GtS, Op::BrIfZeroSimple(t)) => Some((Op::I32GtSBrIfZero(t), meta[i])),
                (Op::I32GeS, Op::BrIfZeroSimple(t)) => Some((Op::I32GeSBrIfZero(t), meta[i])),
                (Op::I32Eqz, Op::BrIfZeroSimple(t)) => Some((Op::I32EqzBrIfZero(t), meta[i])),
                _ => None,
            };
            if let Some((op, m)) = fused2 {
                remap[i + 1] = new_pc;
                out_ops.push(op);
                out_meta.push(m);
                i += 2;
                continue;
            }
        }

        out_ops.push(ops[i]);
        out_meta.push(meta[i]);
        i += 1;
    }
    remap[n] = u32::try_from(out_ops.len()).ok()?;
    Some((out_ops, out_meta, remap))
}

struct AccelCall {
    function: usize,
    pc: usize,
    local_base: usize,
    return_height: usize,
    try_base: usize,
    results: usize,
    control_base_depth: usize,
}

#[derive(Clone, Copy)]
struct ActiveTry {
    call_index: usize,
    try_table_idx: usize,
    height: usize,
}

#[inline(always)]
fn slot_i32(slot: Slot) -> i32 {
    let Slot::Number(Value::I32(v)) = slot else {
        unreachable!("validated i32 operand");
    };
    v
}

#[inline(always)]
fn slot_i64(slot: Slot) -> i64 {
    let Slot::Number(Value::I64(v)) = slot else {
        unreachable!("validated i64 operand");
    };
    v
}

#[inline(always)]
fn slot_f32(slot: Slot) -> f32 {
    let Slot::Number(Value::F32(bits)) = slot else {
        unreachable!("validated f32 operand");
    };
    f32::from_bits(bits)
}

#[inline(always)]
fn slot_f64(slot: Slot) -> f64 {
    let Slot::Number(Value::F64(bits)) = slot else {
        unreachable!("validated f64 operand");
    };
    f64::from_bits(bits)
}

#[inline(always)]
fn canon_f32(v: f32) -> Slot {
    Slot::Number(Value::F32(if v.is_nan() {
        0x7fc0_0000
    } else {
        v.to_bits()
    }))
}

#[inline(always)]
fn canon_f64(v: f64) -> Slot {
    Slot::Number(Value::F64(if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        v.to_bits()
    }))
}

#[inline(always)]
fn pop_slot(operands: &mut Vec<Slot>) -> Slot {
    operands.pop().expect("validated stack operand")
}

#[inline(always)]
fn pop_i32(operands: &mut Vec<Slot>) -> i32 {
    slot_i32(pop_slot(operands))
}

#[inline(always)]
fn pop_i64(operands: &mut Vec<Slot>) -> i64 {
    slot_i64(pop_slot(operands))
}

#[inline(always)]
fn pop_f32(operands: &mut Vec<Slot>) -> f32 {
    slot_f32(pop_slot(operands))
}

#[inline(always)]
fn pop_f64(operands: &mut Vec<Slot>) -> f64 {
    slot_f64(pop_slot(operands))
}

/// Entry point for the accelerated execution tier.
pub(super) fn invoke<'bytes, T: BoundaryValue>(
    instance: &Executable<'_, 'bytes>,
    state: &RefCell<State<'bytes>>,
    function: usize,
    arguments: &[T],
    entry_work: usize,
    cancellation: &CancellationToken,
    dispatch: Option<Dispatch<'_, '_>>,
) -> Result<Vec<T>, ExecutionError> {
    // Delegate tight-budget invocations directly to the deterministic reference
    // interpreter so exact step-level LimitExceeded offsets stay identical.
    if instance.limits.control_frames < MIN_ACCEL_CONTROL_FRAMES
        || instance.limits.values < MIN_ACCEL_VALUES
        || instance.limits.invocation_work < MIN_ACCEL_WORK
    {
        return machine::invoke(
            instance,
            state,
            function,
            arguments,
            entry_work,
            cancellation,
            dispatch,
        );
    }

    // Compile the entry function (or fall back to reference if non-local / uncompilable).
    if let Callee::Local(_, prepared) = instance.function(function) {
        let state_ref = state.borrow();
        let compiled = prepared.compiled_or_init(instance, &state_ref);
        let Some(compiled) = compiled else {
            drop(state_ref);
            return machine::invoke(
                instance,
                state,
                function,
                arguments,
                entry_work,
                cancellation,
                dispatch,
            );
        };
        if compiled.max_control_depth > instance.limits.control_frames
            || arguments.len() + compiled.locals + compiled.max_stack > instance.limits.values
        {
            drop(state_ref);
            return machine::invoke(
                instance,
                state,
                function,
                arguments,
                entry_work,
                cancellation,
                dispatch,
            );
        }
    }

    let signature = instance.function_signature(function);
    if arguments.len() != signature.params.len() {
        return Err(error(0, Fault::ArgumentType));
    }
    cancellation
        .check()
        .map_err(|_| error(0, Fault::Cancelled))?;
    let mut work = instance.limits.invocation_work;
    for cost in [entry_work, arguments.len(), signature.results.len()] {
        work = work
            .checked_sub(cost)
            .ok_or_else(|| error(0, Fault::LimitExceeded))?;
    }
    if arguments.len() > instance.limits.values || signature.results.len() > instance.limits.values
    {
        return Err(error(0, Fault::LimitExceeded));
    }
    {
        let state_ref = state.borrow();
        if arguments
            .iter()
            .zip(&signature.params)
            .any(|(&value, &ty)| !value.matches_argument(ty, &state_ref, instance))
        {
            return Err(error(0, Fault::ArgumentType));
        }
    }
    if !signature.results.iter().copied().all(T::supports) {
        return Err(error(0, Fault::ResultType));
    }

    let mut results = Vec::new();
    results
        .try_reserve_exact(signature.results.len())
        .map_err(|_| error(0, Fault::LimitExceeded))?;

    let mut operands = Vec::new();
    operands
        .try_reserve_exact(arguments.len())
        .map_err(|_| error(0, Fault::LimitExceeded))?;
    operands.extend(arguments.iter().copied().map(T::into_slot));
    if operands.iter().any(|value| value.host_root().is_some()) {
        state.borrow().has_host_references.set(true);
    }

    let (mem0, function_owner) = {
        let s = state.borrow();
        (s.memories.first().cloned(), s.function_owner)
    };
    let mut vm = AccelVm {
        instance,
        state,
        dispatch,
        mem0,
        function_owner,
        calls: Vec::new(),
        try_handlers: Vec::new(),
        locals: Vec::new(),
        operands,
        work,
        cancellation,
        cancel_ticks: CANCEL_POLL_INTERVAL,
    };

    vm.call_function(function, 0, false)?;
    vm.run()?;
    results.extend(vm.operands.into_iter().map(T::from_slot));
    Ok(results)
}

struct AccelVm<'instance, 'module, 'bytes, 'state, 'token, 'dispatch, 'host> {
    instance: &'instance Executable<'module, 'bytes>,
    state: &'state RefCell<State<'bytes>>,
    dispatch: Option<Dispatch<'dispatch, 'host>>,
    mem0: Option<LinearMemory>,
    function_owner: Option<NonZeroU32>,
    calls: Vec<AccelCall>,
    try_handlers: Vec<ActiveTry>,
    locals: Vec<Slot>,
    operands: Vec<Slot>,
    work: usize,
    cancellation: &'token CancellationToken,
    cancel_ticks: u32,
}

impl AccelVm<'_, '_, '_, '_, '_, '_, '_> {
    #[inline(always)]
    fn spend(&mut self, offset: usize, cost: usize) -> Result<(), ExecutionError> {
        self.work = self
            .work
            .checked_sub(cost)
            .ok_or_else(|| error(offset, Fault::LimitExceeded))?;
        Ok(())
    }

    #[inline(always)]
    fn poll_cancel(&mut self, offset: usize) -> Result<(), ExecutionError> {
        self.cancel_ticks = CANCEL_POLL_INTERVAL;
        self.cancellation
            .check()
            .map_err(|_| error(offset, Fault::Cancelled))
    }

    #[inline(always)]
    fn apply_branch(
        &mut self,
        bt: BranchTarget,
        pc: &mut usize,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let drop = bt.drop as usize;
        if drop != 0 {
            let keep = bt.keep as usize;
            let len = self.operands.len();
            let src = len - keep;
            let dst = src - drop;
            self.spend(offset, keep)?;
            self.operands.copy_within(src..len, dst);
            self.operands.truncate(dst + keep);
        }
        let pop_tries = bt.pop_tries as usize;
        if pop_tries != 0 {
            let new_len = self.try_handlers.len() - pop_tries;
            self.try_handlers.truncate(new_len);
        }
        *pc = bt.pc as usize;
        Ok(())
    }

    fn call_function(
        &mut self,
        function: usize,
        offset: usize,
        tail: bool,
    ) -> Result<(), ExecutionError> {
        let (local_idx, prepared) = match self.instance.function(function) {
            Callee::Host(import) => {
                self.poll_cancel(offset)?;
                let signature = self.instance.signature(import.type_index);
                if tail {
                    self.leave_for_tail_call(signature.params.len(), offset)?;
                }
                return self.call_host(HostCall::Import(function), Some(import), signature, offset);
            }
            Callee::Local(index, local) => (index, local),
        };

        let compiled = match prepared.compiled.get() {
            Some(Some(c)) => c,
            Some(None) => return Err(error(offset, Fault::LimitExceeded)),
            None => {
                let state_ref = self.state.borrow();
                prepared
                    .compiled_or_init(self.instance, &state_ref)
                    .ok_or_else(|| error(offset, Fault::LimitExceeded))?
            }
        };

        if tail {
            self.leave_for_tail_call(compiled.params, offset)?;
        }

        if self.calls.len() >= self.instance.limits.calls {
            return Err(error(offset, Fault::LimitExceeded));
        }

        let control_base_depth = self.calls.last().map_or(0, |c| c.control_base_depth + 1);
        if control_base_depth + compiled.max_control_depth > self.instance.limits.control_frames {
            return Err(error(offset, Fault::LimitExceeded));
        }

        let local_base = self.locals.len();
        let height = self.operands.len() - compiled.params;
        let needed_values = compiled.locals + compiled.max_stack;
        if needed_values
            > self
                .instance
                .limits
                .values
                .saturating_sub(self.locals.len() + self.operands.len())
        {
            return Err(error(offset, Fault::LimitExceeded));
        }

        self.spend(offset, compiled.params + compiled.locals)?;
        self.locals
            .try_reserve(compiled.params + compiled.locals)
            .map_err(|_| error(offset, Fault::LimitExceeded))?;
        self.locals.extend_from_slice(&self.operands[height..]);
        self.operands.truncate(height);

        if let Some(zeros) = &compiled.zero_locals {
            self.spend(offset, prepared.function.locals.len())?;
            self.locals.extend_from_slice(zeros);
        } else {
            for group in &prepared.function.locals {
                self.spend(offset, 1)?;
                self.locals.resize(
                    self.locals.len() + group.count as usize,
                    Slot::zero(group.value_type),
                );
            }
        }

        self.operands
            .try_reserve(compiled.max_stack)
            .map_err(|_| error(offset, Fault::LimitExceeded))?;

        let try_base = self.try_handlers.len();
        append(
            &mut self.calls,
            AccelCall {
                function: local_idx,
                pc: 0,
                local_base,
                return_height: height,
                try_base,
                results: compiled.results,
                control_base_depth,
            },
            offset,
        )
    }

    fn leave_for_tail_call(&mut self, params: usize, offset: usize) -> Result<(), ExecutionError> {
        let frame = self.calls.pop().expect("open call");
        let len = self.operands.len();
        let start = len - params;
        if start != frame.return_height {
            self.spend(offset, params)?;
            self.operands.copy_within(start..len, frame.return_height);
            self.operands.truncate(frame.return_height + params);
        }
        self.locals.truncate(frame.local_base);
        self.try_handlers.truncate(frame.try_base);
        Ok(())
    }

    fn call_address(
        &mut self,
        address: FunctionAddress,
        ty: u32,
        tail: bool,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let expected = self.instance.signature(ty);
        if address.owner() != self.function_owner {
            if let Some(foreign_owner) = address.owner() {
                if let (Some(actual), Some(expected_canon)) = (
                    gc::foreign_function_canonical(foreign_owner, address.index()),
                    self.state.borrow().heap.borrow().types().canonical_id(ty),
                ) {
                    if !actual.is_subtype_of(expected_canon) {
                        return Err(error(offset, Fault::IndirectCallTypeMismatch));
                    }
                }
            }
            if tail {
                self.leave_for_tail_call(expected.params.len(), offset)?;
            }
            return self.call_host(
                HostCall::Indirect { address, expected },
                None,
                expected,
                offset,
            );
        }
        let function = address.index() as usize;
        let callee = self.instance.function(function);
        if callee.type_index() != ty {
            let matches = {
                let state = self.state.borrow();
                let heap = state.heap.borrow();
                let types = heap.types();
                if types.len() > 0 {
                    types.heap_matches(i64::from(callee.type_index()), i64::from(ty))
                } else {
                    let actual = self.instance.signature(callee.type_index());
                    actual == expected
                }
            };
            if !matches {
                return Err(error(offset, Fault::IndirectCallTypeMismatch));
            }
        }
        self.call_function(function, offset, tail)
    }

    fn call_host(
        &mut self,
        target: HostCall<'_>,
        import: Option<&BoundFunction<'_>>,
        signature: &FunctionType,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let mut machine = Machine {
            instance: self.instance,
            state: self.state,
            dispatch: self.dispatch.take(),
            calls: Vec::new(),
            controls: Vec::new(),
            locals: std::mem::take(&mut self.locals),
            operands: std::mem::take(&mut self.operands),
            budget: Budget {
                remaining: self.work,
                cancellation: self.cancellation,
            },
            offset,
        };
        let outcome = machine.call_host_raw(target, import, signature);
        self.dispatch = machine.dispatch;
        self.locals = machine.locals;
        self.operands = machine.operands;
        self.work = machine.budget.remaining;
        match outcome {
            Err(failure) if failure.kind == Fault::HostTrap => {
                let raised = self.state.borrow().pending.borrow_mut().take();
                match raised {
                    Some(thrown) => self.raise_exception(thrown, offset),
                    None => Err(failure),
                }
            }
            outcome => outcome,
        }
    }

    fn execute_slow(
        &mut self,
        function_idx: usize,
        orig_pc: usize,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let prepared = &self.instance.functions[function_idx];
        let instruction = &prepared.function.instructions[orig_pc];
        let jump = prepared.jumps[orig_pc];
        let mut machine = Machine {
            instance: self.instance,
            state: self.state,
            dispatch: self.dispatch.take(),
            calls: Vec::new(),
            controls: Vec::new(),
            locals: std::mem::take(&mut self.locals),
            operands: std::mem::take(&mut self.operands),
            budget: Budget {
                remaining: self.work,
                cancellation: self.cancellation,
            },
            offset,
        };
        let res = machine.step(instruction, jump);
        self.dispatch = machine.dispatch;
        self.locals = machine.locals;
        self.operands = machine.operands;
        self.work = machine.budget.remaining;
        res
    }

    fn ref_matches(&self, reference: Reference, nullable: bool, heap: i64) -> bool {
        let owner = self.state.borrow().function_owner;
        let instance = self.instance;
        self.state
            .borrow()
            .heap
            .borrow()
            .matches(reference, nullable, heap, |address| {
                (address.owner() == owner)
                    .then(|| instance.function(address.index() as usize).type_index())
            })
    }

    fn allocate_exception(
        &mut self,
        tag: ExceptionTag,
        values: Vec<Slot>,
        origin: Option<ExternalReference>,
        offset: usize,
    ) -> Result<u32, ExecutionError> {
        let state = self.state.borrow();
        let owner_heap = state.heap.borrow().id();
        let id = exception::allocate(owner_heap, tag, values, origin, false)
            .ok_or_else(|| error(offset, Fault::LimitExceeded))?;
        state.heap.borrow_mut().track_exception(id, offset)?;
        Ok(id)
    }

    fn raise_exception(
        &mut self,
        thrown: ThrownException,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let invalid_exn = thrown.values.iter().any(|value| match value {
            Slot::Ref(Reference::Exception(id)) => !exception::exists(*id),
            _ => false,
        });
        if invalid_exn || !thrown.is_well_typed() {
            return Err(error(offset, Fault::HostResultType));
        }
        self.spend(offset, thrown.values.len())?;
        if thrown.origin.is_some() || thrown.values.iter().any(|v| v.host_root().is_some()) {
            self.state.borrow().has_host_references.set(true);
        }
        let handle = self.allocate_exception(thrown.tag, thrown.values, thrown.origin, offset)?;
        self.throw_exception(handle, offset)
    }

    fn throw_exception(&mut self, handle: u32, offset: usize) -> Result<(), ExecutionError> {
        let Some(tag) = exception::tag(handle) else {
            return Err(error(offset, Fault::NullReference));
        };
        for h_idx in (0..self.try_handlers.len()).rev() {
            self.spend(offset, 1)?;
            let handler = self.try_handlers[h_idx];
            let call_fn = self.calls[handler.call_index].function;
            let compiled = self.instance.functions[call_fn]
                .compiled
                .get()
                .and_then(Option::as_ref)
                .expect("active frame is compiled");
            let tt = &compiled.try_tables[handler.try_table_idx];
            let matched = {
                let state = self.state.borrow();
                tt.catches
                    .iter()
                    .find(|c| c.tag.is_none_or(|t| state.tags[t as usize].same(&tag)))
                    .cloned()
            };
            let Some(catch) = matched else {
                continue;
            };
            while self.calls.len() > handler.call_index + 1 {
                let popped = self.calls.pop().expect("open call");
                self.locals.truncate(popped.local_base);
            }
            self.try_handlers.truncate(h_idx);
            self.operands.truncate(handler.height);
            if catch.tag.is_some() {
                let mut copied = Vec::new();
                let payload_res = exception::with_payload(handle, |_, values, _| {
                    copied
                        .try_reserve_exact(values.len())
                        .map_err(|_| error(offset, Fault::LimitExceeded))?;
                    copied.extend_from_slice(values);
                    Ok(())
                });
                match payload_res {
                    Some(Ok(())) => {}
                    Some(Err(err)) => return Err(err),
                    None => return Err(error(offset, Fault::NullReference)),
                }
                self.spend(offset, copied.len())?;
                if copied.len()
                    > self
                        .instance
                        .limits
                        .values
                        .saturating_sub(self.locals.len() + self.operands.len())
                {
                    return Err(error(offset, Fault::LimitExceeded));
                }
                self.operands
                    .try_reserve(copied.len() + 1)
                    .map_err(|_| error(offset, Fault::LimitExceeded))?;
                self.operands.extend_from_slice(&copied);
            }
            if catch.reference {
                if 1 > self
                    .instance
                    .limits
                    .values
                    .saturating_sub(self.locals.len() + self.operands.len())
                {
                    return Err(error(offset, Fault::LimitExceeded));
                }
                self.operands
                    .try_reserve(1)
                    .map_err(|_| error(offset, Fault::LimitExceeded))?;
                self.operands.push(Slot::Ref(Reference::Exception(handle)));
            }
            let mut target_pc = self.calls[handler.call_index].pc;
            self.apply_branch(catch.target, &mut target_pc, offset)?;
            self.calls[handler.call_index].pc = target_pc;
            return Ok(());
        }
        let thrown = match exception::clone_thrown(handle) {
            Some(Ok(thrown)) => thrown,
            Some(Err(())) => return Err(error(offset, Fault::LimitExceeded)),
            None => return Err(error(offset, Fault::NullReference)),
        };
        *self.state.borrow().pending.borrow_mut() = Some(thrown);
        Err(error(offset, Fault::UncaughtException))
    }

    #[inline(always)]
    fn mem0_read<const N: usize>(
        &self,
        addr: u64,
        offset: usize,
    ) -> Result<[u8; N], ExecutionError> {
        let mem = self.mem0.as_ref().expect("validated memory 0");
        let len = mem.len();
        let start = usize::try_from(addr).map_err(|_| error(offset, Fault::MemoryOutOfBounds))?;
        let end = start
            .checked_add(N)
            .filter(|&e| e <= len)
            .ok_or_else(|| error(offset, Fault::MemoryOutOfBounds))?;
        let mut buf = [0u8; N];
        mem.read(|bytes| buf.copy_from_slice(&bytes[start..end]));
        Ok(buf)
    }

    #[inline(always)]
    fn mem0_write<const N: usize>(
        &self,
        addr: u64,
        data: [u8; N],
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let mem = self.mem0.as_ref().expect("validated memory 0");
        let len = mem.len();
        let start = usize::try_from(addr).map_err(|_| error(offset, Fault::MemoryOutOfBounds))?;
        let end = start
            .checked_add(N)
            .filter(|&e| e <= len)
            .ok_or_else(|| error(offset, Fault::MemoryOutOfBounds))?;
        mem.write(|bytes| bytes[start..end].copy_from_slice(&data));
        Ok(())
    }

    fn run(&mut self) -> Result<(), ExecutionError> {
        'frame: while let Some(frame_idx) = self.calls.len().checked_sub(1) {
            let func_idx = self.calls[frame_idx].function;
            let local_base = self.calls[frame_idx].local_base;
            let mut pc = self.calls[frame_idx].pc;
            let compiled = self.instance.functions[func_idx]
                .compiled
                .get()
                .and_then(Option::as_ref)
                .expect("frame function is compiled");
            let ops = compiled.ops.as_slice();
            let meta = compiled.meta.as_slice();

            loop {
                let op_pc = pc;
                let op = ops[op_pc];
                pc = op_pc + 1;

                let cost = op.work_cost();
                if self.work < cost {
                    return Err(error(meta[op_pc].offset as usize, Fault::LimitExceeded));
                }
                self.work -= cost;
                self.cancel_ticks -= 1;
                if self.cancel_ticks == 0 {
                    self.poll_cancel(meta[op_pc].offset as usize)?;
                }

                match op {
                    Op::Unreachable => {
                        return Err(error(meta[op_pc].offset as usize, Fault::Unreachable));
                    }
                    Op::Return => {
                        let frame = self.calls.pop().expect("open call");
                        let len = self.operands.len();
                        let start = len - frame.results;
                        if start != frame.return_height {
                            self.spend(meta[op_pc].offset as usize, frame.results)?;
                            self.operands.copy_within(start..len, frame.return_height);
                            self.operands.truncate(frame.return_height + frame.results);
                        }
                        self.locals.truncate(frame.local_base);
                        self.try_handlers.truncate(frame.try_base);
                        continue 'frame;
                    }
                    Op::BrSimple(target) => {
                        pc = target as usize;
                    }
                    Op::Br(bt_idx) => {
                        let bt = compiled.branch_targets[bt_idx as usize];
                        self.apply_branch(bt, &mut pc, meta[op_pc].offset as usize)?;
                    }
                    Op::BrIfSimple(target) => {
                        if pop_i32(&mut self.operands) != 0 {
                            pc = target as usize;
                        }
                    }
                    Op::BrIf(bt_idx) => {
                        if pop_i32(&mut self.operands) != 0 {
                            let bt = compiled.branch_targets[bt_idx as usize];
                            self.apply_branch(bt, &mut pc, meta[op_pc].offset as usize)?;
                        }
                    }
                    Op::BrIfZeroSimple(target) => {
                        if pop_i32(&mut self.operands) == 0 {
                            pc = target as usize;
                        }
                    }
                    Op::BrTable(table_idx) => {
                        let sel = pop_i32(&mut self.operands) as u32 as usize;
                        let table = &compiled.branch_tables[table_idx as usize];
                        let bt = *table
                            .get(sel)
                            .unwrap_or_else(|| table.last().expect("default"));
                        self.apply_branch(bt, &mut pc, meta[op_pc].offset as usize)?;
                    }
                    Op::BrOnNull(bt_idx) => {
                        let value = pop_slot(&mut self.operands).reference();
                        if value.is_null() {
                            let bt = compiled.branch_targets[bt_idx as usize];
                            self.apply_branch(bt, &mut pc, meta[op_pc].offset as usize)?;
                        } else {
                            self.operands.push(Slot::Ref(value));
                        }
                    }
                    Op::BrOnNonNull(bt_idx) => {
                        let value = pop_slot(&mut self.operands).reference();
                        if !value.is_null() {
                            self.operands.push(Slot::Ref(value));
                            let bt = compiled.branch_targets[bt_idx as usize];
                            self.apply_branch(bt, &mut pc, meta[op_pc].offset as usize)?;
                        }
                    }
                    Op::BrOnCast { target, orig_pc } | Op::BrOnCastFail { target, orig_pc } => {
                        let Immediate::BranchCast { to, .. } = self.instance.functions[func_idx]
                            .function
                            .instructions[orig_pc as usize]
                            .immediate
                        else {
                            unreachable!("validated br_on_cast");
                        };
                        let value = pop_slot(&mut self.operands).reference();
                        let found = self.ref_matches(value, to.0, to.1);
                        self.operands.push(Slot::Ref(value));
                        if found == matches!(op, Op::BrOnCast { .. }) {
                            let bt = compiled.branch_targets[target as usize];
                            self.apply_branch(bt, &mut pc, meta[op_pc].offset as usize)?;
                        }
                    }
                    Op::EnterTry(tt_idx) => {
                        let height =
                            self.operands.len() - compiled.try_tables[tt_idx as usize].params;
                        append(
                            &mut self.try_handlers,
                            ActiveTry {
                                call_index: frame_idx,
                                try_table_idx: tt_idx as usize,
                                height,
                            },
                            meta[op_pc].offset as usize,
                        )?;
                    }
                    Op::LeaveTry => {
                        self.try_handlers.pop();
                    }
                    Op::Throw(tag_idx) => {
                        self.calls[frame_idx].pc = pc;
                        let offset = meta[op_pc].offset as usize;
                        let ty = self.instance.tag_signature(tag_idx);
                        let count = ty.params.len();
                        self.spend(offset, count)?;
                        let start = self.operands.len() - count;
                        let mut values = Vec::new();
                        values
                            .try_reserve_exact(count)
                            .map_err(|_| error(offset, Fault::LimitExceeded))?;
                        values.extend(self.operands.drain(start..));
                        let tag = self.state.borrow().tags[tag_idx as usize].clone();
                        let handle = self.allocate_exception(tag, values, None, offset)?;
                        self.throw_exception(handle, offset)?;
                        continue 'frame;
                    }
                    Op::ThrowRef => {
                        self.calls[frame_idx].pc = pc;
                        let offset = meta[op_pc].offset as usize;
                        match pop_slot(&mut self.operands).reference() {
                            Reference::Exception(handle) => {
                                self.throw_exception(handle, offset)?;
                                continue 'frame;
                            }
                            _ => return Err(error(offset, Fault::NullReference)),
                        }
                    }
                    Op::Call(func) => {
                        self.calls[frame_idx].pc = pc;
                        self.call_function(func as usize, meta[op_pc].offset as usize, false)?;
                        continue 'frame;
                    }
                    Op::TailCall(func) => {
                        let offset = meta[op_pc].offset as usize;
                        if let Some(target_local) =
                            (func as usize).checked_sub(self.instance.imports.len())
                        {
                            if let Some(Some(target_compiled)) =
                                self.instance.functions[target_local].compiled.get()
                            {
                                if target_compiled.zero_locals.is_some()
                                    && target_compiled.params + target_compiled.locals
                                        == compiled.params + compiled.locals
                                    && target_compiled.max_stack <= compiled.max_stack
                                    && target_compiled.max_control_depth
                                        <= compiled.max_control_depth
                                {
                                    let return_height = self.calls[frame_idx].return_height;
                                    let try_base = self.calls[frame_idx].try_base;
                                    let params = target_compiled.params;
                                    let len = self.operands.len();
                                    let start = len - params;
                                    let extra_copy =
                                        if start != return_height { params } else { 0 };
                                    let local_groups =
                                        self.instance.functions[target_local].function.locals.len();
                                    let call_cost =
                                        extra_copy + params + target_compiled.locals + local_groups;
                                    self.spend(offset, call_cost)?;
                                    self.locals[local_base..local_base + params]
                                        .copy_from_slice(&self.operands[start..len]);
                                    if let Some(zeros) = &target_compiled.zero_locals {
                                        if !zeros.is_empty() {
                                            self.locals[local_base + params
                                                ..local_base + params + zeros.len()]
                                                .copy_from_slice(zeros);
                                        }
                                    }
                                    self.operands.truncate(return_height);
                                    self.try_handlers.truncate(try_base);
                                    if target_local == func_idx {
                                        pc = 0;
                                        continue;
                                    }
                                    self.calls[frame_idx].function = target_local;
                                    self.calls[frame_idx].pc = 0;
                                    self.calls[frame_idx].results = target_compiled.results;
                                    continue 'frame;
                                }
                            }
                        }
                        self.calls[frame_idx].pc = pc;
                        self.call_function(func as usize, offset, true)?;
                        continue 'frame;
                    }
                    Op::CallIndirect { ty, table } | Op::TailCallIndirect { ty, table } => {
                        self.calls[frame_idx].pc = pc;
                        let offset = meta[op_pc].offset as usize;
                        let idx = pop_slot(&mut self.operands).address();
                        let value = self.state.borrow().tables.get(table, idx, offset)?;
                        let Reference::Function(address) = value else {
                            return Err(error(offset, Fault::NullReference));
                        };
                        self.call_address(
                            address,
                            ty,
                            matches!(op, Op::TailCallIndirect { .. }),
                            offset,
                        )?;
                        continue 'frame;
                    }
                    Op::CallRef(ty) => {
                        self.calls[frame_idx].pc = pc;
                        let offset = meta[op_pc].offset as usize;
                        let Reference::Function(address) = pop_slot(&mut self.operands).reference()
                        else {
                            return Err(error(offset, Fault::NullReference));
                        };
                        self.call_address(address, ty, false, offset)?;
                        continue 'frame;
                    }
                    Op::TailCallRef(ty) => {
                        let offset = meta[op_pc].offset as usize;
                        let Reference::Function(address) = pop_slot(&mut self.operands).reference()
                        else {
                            return Err(error(offset, Fault::NullReference));
                        };
                        if address.owner() == self.function_owner {
                            if let Some(target_local) =
                                (address.index() as usize).checked_sub(self.instance.imports.len())
                            {
                                let target_fn = &self.instance.functions[target_local];
                                if target_fn.function.type_index == ty {
                                    if let Some(Some(target_compiled)) = target_fn.compiled.get() {
                                        if target_compiled.zero_locals.is_some()
                                            && target_compiled.params + target_compiled.locals
                                                == compiled.params + compiled.locals
                                            && target_compiled.max_stack <= compiled.max_stack
                                            && target_compiled.max_control_depth
                                                <= compiled.max_control_depth
                                        {
                                            let return_height = self.calls[frame_idx].return_height;
                                            let try_base = self.calls[frame_idx].try_base;
                                            let params = target_compiled.params;
                                            let len = self.operands.len();
                                            let start = len - params;
                                            let extra_copy =
                                                if start != return_height { params } else { 0 };
                                            let local_groups = target_fn.function.locals.len();
                                            let call_cost = extra_copy
                                                + params
                                                + target_compiled.locals
                                                + local_groups;
                                            self.spend(offset, call_cost)?;
                                            self.locals[local_base..local_base + params]
                                                .copy_from_slice(&self.operands[start..len]);
                                            if let Some(zeros) = &target_compiled.zero_locals {
                                                if !zeros.is_empty() {
                                                    self.locals[local_base + params
                                                        ..local_base + params + zeros.len()]
                                                        .copy_from_slice(zeros);
                                                }
                                            }
                                            self.operands.truncate(return_height);
                                            self.try_handlers.truncate(try_base);
                                            if target_local == func_idx {
                                                pc = 0;
                                                continue;
                                            }
                                            self.calls[frame_idx].function = target_local;
                                            self.calls[frame_idx].pc = 0;
                                            self.calls[frame_idx].results = target_compiled.results;
                                            continue 'frame;
                                        }
                                    }
                                }
                            }
                        }
                        self.calls[frame_idx].pc = pc;
                        self.call_address(address, ty, true, offset)?;
                        continue 'frame;
                    }

                    // Stack, locals, globals
                    Op::Drop => {
                        self.operands.pop();
                    }
                    Op::Select => {
                        let cond = pop_i32(&mut self.operands);
                        let otherwise = pop_slot(&mut self.operands);
                        if cond == 0 {
                            *self.operands.last_mut().expect("validated") = otherwise;
                        }
                    }
                    Op::LocalGet(i) => {
                        self.operands.push(self.locals[local_base + i as usize]);
                    }
                    Op::LocalSet(i) => {
                        self.locals[local_base + i as usize] = pop_slot(&mut self.operands);
                    }
                    Op::LocalTee(i) => {
                        self.locals[local_base + i as usize] =
                            *self.operands.last().expect("validated");
                    }
                    Op::GlobalGet(i) => {
                        let val = self.state.borrow().globals[i as usize].value();
                        self.operands.push(val);
                    }
                    Op::GlobalSet(i) => {
                        let val = pop_slot(&mut self.operands);
                        self.state.borrow_mut().globals[i as usize].write_guest(val);
                    }

                    // Constants
                    Op::I32Const(v) => self.operands.push(Slot::Number(Value::I32(v))),
                    Op::I64Const(v) => self.operands.push(Slot::Number(Value::I64(v))),
                    Op::F32Const(v) => self.operands.push(Slot::Number(Value::F32(v))),
                    Op::F64Const(v) => self.operands.push(Slot::Number(Value::F64(v))),

                    // Fast i32 ops
                    Op::I32Eqz => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i32(*top) == 0)));
                    }
                    Op::I32Eq => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i32(*top) == b)));
                    }
                    Op::I32Ne => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i32(*top) != b)));
                    }
                    Op::I32LtS => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i32(*top) < b)));
                    }
                    Op::I32LtU => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i32(*top) as u32) < b)));
                    }
                    Op::I32GtS => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i32(*top) > b)));
                    }
                    Op::I32GtU => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i32(*top) as u32) > b)));
                    }
                    Op::I32LeS => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i32(*top) <= b)));
                    }
                    Op::I32LeU => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i32(*top) as u32) <= b)));
                    }
                    Op::I32GeS => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i32(*top) >= b)));
                    }
                    Op::I32GeU => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i32(*top) as u32) >= b)));
                    }
                    Op::I32Clz => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).leading_zeros() as i32));
                    }
                    Op::I32Ctz => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).trailing_zeros() as i32));
                    }
                    Op::I32Popcnt => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).count_ones() as i32));
                    }
                    Op::I32Add => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).wrapping_add(b)));
                    }
                    Op::I32Sub => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).wrapping_sub(b)));
                    }
                    Op::I32Mul => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).wrapping_mul(b)));
                    }
                    Op::I32DivS => {
                        let b = pop_i32(&mut self.operands);
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        let res = slot_i32(*top).checked_div(b).ok_or_else(|| {
                            error(meta[op_pc].offset as usize, Fault::IntegerOverflow)
                        })?;
                        *top = Slot::Number(Value::I32(res));
                    }
                    Op::I32DivU => {
                        let b = pop_i32(&mut self.operands) as u32;
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(((slot_i32(*top) as u32) / b) as i32));
                    }
                    Op::I32RemS => {
                        let b = pop_i32(&mut self.operands);
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).wrapping_rem(b)));
                    }
                    Op::I32RemU => {
                        let b = pop_i32(&mut self.operands) as u32;
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(((slot_i32(*top) as u32) % b) as i32));
                    }
                    Op::I32And => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top) & b));
                    }
                    Op::I32Or => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top) | b));
                    }
                    Op::I32Xor => {
                        let b = pop_i32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top) ^ b));
                    }
                    Op::I32Shl => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).wrapping_shl(b)));
                    }
                    Op::I32ShrS => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).wrapping_shr(b)));
                    }
                    Op::I32ShrU => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(
                            (slot_i32(*top) as u32).wrapping_shr(b) as i32
                        ));
                    }
                    Op::I32Rotl => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).rotate_left(b)));
                    }
                    Op::I32Rotr => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i32(*top).rotate_right(b)));
                    }

                    // Fast i64 ops
                    Op::I64Eqz => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i64(*top) == 0)));
                    }
                    Op::I64Eq => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i64(*top) == b)));
                    }
                    Op::I64Ne => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i64(*top) != b)));
                    }
                    Op::I64LtS => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i64(*top) < b)));
                    }
                    Op::I64LtU => {
                        let b = pop_i64(&mut self.operands) as u64;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i64(*top) as u64) < b)));
                    }
                    Op::I64GtS => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i64(*top) > b)));
                    }
                    Op::I64GtU => {
                        let b = pop_i64(&mut self.operands) as u64;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i64(*top) as u64) > b)));
                    }
                    Op::I64LeS => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i64(*top) <= b)));
                    }
                    Op::I64LeU => {
                        let b = pop_i64(&mut self.operands) as u64;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i64(*top) as u64) <= b)));
                    }
                    Op::I64GeS => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_i64(*top) >= b)));
                    }
                    Op::I64GeU => {
                        let b = pop_i64(&mut self.operands) as u64;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from((slot_i64(*top) as u64) >= b)));
                    }
                    Op::I64Add => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).wrapping_add(b)));
                    }
                    Op::I64Sub => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).wrapping_sub(b)));
                    }
                    Op::I64Mul => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).wrapping_mul(b)));
                    }
                    Op::I64DivS => {
                        let b = pop_i64(&mut self.operands);
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        let res = slot_i64(*top).checked_div(b).ok_or_else(|| {
                            error(meta[op_pc].offset as usize, Fault::IntegerOverflow)
                        })?;
                        *top = Slot::Number(Value::I64(res));
                    }
                    Op::I64DivU => {
                        let b = pop_i64(&mut self.operands) as u64;
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(((slot_i64(*top) as u64) / b) as i64));
                    }
                    Op::I64RemS => {
                        let b = pop_i64(&mut self.operands);
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).wrapping_rem(b)));
                    }
                    Op::I64RemU => {
                        let b = pop_i64(&mut self.operands) as u64;
                        if b == 0 {
                            return Err(error(
                                meta[op_pc].offset as usize,
                                Fault::IntegerDivideByZero,
                            ));
                        }
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(((slot_i64(*top) as u64) % b) as i64));
                    }
                    Op::I64And => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top) & b));
                    }
                    Op::I64Or => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top) | b));
                    }
                    Op::I64Xor => {
                        let b = pop_i64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top) ^ b));
                    }
                    Op::I64Shl => {
                        let b = pop_i64(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).wrapping_shl(b)));
                    }
                    Op::I64ShrS => {
                        let b = pop_i64(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).wrapping_shr(b)));
                    }
                    Op::I64ShrU => {
                        let b = pop_i64(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(
                            (slot_i64(*top) as u64).wrapping_shr(b) as i64
                        ));
                    }
                    Op::I64Rotl => {
                        let b = pop_i64(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).rotate_left(b)));
                    }
                    Op::I64Rotr => {
                        let b = pop_i64(&mut self.operands) as u32;
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(slot_i64(*top).rotate_right(b)));
                    }

                    // Fast f32/f64 ops
                    Op::F32Eq => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f32(*top) == b)));
                    }
                    Op::F32Ne => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f32(*top) != b)));
                    }
                    Op::F32Lt => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f32(*top) < b)));
                    }
                    Op::F32Gt => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f32(*top) > b)));
                    }
                    Op::F32Le => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f32(*top) <= b)));
                    }
                    Op::F32Ge => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f32(*top) >= b)));
                    }
                    Op::F32Add => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f32(slot_f32(*top) + b);
                    }
                    Op::F32Sub => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f32(slot_f32(*top) - b);
                    }
                    Op::F32Mul => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f32(slot_f32(*top) * b);
                    }
                    Op::F32Div => {
                        let b = pop_f32(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f32(slot_f32(*top) / b);
                    }
                    Op::F64Eq => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f64(*top) == b)));
                    }
                    Op::F64Ne => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f64(*top) != b)));
                    }
                    Op::F64Lt => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f64(*top) < b)));
                    }
                    Op::F64Gt => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f64(*top) > b)));
                    }
                    Op::F64Le => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f64(*top) <= b)));
                    }
                    Op::F64Ge => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(i32::from(slot_f64(*top) >= b)));
                    }
                    Op::F64Add => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f64(slot_f64(*top) + b);
                    }
                    Op::F64Sub => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f64(slot_f64(*top) - b);
                    }
                    Op::F64Mul => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f64(slot_f64(*top) * b);
                    }
                    Op::F64Div => {
                        let b = pop_f64(&mut self.operands);
                        let top = self.operands.last_mut().expect("validated");
                        *top = canon_f64(slot_f64(*top) / b);
                    }

                    // Fast conversions
                    Op::I32WrapI64 => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I32(slot_i64(*top) as i32));
                    }
                    Op::I64ExtendI32S => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(i64::from(slot_i32(*top))));
                    }
                    Op::I64ExtendI32U => {
                        let top = self.operands.last_mut().expect("validated");
                        *top = Slot::Number(Value::I64(i64::from(slot_i32(*top) as u32)));
                    }

                    // Fast memory-0 loads/stores
                    Op::I32Load0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<4>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::I32(i32::from_le_bytes(bytes)));
                    }
                    Op::I32Load8U0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<1>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::I32(i32::from(bytes[0])));
                    }
                    Op::I32Load8S0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<1>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::I32(i32::from(bytes[0] as i8)));
                    }
                    Op::I32Load16U0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<2>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::I32(i32::from(u16::from_le_bytes(bytes))));
                    }
                    Op::I32Load16S0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<2>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::I32(i32::from(i16::from_le_bytes(bytes))));
                    }
                    Op::I64Load0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<8>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::I64(i64::from_le_bytes(bytes)));
                    }
                    Op::F32Load0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<4>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::F32(u32::from_le_bytes(bytes)));
                    }
                    Op::F64Load0(off) => {
                        let base = self.operands.last().expect("validated").address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<8>(addr, src_off)?;
                        *self.operands.last_mut().expect("validated") =
                            Slot::Number(Value::F64(u64::from_le_bytes(bytes)));
                    }
                    Op::I32Store0(off) => {
                        let val = pop_i32(&mut self.operands);
                        let base = pop_slot(&mut self.operands).address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        self.mem0_write(addr, val.to_le_bytes(), src_off)?;
                    }
                    Op::I32Store80(off) => {
                        let val = pop_i32(&mut self.operands) as u8;
                        let base = pop_slot(&mut self.operands).address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        self.mem0_write(addr, [val], src_off)?;
                    }
                    Op::I32Store160(off) => {
                        let val = pop_i32(&mut self.operands) as u16;
                        let base = pop_slot(&mut self.operands).address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        self.mem0_write(addr, val.to_le_bytes(), src_off)?;
                    }
                    Op::I64Store0(off) => {
                        let val = pop_i64(&mut self.operands);
                        let base = pop_slot(&mut self.operands).address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        self.mem0_write(addr, val.to_le_bytes(), src_off)?;
                    }
                    Op::F32Store0(off) => {
                        let Slot::Number(Value::F32(bits)) = pop_slot(&mut self.operands) else {
                            unreachable!("validated f32");
                        };
                        let base = pop_slot(&mut self.operands).address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        self.mem0_write(addr, bits.to_le_bytes(), src_off)?;
                    }
                    Op::F64Store0(off) => {
                        let Slot::Number(Value::F64(bits)) = pop_slot(&mut self.operands) else {
                            unreachable!("validated f64");
                        };
                        let base = pop_slot(&mut self.operands).address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(off)
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        self.mem0_write(addr, bits.to_le_bytes(), src_off)?;
                    }

                    // Peephole-fused superinstructions
                    Op::LocalGetLocalGet(a, b) => {
                        self.operands.push(self.locals[local_base + a as usize]);
                        self.operands.push(self.locals[local_base + b as usize]);
                    }
                    Op::LocalGetI32Const(l, c) => {
                        self.operands.push(self.locals[local_base + l as usize]);
                        self.operands.push(Slot::Number(Value::I32(c)));
                    }
                    Op::LocalGetSetLocal(src, dst) => {
                        self.locals[local_base + dst as usize] =
                            self.locals[local_base + src as usize];
                    }
                    Op::I32ConstSetLocal(dst, c) => {
                        self.locals[local_base + dst as usize] = Slot::Number(Value::I32(c));
                    }
                    Op::I64ConstSetLocal(dst, c) => {
                        self.locals[local_base + dst as usize] = Slot::Number(Value::I64(c));
                    }
                    Op::LocalGetI32AddConst(l, c) => {
                        let v = slot_i32(self.locals[local_base + l as usize]).wrapping_add(c);
                        self.operands.push(Slot::Number(Value::I32(v)));
                    }
                    Op::LocalGetI32SubConst(l, c) => {
                        let v = slot_i32(self.locals[local_base + l as usize]).wrapping_sub(c);
                        self.operands.push(Slot::Number(Value::I32(v)));
                    }
                    Op::LocalGetI64AddConst(l, c) => {
                        let v = slot_i64(self.locals[local_base + l as usize])
                            .wrapping_add(i64::from(c));
                        self.operands.push(Slot::Number(Value::I64(v)));
                    }
                    Op::LocalGetI64SubConst(l, c) => {
                        let v = slot_i64(self.locals[local_base + l as usize])
                            .wrapping_sub(i64::from(c));
                        self.operands.push(Slot::Number(Value::I64(v)));
                    }
                    Op::LocalGetI32AddConstSet { src, dst, imm } => {
                        let v = slot_i32(self.locals[local_base + src as usize]).wrapping_add(imm);
                        self.locals[local_base + dst as usize] = Slot::Number(Value::I32(v));
                    }
                    Op::LocalGetI32AddConstTee { src, dst, imm } => {
                        let v = slot_i32(self.locals[local_base + src as usize]).wrapping_add(imm);
                        let slot = Slot::Number(Value::I32(v));
                        self.locals[local_base + dst as usize] = slot;
                        self.operands.push(slot);
                    }
                    Op::LocalGetI64AddConstSet { src, dst, imm } => {
                        let v = slot_i64(self.locals[local_base + src as usize])
                            .wrapping_add(i64::from(imm));
                        self.locals[local_base + dst as usize] = Slot::Number(Value::I64(v));
                    }
                    Op::LocalGetLocalGetI32Add(a, b) => {
                        let v = slot_i32(self.locals[local_base + a as usize])
                            .wrapping_add(slot_i32(self.locals[local_base + b as usize]));
                        self.operands.push(Slot::Number(Value::I32(v)));
                    }
                    Op::LocalGetLocalGetI32Sub(a, b) => {
                        let v = slot_i32(self.locals[local_base + a as usize])
                            .wrapping_sub(slot_i32(self.locals[local_base + b as usize]));
                        self.operands.push(Slot::Number(Value::I32(v)));
                    }
                    Op::LocalGetLocalGetI32Mul(a, b) => {
                        let v = slot_i32(self.locals[local_base + a as usize])
                            .wrapping_mul(slot_i32(self.locals[local_base + b as usize]));
                        self.operands.push(Slot::Number(Value::I32(v)));
                    }
                    Op::LocalGetLocalGetI64Add(a, b) => {
                        let v = slot_i64(self.locals[local_base + a as usize])
                            .wrapping_add(slot_i64(self.locals[local_base + b as usize]));
                        self.operands.push(Slot::Number(Value::I64(v)));
                    }
                    Op::LocalGetI32Load0 { local, offset } => {
                        let base = self.locals[local_base + local as usize].address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(u64::from(offset))
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<4>(addr, src_off)?;
                        self.operands
                            .push(Slot::Number(Value::I32(i32::from_le_bytes(bytes))));
                    }
                    Op::LocalGetI32Load8U0 { local, offset } => {
                        let base = self.locals[local_base + local as usize].address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(u64::from(offset))
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<1>(addr, src_off)?;
                        self.operands
                            .push(Slot::Number(Value::I32(i32::from(bytes[0]))));
                    }
                    Op::LocalGetF64Load0 { local, offset } => {
                        let base = self.locals[local_base + local as usize].address();
                        let src_off = meta[op_pc].offset as usize;
                        let addr = base
                            .checked_add(u64::from(offset))
                            .ok_or_else(|| error(src_off, Fault::MemoryOutOfBounds))?;
                        let bytes = self.mem0_read::<8>(addr, src_off)?;
                        self.operands
                            .push(Slot::Number(Value::F64(u64::from_le_bytes(bytes))));
                    }
                    Op::I32LtSBrIf(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if a < b {
                            pc = target as usize;
                        }
                    }
                    Op::I32LeSBrIf(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if a <= b {
                            pc = target as usize;
                        }
                    }
                    Op::I32GtSBrIf(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if a > b {
                            pc = target as usize;
                        }
                    }
                    Op::I32GeSBrIf(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if a >= b {
                            pc = target as usize;
                        }
                    }
                    Op::I32LtUBrIf(target) => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let a = pop_i32(&mut self.operands) as u32;
                        if a < b {
                            pc = target as usize;
                        }
                    }
                    Op::I32GeUBrIf(target) => {
                        let b = pop_i32(&mut self.operands) as u32;
                        let a = pop_i32(&mut self.operands) as u32;
                        if a >= b {
                            pc = target as usize;
                        }
                    }
                    Op::I32EqBrIf(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if a == b {
                            pc = target as usize;
                        }
                    }
                    Op::I32NeBrIf(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if a != b {
                            pc = target as usize;
                        }
                    }
                    Op::I32EqzBrIf(target) => {
                        if pop_i32(&mut self.operands) == 0 {
                            pc = target as usize;
                        }
                    }
                    Op::I32LtSBrIfZero(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if !(a < b) {
                            pc = target as usize;
                        }
                    }
                    Op::I32LeSBrIfZero(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if !(a <= b) {
                            pc = target as usize;
                        }
                    }
                    Op::I32GtSBrIfZero(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if !(a > b) {
                            pc = target as usize;
                        }
                    }
                    Op::I32GeSBrIfZero(target) => {
                        let b = pop_i32(&mut self.operands);
                        let a = pop_i32(&mut self.operands);
                        if !(a >= b) {
                            pc = target as usize;
                        }
                    }
                    Op::I32EqzBrIfZero(target) => {
                        if pop_i32(&mut self.operands) != 0 {
                            pc = target as usize;
                        }
                    }
                    Op::LocalGetLocalGetI32LtSBrIf { a, b, target } => {
                        if slot_i32(self.locals[local_base + a as usize])
                            < slot_i32(self.locals[local_base + b as usize])
                        {
                            pc = target as usize;
                        }
                    }
                    Op::LocalGetLocalGetI32LtUBrIf { a, b, target } => {
                        if (slot_i32(self.locals[local_base + a as usize]) as u32)
                            < (slot_i32(self.locals[local_base + b as usize]) as u32)
                        {
                            pc = target as usize;
                        }
                    }
                    Op::LocalGetLocalGetI32LeSBrIf { a, b, target } => {
                        if slot_i32(self.locals[local_base + a as usize])
                            <= slot_i32(self.locals[local_base + b as usize])
                        {
                            pc = target as usize;
                        }
                    }
                    Op::LocalGetLocalGetI32GeSBrIf { a, b, target } => {
                        if slot_i32(self.locals[local_base + a as usize])
                            >= slot_i32(self.locals[local_base + b as usize])
                        {
                            pc = target as usize;
                        }
                    }
                    Op::LocalGetI32ConstLtSBrIf { local, imm, target } => {
                        if slot_i32(self.locals[local_base + local as usize]) < i32::from(imm) {
                            pc = target as usize;
                        }
                    }
                    Op::LocalGetI32ConstGeSBrIf { local, imm, target } => {
                        if slot_i32(self.locals[local_base + local as usize]) >= i32::from(imm) {
                            pc = target as usize;
                        }
                    }
                    Op::LocalGetI64EqzBrIfZero { local, target } => {
                        if slot_i64(self.locals[local_base + local as usize]) != 0 {
                            pc = target as usize;
                        }
                    }

                    // Delegated leaf instruction
                    Op::Slow(orig_pc) => {
                        self.execute_slow(func_idx, orig_pc as usize, meta[op_pc].offset as usize)?;
                    }
                }
            }
        }
        Ok(())
    }
}
