//! Threads-proposal memory instructions for one agent.
//!
//! Shared memories never leave the agent that allocated them, so every
//! access is trivially sequentially consistent and no other agent can
//! notify a waiter. A wait whose value matches either reports a timeout
//! immediately, as no notification can arrive before it expires, or traps
//! when it would never return.

use super::state::{State, checked_range};
use super::*;
use crate::validate::numeric::{AtomicKind, AtomicOp, atomic_access};

/// Operands of one atomic memory instruction, below its address.
pub(super) struct AtomicOperands {
    /// The stored, combined or expected value, or the notify count.
    pub(super) first: Option<Value>,
    /// The replacement of a compare-exchange or the timeout of a wait.
    pub(super) second: Option<Value>,
}

impl State<'_> {
    pub(super) fn atomic(
        &mut self,
        code: u32,
        memory: u32,
        address: u64,
        operands: AtomicOperands,
        can_block: bool,
        offset: usize,
    ) -> Result<Option<Value>, ExecutionError> {
        let (ty, alignment, kind) = atomic_access(code).expect("validated atomic opcode");
        let memory = &self.memories[memory as usize];
        if kind == AtomicKind::Wait && !memory.is_shared() {
            return Err(error(offset, Fault::ExpectedSharedMemory));
        }
        let len = 1usize << alignment;
        let range = checked_range(
            memory.len(),
            address,
            len as u64,
            offset,
            Fault::MemoryOutOfBounds,
        )?;
        if address % len as u64 != 0 {
            return Err(error(offset, Fault::UnalignedAtomic));
        }
        let mask = if len == 8 {
            u64::MAX
        } else {
            (1u64 << (8 * len)) - 1
        };
        let read = || {
            memory.read(|bytes| {
                let mut buffer = [0u8; 8];
                buffer[..len].copy_from_slice(&bytes[range.clone()]);
                u64::from_le_bytes(buffer)
            })
        };
        let write = |bits: u64| {
            memory.write(|bytes| bytes[range.clone()].copy_from_slice(&bits.to_le_bytes()[..len]));
        };
        let result = |bits: u64| match ty {
            ValueType::I32 => Value::I32(bits as i32),
            _ => Value::I64(bits as i64),
        };
        let first = operands.first.map(bits);
        Ok(match kind {
            AtomicKind::Notify => Some(Value::I32(0)),
            AtomicKind::Wait => {
                if !can_block {
                    return Err(error(offset, Fault::AtomicWaitUnavailable));
                }
                if read() != first.expect("expected value") & mask {
                    Some(Value::I32(1))
                } else if operands.second.map(bits).expect("timeout") as i64 >= 0 {
                    Some(Value::I32(2))
                } else {
                    return Err(error(offset, Fault::AtomicWaitDeadlock));
                }
            }
            AtomicKind::Load => Some(result(read())),
            AtomicKind::Store => {
                write(first.expect("stored value") & mask);
                None
            }
            AtomicKind::Rmw(op) => {
                let old = read();
                let operand = first.expect("operand");
                let new = match op {
                    AtomicOp::Add => old.wrapping_add(operand),
                    AtomicOp::Sub => old.wrapping_sub(operand),
                    AtomicOp::And => old & operand,
                    AtomicOp::Or => old | operand,
                    AtomicOp::Xor => old ^ operand,
                    AtomicOp::Exchange => operand,
                };
                write(new & mask);
                Some(result(old))
            }
            AtomicKind::CompareExchange => {
                let old = read();
                if old == first.expect("expected value") & mask {
                    write(operands.second.map(bits).expect("replacement") & mask);
                }
                Some(result(old))
            }
        })
    }
}

fn bits(value: Value) -> u64 {
    match value {
        Value::I32(value) => u64::from(value as u32),
        Value::I64(value) => value as u64,
        Value::F32(bits) => u64::from(bits),
        Value::F64(bits) => bits,
        Value::V128(_) => unreachable!("validated atomic operand"),
    }
}
