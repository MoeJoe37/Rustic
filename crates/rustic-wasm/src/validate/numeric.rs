use crate::{Opcode, ValueType as Ty};
use Ty::{F32, F64, I32, I64};

pub(crate) fn effect(op: Opcode) -> Option<(&'static [Ty], Ty)> {
    Some(match op {
        Opcode::Core(0x41) => (&[], I32),
        Opcode::Core(0x42) => (&[], I64),
        Opcode::Core(0x43) => (&[], F32),
        Opcode::Core(0x44) => (&[], F64),
        Opcode::Core(0x45 | 0x67..=0x69 | 0xc0..=0xc1) => (&[I32], I32),
        Opcode::Core(0x46..=0x4f | 0x6a..=0x78) => (&[I32; 2], I32),
        Opcode::Core(0x50 | 0xa7) => (&[I64], I32),
        Opcode::Core(0x51..=0x5a) => (&[I64; 2], I32),
        Opcode::Core(0x5b..=0x60) => (&[F32; 2], I32),
        Opcode::Core(0x61..=0x66) => (&[F64; 2], I32),
        Opcode::Core(0x79..=0x7b | 0xc2..=0xc4) => (&[I64], I64),
        Opcode::Core(0x7c..=0x8a) => (&[I64; 2], I64),
        Opcode::Core(0x8b..=0x91) => (&[F32], F32),
        Opcode::Core(0x92..=0x98) => (&[F32; 2], F32),
        Opcode::Core(0x99..=0x9f) => (&[F64], F64),
        Opcode::Core(0xa0..=0xa6) => (&[F64; 2], F64),
        Opcode::Core(0xa8..=0xa9 | 0xbc) | Opcode::Misc(0..=1) => (&[F32], I32),
        Opcode::Core(0xaa..=0xab) | Opcode::Misc(2..=3) => (&[F64], I32),
        Opcode::Core(0xac..=0xad) => (&[I32], I64),
        Opcode::Core(0xae..=0xaf) | Opcode::Misc(4..=5) => (&[F32], I64),
        Opcode::Core(0xb0..=0xb1 | 0xbd) | Opcode::Misc(6..=7) => (&[F64], I64),
        Opcode::Core(0xb2..=0xb3 | 0xbe) => (&[I32], F32),
        Opcode::Core(0xb4..=0xb5) => (&[I64], F32),
        Opcode::Core(0xb6) => (&[F64], F32),
        Opcode::Core(0xb7..=0xb8) => (&[I32], F64),
        Opcode::Core(0xb9..=0xba | 0xbf) => (&[I64], F64),
        Opcode::Core(0xbb) => (&[F32], F64),
        _ => return None,
    })
}

/// Loaded or stored value type and natural alignment exponent.
pub(crate) fn memory_access(op: u8) -> (Ty, u8) {
    match op {
        0x28 | 0x36 => (I32, 2),
        0x29 | 0x37 => (I64, 3),
        0x2a | 0x38 => (F32, 2),
        0x2b | 0x39 => (F64, 3),
        0x2c..=0x2d | 0x3a => (I32, 0),
        0x2e..=0x2f | 0x3b => (I32, 1),
        0x30..=0x31 | 0x3c => (I64, 0),
        0x32..=0x33 | 0x3d => (I64, 1),
        0x34..=0x35 | 0x3e => (I64, 2),
        _ => unreachable!("decoder supplied a load or store opcode"),
    }
}

/// What a threads memory instruction does with its operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomicKind {
    /// `memory.atomic.notify`.
    Notify,
    /// `memory.atomic.wait32` or `wait64`.
    Wait,
    /// An atomic load, zero-extending narrow accesses.
    Load,
    /// An atomic store of the low bytes.
    Store,
    /// A read-modify-write returning the old value.
    Rmw(AtomicOp),
    /// A compare-exchange returning the old value.
    CompareExchange,
}

/// The binary operation of an atomic read-modify-write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomicOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
}

/// Value type, natural alignment exponent and operation of a `0xFE`
/// memory instruction. `atomic.fence` (0x03) has no memory access.
pub(crate) fn atomic_access(op: u32) -> Option<(Ty, u8, AtomicKind)> {
    // Each load/store/RMW group lists i32, i64, i32 8u, i32 16u, i64 8u,
    // i64 16u and i64 32u in that order.
    const SHAPES: [(Ty, u8); 7] = [
        (I32, 2),
        (I64, 3),
        (I32, 0),
        (I32, 1),
        (I64, 0),
        (I64, 1),
        (I64, 2),
    ];
    Some(match op {
        0x00 => (I32, 2, AtomicKind::Notify),
        0x01 => (I32, 2, AtomicKind::Wait),
        0x02 => (I64, 3, AtomicKind::Wait),
        0x10..=0x4e => {
            let group = (op - 0x10) / 7;
            let (ty, alignment) = SHAPES[((op - 0x10) % 7) as usize];
            let kind = match group {
                0 => AtomicKind::Load,
                1 => AtomicKind::Store,
                2 => AtomicKind::Rmw(AtomicOp::Add),
                3 => AtomicKind::Rmw(AtomicOp::Sub),
                4 => AtomicKind::Rmw(AtomicOp::And),
                5 => AtomicKind::Rmw(AtomicOp::Or),
                6 => AtomicKind::Rmw(AtomicOp::Xor),
                7 => AtomicKind::Rmw(AtomicOp::Exchange),
                _ => AtomicKind::CompareExchange,
            };
            (ty, alignment, kind)
        }
        _ => return None,
    })
}
