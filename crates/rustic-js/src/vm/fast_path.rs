//! Interpreter fast paths (PERF-02, `perf.interpreter`, ADR 0120): the
//! table of quickened ops, the superinstruction pass and the call-site
//! rewrite the compiler runs on finished code.
//!
//! Every fast path here has a generic op with the same meaning:
//!
//! - A quickened op ([`quicken`]) is written by the interpreter over a
//!   generic op that has just run on Number operands. It checks its guard
//!   on every run and writes the generic op back ([`generic`]) when the
//!   guard fails, so a quickened op never computes anything the generic
//!   one would not.
//! - A superinstruction ([`fuse`]) replaces the first op of a frequent pair
//!   and leaves the second in place, so no jump target, handler range or
//!   debug point moves.
//! - [`Op::CallIc`] is [`Op::Call`] with the compiler's usual register
//!   layout and a cache slot.
//!
//! [`crate::runtime::Agent::set_fast_paths`] turns all of them off (the
//! reference path the differential tests compare against).

use super::bytecode::{BinOp, Op, UnOp};

/// Counts of fast-path events in one agent, for tests and benchmarks.
/// Only rare events are counted (rewrites, not hits), so counting costs
/// nothing on the paths it describes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastPathStats {
    /// Generic ops rewritten to a quickened form.
    pub quickened: u64,
    /// Quickened ops rewritten back after a guard failed.
    pub deopts: u64,
    /// Superinstructions the compiler wrote.
    pub fused: u64,
    /// Property sites that became polymorphic.
    pub polymorphic_sites: u64,
    /// Megamorphic property stub cache entries written.
    pub megamorphic_fills: u64,
    /// Call inline cache entries written (first calls and misses).
    pub call_cache_fills: u64,
}

/// The quickened form of `op`, which has just run on Number operands, if
/// it has one.
pub(crate) fn quicken(op: Op) -> Option<Op> {
    Some(match op {
        Op::Binary { op, dst, a, b } => match op {
            BinOp::Add => Op::AddNum { dst, a, b },
            BinOp::Sub => Op::SubNum { dst, a, b },
            BinOp::Mul => Op::MulNum { dst, a, b },
            _ => return None,
        },
        Op::BinaryInt { op, dst, a, value } => match op {
            BinOp::Add => Op::AddIntNum { dst, a, value },
            BinOp::Sub => Op::SubIntNum { dst, a, value },
            BinOp::BitAnd => Op::BitAndIntNum { dst, a, value },
            _ => return None,
        },
        Op::JumpUnless { op, a, b, target } => match op {
            BinOp::Lt => Op::JumpUnlessLtNum { a, b, target },
            BinOp::LtEq => Op::JumpUnlessLtEqNum { a, b, target },
            BinOp::Gt => Op::JumpUnlessGtNum { a, b, target },
            BinOp::GtEq => Op::JumpUnlessGtEqNum { a, b, target },
            _ => return None,
        },
        Op::JumpUnlessInt {
            op,
            a,
            value,
            target,
        } => match op {
            BinOp::Lt => Op::JumpUnlessIntLtNum { a, value, target },
            BinOp::LtEq => Op::JumpUnlessIntLtEqNum { a, value, target },
            BinOp::Gt => Op::JumpUnlessIntGtNum { a, value, target },
            BinOp::GtEq => Op::JumpUnlessIntGtEqNum { a, value, target },
            _ => return None,
        },
        Op::Unary { op, dst, src } => match op {
            UnOp::Inc => Op::IncNum { dst, src },
            UnOp::Dec => Op::DecNum { dst, src },
            _ => return None,
        },
        _ => return None,
    })
}

