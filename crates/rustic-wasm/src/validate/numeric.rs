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
        Opcode::Simd(code) => return simd_effect(code),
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

const V: Ty = Ty::V128;

/// Operand and result types of a vector instruction without memory access.
/// Covers fixed-width and relaxed SIMD; reserved codes return `None`.
pub(crate) fn simd_effect(op: u32) -> Option<(&'static [Ty], Ty)> {
    Some(match op {
        0x0c => (&[], V),
        0x0d | 0x0e => (&[V, V], V),
        0x0f..=0x11 => (&[I32], V),
        0x12 => (&[I64], V),
        0x13 => (&[F32], V),
        0x14 => (&[F64], V),
        0x15 | 0x16 | 0x18 | 0x19 | 0x1b => (&[V], I32),
        0x1d => (&[V], I64),
        0x1f => (&[V], F32),
        0x21 => (&[V], F64),
        0x17 | 0x1a | 0x1c => (&[V, I32], V),
        0x1e => (&[V, I64], V),
        0x20 => (&[V, F32], V),
        0x22 => (&[V, F64], V),
        0x23..=0x4c | 0x4e..=0x51 => (&[V, V], V),
        0x4d => (&[V], V),
        0x52 => (&[V, V, V], V),
        0x53 | 0x63 | 0x64 | 0x83 | 0x84 | 0xa3 | 0xa4 | 0xc3 | 0xc4 => (&[V], I32),
        0x5e | 0x5f | 0x60..=0x62 | 0x67..=0x6a | 0x74 | 0x75 | 0x7a | 0x7c..=0x81 => (&[V], V),
        0x87..=0x8a | 0x94 | 0xa0 | 0xa1 | 0xa7..=0xaa | 0xc0 | 0xc1 | 0xc7..=0xca => (&[V], V),
        0xe0 | 0xe1 | 0xe3 | 0xec | 0xed | 0xef | 0xf8..=0xff => (&[V], V),
        0x65 | 0x66 | 0x6e..=0x73 | 0x76..=0x79 | 0x7b => (&[V, V], V),
        0x82 | 0x85 | 0x86 | 0x8e..=0x93 | 0x95..=0x99 | 0x9b..=0x9f => (&[V, V], V),
        0xae | 0xb1 | 0xb5..=0xba | 0xbc..=0xbf => (&[V, V], V),
        0xce | 0xd1 | 0xd5..=0xdf | 0xe4..=0xeb | 0xf0..=0xf7 => (&[V, V], V),
        0x6b..=0x6d | 0x8b..=0x8d | 0xab..=0xad | 0xcb..=0xcd => (&[V, I32], V),
        0x100 | 0x10d..=0x112 => (&[V, V], V),
        0x101..=0x104 => (&[V], V),
        0x105..=0x10c | 0x113 => (&[V, V, V], V),
        _ => return None,
    })
}

/// What a vector memory instruction does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimdMemory {
    /// Load 16 bytes, or extend, splat or zero-pad a narrower load.
    Load,
    /// Store all 16 bytes.
    Store,
    /// Replace one lane with loaded bytes.
    LoadLane,
    /// Store one lane.
    StoreLane,
}

/// Kind, natural alignment exponent and lane count of a vector memory access.
pub(crate) fn simd_memory(op: u32) -> Option<(SimdMemory, u8, u8)> {
    Some(match op {
        0x00 => (SimdMemory::Load, 4, 0),
        0x01..=0x06 => (SimdMemory::Load, 3, 0),
        0x07 => (SimdMemory::Load, 0, 0),
        0x08 => (SimdMemory::Load, 1, 0),
        0x09 | 0x5c => (SimdMemory::Load, 2, 0),
        0x0a | 0x5d => (SimdMemory::Load, 3, 0),
        0x0b => (SimdMemory::Store, 4, 0),
        0x54..=0x57 => (SimdMemory::LoadLane, (op - 0x54) as u8, 16 >> (op - 0x54)),
        0x58..=0x5b => (SimdMemory::StoreLane, (op - 0x58) as u8, 16 >> (op - 0x58)),
        _ => return None,
    })
}

/// Lane count addressed by an extract or replace instruction.
pub(crate) fn simd_lanes(op: u32) -> u8 {
    match op {
        0x15..=0x17 => 16,
        0x18..=0x1a => 8,
        0x1b | 0x1c | 0x1f | 0x20 => 4,
        _ => 2,
    }
}