/// The generic op a quickened op stands for; any other op is returned
/// unchanged.
pub(crate) fn generic(op: Op) -> Op {
    let binary = |op, dst, a, b| Op::Binary { op, dst, a, b };
    let binary_int = |op, dst, a, value| Op::BinaryInt { op, dst, a, value };
    let unless = |op, a, b, target| Op::JumpUnless { op, a, b, target };
    let unless_int = |op, a, value, target| Op::JumpUnlessInt {
        op,
        a,
        value,
        target,
    };
    match op {
        Op::AddNum { dst, a, b } => binary(BinOp::Add, dst, a, b),
        Op::SubNum { dst, a, b } => binary(BinOp::Sub, dst, a, b),
        Op::MulNum { dst, a, b } => binary(BinOp::Mul, dst, a, b),
        Op::AddIntNum { dst, a, value } => binary_int(BinOp::Add, dst, a, value),
        Op::SubIntNum { dst, a, value } => binary_int(BinOp::Sub, dst, a, value),
        Op::BitAndIntNum { dst, a, value } => binary_int(BinOp::BitAnd, dst, a, value),
        Op::JumpUnlessLtNum { a, b, target } => unless(BinOp::Lt, a, b, target),
        Op::JumpUnlessLtEqNum { a, b, target } => unless(BinOp::LtEq, a, b, target),
        Op::JumpUnlessGtNum { a, b, target } => unless(BinOp::Gt, a, b, target),
        Op::JumpUnlessGtEqNum { a, b, target } => unless(BinOp::GtEq, a, b, target),
        Op::JumpUnlessIntLtNum { a, value, target } => unless_int(BinOp::Lt, a, value, target),
        Op::JumpUnlessIntLtEqNum { a, value, target } => unless_int(BinOp::LtEq, a, value, target),
        Op::JumpUnlessIntGtNum { a, value, target } => unless_int(BinOp::Gt, a, value, target),
        Op::JumpUnlessIntGtEqNum { a, value, target } => unless_int(BinOp::GtEq, a, value, target),
        Op::IncNum { dst, src } => Op::Unary {
            op: UnOp::Inc,
            dst,
            src,
        },
        Op::DecNum { dst, src } => Op::Unary {
            op: UnOp::Dec,
            dst,
            src,
        },
        other => other,
    }
}

/// The superinstruction for the pair `first`, `second`, if there is one.
fn fuse_pair(first: Op, second: Op) -> Option<Op> {
    Some(match (first, second) {
        (
            Op::Move { dst, src },
            Op::GetNamed {
                dst: into,
                object,
                site,
            },
        ) if into == dst && object == dst => Op::MoveGetNamed { dst, src, site },
        (
            Op::Move { dst, src },
            Op::Move {
                dst: dst2,
                src: src2,
            },
        ) => Op::MoveMove {
            dst,
            src,
            dst2,
            src2,
        },
        (Op::Binary { op, dst, a, b }, Op::Move { dst: to, src }) if src == dst => {
            Op::BinaryMove { op, dst, a, b, to }
        }
        (Op::Int { dst, value }, Op::Move { dst: to, src }) if src == dst => {
            Op::IntMove { dst, to, value }
        }
        (Op::Const { dst, index }, Op::Move { dst: to, src }) if src == dst => {
            Op::ConstMove { dst, to, index }
        }
        (
            Op::Unary {
                op: UnOp::Inc,
                dst,
                src,
            },
            Op::Loop { target },
        ) => Op::IncLoop { dst, src, target },
        _ => return None,
    })
}

/// What [`fuse`] did to one function's code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FuseReport {
    /// Superinstructions written.
    pub(crate) fused: usize,
    /// Calls given an inline cache.
    pub(crate) call_sites: u16,
}

/// Rewrite finished code: fuse frequent pairs into superinstructions and
/// give calls with the usual register layout an inline cache. Pairs do
/// not overlap, and the second op of each stays in place.
pub(crate) fn fuse(ops: &mut [Op]) -> FuseReport {
    let mut report = FuseReport::default();
    let mut at = 0;
    while at < ops.len() {
        if let Op::Call {
            dst,
            callee,
            this,
            args,
            argc,
        } = ops[at]
        {
            // `this` below the callee and the arguments above it: the
            // layout every ordinary call expression compiles to. With no
            // arguments their register does not matter.
            let layout = callee >= 1
                && this == callee - 1
                && (argc == 0 || Some(args) == callee.checked_add(1));
            if layout && report.call_sites < u16::MAX {
                ops[at] = Op::CallIc {
                    dst,
                    callee,
                    argc,
                    site: report.call_sites,
                };
                report.call_sites += 1;
            }
            at += 1;
            continue;
        }
        if let Some(fused) = ops.get(at + 1).and_then(|&next| fuse_pair(ops[at], next)) {
            ops[at] = fused;
            report.fused += 1;
            at += 2;
        } else {
            at += 1;
        }
    }
    report
}
