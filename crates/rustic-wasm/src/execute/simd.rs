//! Fixed-width and relaxed SIMD on 128-bit vectors.
//!
//! Vectors are little-endian `u128` values. Lane `i` of a shape occupies
//! bytes `i * width ..` of that encoding. Floating-point lanes follow the
//! scalar operators, including canonical NaN results. Relaxed operators use
//! the deterministic profile: every implementation-defined choice selects
//! its first allowed result.

use super::{Fault, Value};
use crate::Immediate;

macro_rules! lanes {
    ($name:ident, $back:ident, $ty:ty, $count:literal) => {
        fn $name(vector: u128) -> [$ty; $count] {
            let bytes = vector.to_le_bytes();
            let mut lanes = [<$ty>::default(); $count];
            const WIDTH: usize = 16 / $count;
            for (index, lane) in lanes.iter_mut().enumerate() {
                let mut item = [0u8; WIDTH];
                item.copy_from_slice(&bytes[index * WIDTH..(index + 1) * WIDTH]);
                *lane = <$ty>::from_le_bytes(item);
            }
            lanes
        }

        fn $back(lanes: [$ty; $count]) -> u128 {
            let mut bytes = [0u8; 16];
            const WIDTH: usize = 16 / $count;
            for (index, lane) in lanes.iter().enumerate() {
                bytes[index * WIDTH..(index + 1) * WIDTH].copy_from_slice(&lane.to_le_bytes());
            }
            u128::from_le_bytes(bytes)
        }
    };
}

lanes!(i8x16, from_i8x16, i8, 16);
lanes!(u8x16, from_u8x16, u8, 16);
lanes!(i16x8, from_i16x8, i16, 8);
lanes!(u16x8, from_u16x8, u16, 8);
lanes!(i32x4, from_i32x4, i32, 4);
lanes!(u32x4, from_u32x4, u32, 4);
lanes!(i64x2, from_i64x2, i64, 2);
lanes!(u64x2, from_u64x2, u64, 2);

fn f32x4(vector: u128) -> [f32; 4] {
    u32x4(vector).map(f32::from_bits)
}

fn f64x2(vector: u128) -> [f64; 2] {
    u64x2(vector).map(f64::from_bits)
}

fn canonical32(value: f32) -> u32 {
    if value.is_nan() {
        0x7fc0_0000
    } else {
        value.to_bits()
    }
}

fn canonical64(value: f64) -> u64 {
    if value.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        value.to_bits()
    }
}

fn from_f32x4(lanes: [f32; 4]) -> u128 {
    from_u32x4(lanes.map(canonical32))
}

fn from_f64x2(lanes: [f64; 2]) -> u128 {
    from_u64x2(lanes.map(canonical64))
}

fn map<T: Copy, U, const N: usize>(a: [T; N], f: impl Fn(T) -> U) -> [U; N] {
    a.map(f)
}

fn zip<T: Copy, U, const N: usize>(a: [T; N], b: [T; N], f: impl Fn(T, T) -> U) -> [U; N] {
    std::array::from_fn(|index| f(a[index], b[index]))
}

/// All-ones or zero lanes for a comparison.
macro_rules! mask {
    ($test:expr, $ty:ty) => {
        if $test { !0 as $ty } else { 0 as $ty }
    };
}

/// Scalar `fmin`/`fmax`: NaN propagates and -0 orders below +0.
macro_rules! min_max {
    ($name:ident, $float:ty, $bits:ty) => {
        fn $name(a: $float, b: $float, maximum: bool) -> $float {
            if a.is_nan() || b.is_nan() {
                <$float>::NAN
            } else if a == b {
                <$float>::from_bits(if maximum {
                    a.to_bits() & b.to_bits()
                } else {
                    a.to_bits() | b.to_bits()
                })
            } else if maximum {
                a.max(b)
            } else {
                a.min(b)
            }
        }
    };
}

min_max!(min_max32, f32, u32);
min_max!(min_max64, f64, u64);

fn float_unary32(op: u32, a: [f32; 4]) -> u128 {
    match op {
        0xe0 => from_u32x4(u32x4(from_f32x4_raw(a)).map(|bits| bits & !(1 << 31))),
        0xe1 => from_u32x4(u32x4(from_f32x4_raw(a)).map(|bits| bits ^ (1 << 31))),
        0xe3 => from_f32x4(map(a, f32::sqrt)),
        0x67 => from_f32x4(map(a, f32::ceil)),
        0x68 => from_f32x4(map(a, f32::floor)),
        0x69 => from_f32x4(map(a, f32::trunc)),
        _ => from_f32x4(map(a, f32::round_ties_even)),
    }
}

fn float_unary64(op: u32, a: [f64; 2]) -> u128 {
    match op {
        0xec => from_u64x2(u64x2(from_f64x2_raw(a)).map(|bits| bits & !(1 << 63))),
        0xed => from_u64x2(u64x2(from_f64x2_raw(a)).map(|bits| bits ^ (1 << 63))),
        0xef => from_f64x2(map(a, f64::sqrt)),
        0x74 => from_f64x2(map(a, f64::ceil)),
        0x75 => from_f64x2(map(a, f64::floor)),
        0x7a => from_f64x2(map(a, f64::trunc)),
        _ => from_f64x2(map(a, f64::round_ties_even)),
    }
}

fn from_f32x4_raw(lanes: [f32; 4]) -> u128 {
    from_u32x4(lanes.map(f32::to_bits))
}

fn from_f64x2_raw(lanes: [f64; 2]) -> u128 {
    from_u64x2(lanes.map(f64::to_bits))
}

/// Binary float lane operators share an order: add, sub, mul, div, min,
/// max, pmin, pmax.
fn float_binary32(op: u32, a: [f32; 4], b: [f32; 4]) -> u128 {
    from_f32x4(zip(a, b, |a, b| match op {
        0 => a + b,
        1 => a - b,
        2 => a * b,
        3 => a / b,
        4 => min_max32(a, b, false),
        5 => min_max32(a, b, true),
        6 => {
            if b < a {
                b
            } else {
                a
            }
        }
        _ => {
            if a < b {
                b
            } else {
                a
            }
        }
    }))
    .pipe(|vector| preserve_pseudo32(op, a, b, vector))
}

fn float_binary64(op: u32, a: [f64; 2], b: [f64; 2]) -> u128 {
    from_f64x2(zip(a, b, |a, b| match op {
        0 => a + b,
        1 => a - b,
        2 => a * b,
        3 => a / b,
        4 => min_max64(a, b, false),
        5 => min_max64(a, b, true),
        6 => {
            if b < a {
                b
            } else {
                a
            }
        }
        _ => {
            if a < b {
                b
            } else {
                a
            }
        }
    }))
    .pipe(|vector| preserve_pseudo64(op, a, b, vector))
}

/// `pmin`/`pmax` select an operand, so a NaN operand keeps its bits.
fn preserve_pseudo32(op: u32, a: [f32; 4], b: [f32; 4], vector: u128) -> u128 {
    if op < 6 {
        return vector;
    }
    from_u32x4(zip(a, b, |a, b| {
        let pick_b = if op == 6 { b < a } else { a < b };
        if pick_b { b.to_bits() } else { a.to_bits() }
    }))
}

fn preserve_pseudo64(op: u32, a: [f64; 2], b: [f64; 2], vector: u128) -> u128 {
    if op < 6 {
        return vector;
    }
    from_u64x2(zip(a, b, |a, b| {
        let pick_b = if op == 6 { b < a } else { a < b };
        if pick_b { b.to_bits() } else { a.to_bits() }
    }))
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}

impl Pipe for u128 {}

/// Integer lane operators in the order shared by each shape's opcode block:
/// add, add_sat_s, add_sat_u, sub, sub_sat_s, sub_sat_u.
macro_rules! int_arith {
    ($op:expr, $a:expr, $b:expr, $s:ty, $u:ty, $sl:ident, $ul:ident, $back:ident) => {{
        let (sa, sb) = ($sl($a), $sl($b));
        $back(match $op {
            0 => zip(sa, sb, <$s>::wrapping_add),
            1 => zip(sa, sb, <$s>::saturating_add),
            2 => zip($ul($a), $ul($b), |a, b| a.saturating_add(b) as $s),
            3 => zip(sa, sb, <$s>::wrapping_sub),
            4 => zip(sa, sb, <$s>::saturating_sub),
            _ => zip($ul($a), $ul($b), |a, b| a.saturating_sub(b) as $s),
        })
    }};
}

/// Min/max in the order min_s, min_u, max_s, max_u.
macro_rules! int_min_max {
    ($op:expr, $a:expr, $b:expr, $s:ty, $sl:ident, $ul:ident, $back:ident) => {{
        $back(match $op {
            0 => zip($sl($a), $sl($b), <$s>::min),
            1 => zip($ul($a), $ul($b), |a, b| a.min(b) as $s),
            2 => zip($sl($a), $sl($b), <$s>::max),
            _ => zip($ul($a), $ul($b), |a, b| a.max(b) as $s),
        })
    }};
}

/// Comparisons in the order eq, ne, lt_s, lt_u, gt_s, gt_u, le_s, le_u, ge_s, ge_u.
macro_rules! int_compare {
    ($op:expr, $a:expr, $b:expr, $s:ty, $sl:ident, $ul:ident, $back:ident) => {{
        let (sa, sb, ua, ub) = ($sl($a), $sl($b), $ul($a), $ul($b));
        let signed = |test: fn($s, $s) -> bool| zip(sa, sb, move |a, b| mask!(test(a, b), $s));
        $back(match $op {
            0 => signed(|a, b| a == b),
            1 => signed(|a, b| a != b),
            2 => signed(|a, b| a < b),
            3 => zip(ua, ub, |a, b| mask!(a < b, $s)),
            4 => signed(|a, b| a > b),
            5 => zip(ua, ub, |a, b| mask!(a > b, $s)),
            6 => signed(|a, b| a <= b),
            7 => zip(ua, ub, |a, b| mask!(a <= b, $s)),
            8 => signed(|a, b| a >= b),
            _ => zip(ua, ub, |a, b| mask!(a >= b, $s)),
        })
    }};
}

/// Shifts in the order shl, shr_s, shr_u. Counts wrap at the lane width.
macro_rules! int_shift {
    ($op:expr, $a:expr, $count:expr, $s:ty, $u:ty, $sl:ident, $ul:ident, $back:ident) => {{
        let count = ($count as u32) % <$s>::BITS;
        $back(match $op {
            0 => map($sl($a), |a| a.wrapping_shl(count)),
            1 => map($sl($a), |a| a.wrapping_shr(count)),
            _ => map($ul($a), |a| a.wrapping_shr(count) as $s),
        })
    }};
}

fn bitmask<const N: usize>(lanes: [bool; N]) -> i32 {
    lanes
        .iter()
        .enumerate()
        .fold(0, |mask, (index, &set)| mask | (i32::from(set) << index))
}

fn narrow16(a: [i16; 8], b: [i16; 8], signed: bool) -> u128 {
    let bytes: [u8; 16] = std::array::from_fn(|index| {
        let lane = if index < 8 { a[index] } else { b[index - 8] };
        if signed {
            lane.clamp(i8::MIN.into(), i8::MAX.into()) as i8 as u8
        } else {
            lane.clamp(0, u8::MAX.into()) as u8
        }
    });
    u128::from_le_bytes(bytes)
}

fn narrow32(a: [i32; 4], b: [i32; 4], signed: bool) -> u128 {
    from_u16x8(std::array::from_fn(|index| {
        let lane = if index < 4 { a[index] } else { b[index - 4] };
        if signed {
            lane.clamp(i16::MIN.into(), i16::MAX.into()) as i16 as u16
        } else {
            lane.clamp(0, u16::MAX.into()) as u16
        }
    }))
}

/// Widen the low or high half of the lanes, sign- or zero-extending.
macro_rules! extend {
    ($a:expr, $high:expr, $signed:expr, $sl:ident, $ul:ident, $wide:ty, $count:literal, $back:ident) => {{
        let base = if $high { $count } else { 0 };
        let (s, u) = ($sl($a), $ul($a));
        $back(std::array::from_fn::<$wide, $count, _>(|index| {
            if $signed {
                <$wide>::from(s[base + index])
            } else {
                <$wide>::from(u[base + index]) as $wide
            }
        }))
    }};
}

/// Multiply the widened low or high halves of both operands.
macro_rules! extmul {
    ($a:expr, $b:expr, $high:expr, $signed:expr, $sl:ident, $ul:ident, $wide:ty, $count:literal, $back:ident) => {{
        let base = if $high { $count } else { 0 };
        let (sa, ua, sb, ub) = ($sl($a), $ul($a), $sl($b), $ul($b));
        $back(std::array::from_fn::<$wide, $count, _>(|index| {
            let i = base + index;
            if $signed {
                <$wide>::from(sa[i]).wrapping_mul(<$wide>::from(sb[i]))
            } else {
                (<$wide>::from(ua[i]) as $wide).wrapping_mul(<$wide>::from(ub[i]) as $wide)
            }
        }))
    }};
}

fn q15mulr(a: i16, b: i16) -> i16 {
    ((i32::from(a) * i32::from(b) + 0x4000) >> 15).clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

fn trunc_sat32(value: f32, signed: bool) -> i32 {
    if signed {
        value as i32
    } else {
        value as u32 as i32
    }
}

fn trunc_sat64(value: f64, signed: bool) -> i32 {
    if signed {
        value as i32
    } else {
        value as u32 as i32
    }
}

fn swizzle(a: u128, indices: u128) -> u128 {
    let bytes = a.to_le_bytes();
    u128::from_le_bytes(
        indices
            .to_le_bytes()
            .map(|index| bytes.get(usize::from(index)).copied().unwrap_or(0)),
    )
}

fn i16_dot(a: u128, b: u128) -> [i16; 8] {
    let (a, b) = (i8x16(a), i8x16(b));
    std::array::from_fn(|index| {
        let first = i16::from(a[2 * index]) * i16::from(b[2 * index]);
        first.wrapping_add(i16::from(a[2 * index + 1]) * i16::from(b[2 * index + 1]))
    })
}

fn vector(value: Value) -> u128 {
    let Value::V128(bits) = value else {
        unreachable!("validated vector operand")
    };
    bits
}

/// Evaluate a vector instruction without memory access. Operands are in
/// stack order; validation fixed their number and types.
pub(super) fn evaluate(op: u32, immediate: &Immediate, args: &[Value]) -> Result<Value, Fault> {
    use Value::{F32, F64, I32, I64, V128};
    let a = || vector(args[0]);
    let b = || vector(args[1]);
    let c = || vector(args[2]);
    let lane = || match immediate {
        Immediate::Lane(lane) => usize::from(*lane),
        _ => unreachable!("validated lane immediate"),
    };
    Ok(match op {
        0x0c => match immediate {
            Immediate::V128(bits) => V128(*bits),
            _ => unreachable!("validated vector constant"),
        },
        0x0d => {
            let Immediate::Shuffle(lanes) = immediate else {
                unreachable!("validated shuffle immediate")
            };
            let bytes = [a().to_le_bytes(), b().to_le_bytes()].concat();
            V128(u128::from_le_bytes(
                lanes.map(|index| bytes[usize::from(index)]),
            ))
        }
        0x0e | 0x100 => V128(swizzle(a(), b())),
        0x0f => V128(from_i8x16([i32_of(args[0]) as i8; 16])),
        0x10 => V128(from_i16x8([i32_of(args[0]) as i16; 8])),
        0x11 => V128(from_i32x4([i32_of(args[0]); 4])),
        0x12 => V128(from_i64x2([i64_of(args[0]); 2])),
        0x13 => V128(from_u32x4([f32_of(args[0]); 4])),
        0x14 => V128(from_u64x2([f64_of(args[0]); 2])),
        0x15 => I32(i32::from(i8x16(a())[lane()])),
        0x16 => I32(i32::from(u8x16(a())[lane()])),
        0x18 => I32(i32::from(i16x8(a())[lane()])),
        0x19 => I32(i32::from(u16x8(a())[lane()])),
        0x1b => I32(i32x4(a())[lane()]),
        0x1d => I64(i64x2(a())[lane()]),
        0x1f => F32(u32x4(a())[lane()]),
        0x21 => F64(u64x2(a())[lane()]),
        0x17 => {
            let mut lanes = i8x16(a());
            lanes[lane()] = i32_of(args[1]) as i8;
            V128(from_i8x16(lanes))
        }
        0x1a => {
            let mut lanes = i16x8(a());
            lanes[lane()] = i32_of(args[1]) as i16;
            V128(from_i16x8(lanes))
        }
        0x1c => {
            let mut lanes = i32x4(a());
            lanes[lane()] = i32_of(args[1]);
            V128(from_i32x4(lanes))
        }
        0x1e => {
            let mut lanes = i64x2(a());
            lanes[lane()] = i64_of(args[1]);
            V128(from_i64x2(lanes))
        }
        0x20 => {
            let mut lanes = u32x4(a());
            lanes[lane()] = f32_of(args[1]);
            V128(from_u32x4(lanes))
        }
        0x22 => {
            let mut lanes = u64x2(a());
            lanes[lane()] = f64_of(args[1]);
            V128(from_u64x2(lanes))
        }
        0x23..=0x2c => V128(int_compare!(
            op - 0x23,
            a(),
            b(),
            i8,
            i8x16,
            u8x16,
            from_i8x16
        )),
        0x2d..=0x36 => V128(int_compare!(
            op - 0x2d,
            a(),
            b(),
            i16,
            i16x8,
            u16x8,
            from_i16x8
        )),
        0x37..=0x40 => V128(int_compare!(
            op - 0x37,
            a(),
            b(),
            i32,
            i32x4,
            u32x4,
            from_i32x4
        )),
        0x41..=0x46 => {
            let (x, y) = (f32x4(a()), f32x4(b()));
            V128(from_i32x4(zip(x, y, |x, y| {
                mask!(float_compare(op - 0x41, x.partial_cmp(&y)), i32)
            })))
        }
        0x47..=0x4c => {
            let (x, y) = (f64x2(a()), f64x2(b()));
            V128(from_i64x2(zip(x, y, |x, y| {
                mask!(float_compare(op - 0x47, x.partial_cmp(&y)), i64)
            })))
        }
        0x4d => V128(!a()),
        0x4e => V128(a() & b()),
        0x4f => V128(a() & !b()),
        0x50 => V128(a() | b()),
        0x51 => V128(a() ^ b()),
        0x52 | 0x109..=0x10c => V128((a() & c()) | (b() & !c())),
        0x53 => I32(i32::from(a() != 0)),
        0x5e => {
            let [x, y] = f64x2(a());
            V128(from_u32x4([
                canonical32(x as f32),
                canonical32(y as f32),
                0,
                0,
            ]))
        }
        0x5f => {
            let [x, y, _, _] = f32x4(a());
            V128(from_f64x2([f64::from(x), f64::from(y)]))
        }
        0x60 => V128(from_i8x16(map(i8x16(a()), i8::wrapping_abs))),
        0x61 => V128(from_i8x16(map(i8x16(a()), i8::wrapping_neg))),
        0x62 => V128(from_u8x16(map(u8x16(a()), |x| x.count_ones() as u8))),
        0x63 => I32(i32::from(u8x16(a()).iter().all(|&x| x != 0))),
        0x64 => I32(bitmask(map(i8x16(a()), |x| x < 0))),
        0x65 | 0x66 => V128(narrow16(i16x8(a()), i16x8(b()), op == 0x65)),
        0x67..=0x6a | 0xe0 | 0xe1 | 0xe3 => V128(float_unary32(op, f32x4(a()))),
        0x74 | 0x75 | 0x7a | 0x94 | 0xec | 0xed | 0xef => V128(float_unary64(op, f64x2(a()))),
        0x6b..=0x6d => V128(int_shift!(
            op - 0x6b,
            a(),
            i32_of(args[1]),
            i8,
            u8,
            i8x16,
            u8x16,
            from_i8x16
        )),
        0x6e..=0x73 => V128(int_arith!(
            op - 0x6e,
            a(),
            b(),
            i8,
            u8,
            i8x16,
            u8x16,
            from_i8x16
        )),
        0x76..=0x79 => V128(int_min_max!(
            op - 0x76,
            a(),
            b(),
            i8,
            i8x16,
            u8x16,
            from_i8x16
        )),
        0x7b => V128(from_u8x16(zip(u8x16(a()), u8x16(b()), |x, y| {
            (u16::from(x) + u16::from(y)).div_ceil(2) as u8
        }))),
        0x7c => {
            let x = i8x16(a());
            V128(from_i16x8(std::array::from_fn(|i| {
                i16::from(x[2 * i]) + i16::from(x[2 * i + 1])
            })))
        }
        0x7d => {
            let x = u8x16(a());
            V128(from_u16x8(std::array::from_fn(|i| {
                u16::from(x[2 * i]) + u16::from(x[2 * i + 1])
            })))
        }
        0x7e => {
            let x = i16x8(a());
            V128(from_i32x4(std::array::from_fn(|i| {
                i32::from(x[2 * i]) + i32::from(x[2 * i + 1])
            })))
        }
        0x7f => {
            let x = u16x8(a());
            V128(from_u32x4(std::array::from_fn(|i| {
                u32::from(x[2 * i]) + u32::from(x[2 * i + 1])
            })))
        }
        0x80 => V128(from_i16x8(map(i16x8(a()), i16::wrapping_abs))),
        0x81 => V128(from_i16x8(map(i16x8(a()), i16::wrapping_neg))),
        0x82 | 0x111 => V128(from_i16x8(zip(i16x8(a()), i16x8(b()), q15mulr))),
        0x83 => I32(i32::from(u16x8(a()).iter().all(|&x| x != 0))),
        0x84 => I32(bitmask(map(i16x8(a()), |x| x < 0))),
        0x85 | 0x86 => V128(narrow32(i32x4(a()), i32x4(b()), op == 0x85)),
        0x87..=0x8a => V128(extend!(
            a(),
            op & 1 == 0,
            op < 0x89,
            i8x16,
            u8x16,
            i16,
            8,
            from_i16x8
        )),
        0x8b..=0x8d => V128(int_shift!(
            op - 0x8b,
            a(),
            i32_of(args[1]),
            i16,
            u16,
            i16x8,
            u16x8,
            from_i16x8
        )),
        0x8e..=0x93 => V128(int_arith!(
            op - 0x8e,
            a(),
            b(),
            i16,
            u16,
            i16x8,
            u16x8,
            from_i16x8
        )),
        0x95 => V128(from_i16x8(zip(i16x8(a()), i16x8(b()), i16::wrapping_mul))),
        0x96..=0x99 => V128(int_min_max!(
            op - 0x96,
            a(),
            b(),
            i16,
            i16x8,
            u16x8,
            from_i16x8
        )),
        0x9b => V128(from_u16x8(zip(u16x8(a()), u16x8(b()), |x, y| {
            (u32::from(x) + u32::from(y)).div_ceil(2) as u16
        }))),
        0x9c..=0x9f => V128(extmul!(
            a(),
            b(),
            op & 1 == 1,
            op < 0x9e,
            i8x16,
            u8x16,
            i16,
            8,
            from_i16x8
        )),
        0xa0 => V128(from_i32x4(map(i32x4(a()), i32::wrapping_abs))),
        0xa1 => V128(from_i32x4(map(i32x4(a()), i32::wrapping_neg))),
        0xa3 => I32(i32::from(u32x4(a()).iter().all(|&x| x != 0))),
        0xa4 => I32(bitmask(map(i32x4(a()), |x| x < 0))),
        0xa7..=0xaa => V128(extend!(
            a(),
            op & 1 == 0,
            op < 0xa9,
            i16x8,
            u16x8,
            i32,
            4,
            from_i32x4
        )),
        0xab..=0xad => V128(int_shift!(
            op - 0xab,
            a(),
            i32_of(args[1]),
            i32,
            u32,
            i32x4,
            u32x4,
            from_i32x4
        )),
        0xae => V128(from_i32x4(zip(i32x4(a()), i32x4(b()), i32::wrapping_add))),
        0xb1 => V128(from_i32x4(zip(i32x4(a()), i32x4(b()), i32::wrapping_sub))),
        0xb5 => V128(from_i32x4(zip(i32x4(a()), i32x4(b()), i32::wrapping_mul))),
        0xb6..=0xb9 => V128(int_min_max!(
            op - 0xb6,
            a(),
            b(),
            i32,
            i32x4,
            u32x4,
            from_i32x4
        )),
        0xba => {
            let (x, y) = (i16x8(a()), i16x8(b()));
            V128(from_i32x4(std::array::from_fn(|i| {
                (i32::from(x[2 * i]) * i32::from(y[2 * i]))
                    .wrapping_add(i32::from(x[2 * i + 1]) * i32::from(y[2 * i + 1]))
            })))
        }
        0xbc..=0xbf => V128(extmul!(
            a(),
            b(),
            op & 1 == 1,
            op < 0xbe,
            i16x8,
            u16x8,
            i32,
            4,
            from_i32x4
        )),
        0xc0 => V128(from_i64x2(map(i64x2(a()), i64::wrapping_abs))),
        0xc1 => V128(from_i64x2(map(i64x2(a()), i64::wrapping_neg))),
        0xc3 => I32(i32::from(u64x2(a()).iter().all(|&x| x != 0))),
        0xc4 => I32(bitmask(map(i64x2(a()), |x| x < 0))),
        0xc7..=0xca => V128(extend!(
            a(),
            op & 1 == 0,
            op < 0xc9,
            i32x4,
            u32x4,
            i64,
            2,
            from_i64x2
        )),
        0xcb..=0xcd => V128(int_shift!(
            op - 0xcb,
            a(),
            i32_of(args[1]),
            i64,
            u64,
            i64x2,
            u64x2,
            from_i64x2
        )),
        0xce => V128(from_i64x2(zip(i64x2(a()), i64x2(b()), i64::wrapping_add))),
        0xd1 => V128(from_i64x2(zip(i64x2(a()), i64x2(b()), i64::wrapping_sub))),
        0xd5 => V128(from_i64x2(zip(i64x2(a()), i64x2(b()), i64::wrapping_mul))),
        0xd6..=0xdb => {
            let (x, y) = (i64x2(a()), i64x2(b()));
            V128(from_i64x2(zip(x, y, |x, y| {
                mask!(
                    match op {
                        0xd6 => x == y,
                        0xd7 => x != y,
                        0xd8 => x < y,
                        0xd9 => x > y,
                        0xda => x <= y,
                        _ => x >= y,
                    },
                    i64
                )
            })))
        }
        0xdc..=0xdf => V128(extmul!(
            a(),
            b(),
            op & 1 == 1,
            op < 0xde,
            i32x4,
            u32x4,
            i64,
            2,
            from_i64x2
        )),
        0xe4..=0xeb => V128(float_binary32(op - 0xe4, f32x4(a()), f32x4(b()))),
        0xf0..=0xf7 => V128(float_binary64(op - 0xf0, f64x2(a()), f64x2(b()))),
        0xf8 | 0xf9 | 0x101 | 0x102 => {
            let signed = matches!(op, 0xf8 | 0x101);
            V128(from_i32x4(map(f32x4(a()), |x| trunc_sat32(x, signed))))
        }
        0xfa => V128(from_f32x4(map(i32x4(a()), |x| x as f32))),
        0xfb => V128(from_f32x4(map(u32x4(a()), |x| x as f32))),
        0xfc | 0xfd | 0x103 | 0x104 => {
            let signed = matches!(op, 0xfc | 0x103);
            let [x, y] = f64x2(a());
            V128(from_i32x4([
                trunc_sat64(x, signed),
                trunc_sat64(y, signed),
                0,
                0,
            ]))
        }
        0xfe => {
            let [x, y, _, _] = i32x4(a());
            V128(from_f64x2([f64::from(x), f64::from(y)]))
        }
        0xff => {
            let [x, y, _, _] = u32x4(a());
            V128(from_f64x2([f64::from(x), f64::from(y)]))
        }
        0x105 | 0x106 => {
            let negate = op == 0x106;
            let (x, y, z) = (f32x4(a()), f32x4(b()), f32x4(c()));
            V128(from_f32x4(std::array::from_fn(|i| {
                let product = canonical_f32(x[i] * y[i]);
                canonical_f32(if negate { -product } else { product }) + z[i]
            })))
        }
        0x107 | 0x108 => {
            let negate = op == 0x108;
            let (x, y, z) = (f64x2(a()), f64x2(b()), f64x2(c()));
            V128(from_f64x2(std::array::from_fn(|i| {
                let product = canonical_f64(x[i] * y[i]);
                canonical_f64(if negate { -product } else { product }) + z[i]
            })))
        }
        0x10d | 0x10e => V128(float_binary32(op - 0x10d + 4, f32x4(a()), f32x4(b()))),
        0x10f | 0x110 => V128(float_binary64(op - 0x10f + 4, f64x2(a()), f64x2(b()))),
        0x112 => V128(from_i16x8(i16_dot(a(), b()))),
        0x113 => {
            let pairs = i16_dot(a(), b());
            let addend = i32x4(c());
            V128(from_i32x4(std::array::from_fn(|i| {
                (i32::from(pairs[2 * i]) + i32::from(pairs[2 * i + 1])).wrapping_add(addend[i])
            })))
        }
        _ => return Err(Fault::UnsupportedInstruction),
    })
}

fn canonical_f32(value: f32) -> f32 {
    f32::from_bits(canonical32(value))
}

fn canonical_f64(value: f64) -> f64 {
    f64::from_bits(canonical64(value))
}

/// Float comparisons in the order eq, ne, lt, gt, le, ge.
fn float_compare(op: u32, ordering: Option<std::cmp::Ordering>) -> bool {
    use std::cmp::Ordering::{Equal, Greater, Less};
    match (op, ordering) {
        (1, None) => true,
        (_, None) => false,
        (0, Some(order)) => order == Equal,
        (1, Some(order)) => order != Equal,
        (2, Some(order)) => order == Less,
        (3, Some(order)) => order == Greater,
        (4, Some(order)) => order != Greater,
        (_, Some(order)) => order != Less,
    }
}

fn i32_of(value: Value) -> i32 {
    let Value::I32(value) = value else {
        unreachable!("validated i32 operand")
    };
    value
}

fn i64_of(value: Value) -> i64 {
    let Value::I64(value) = value else {
        unreachable!("validated i64 operand")
    };
    value
}

fn f32_of(value: Value) -> u32 {
    let Value::F32(bits) = value else {
        unreachable!("validated f32 operand")
    };
    bits
}

fn f64_of(value: Value) -> u64 {
    let Value::F64(bits) = value else {
        unreachable!("validated f64 operand")
    };
    bits
}

/// Load `width` bytes from `bytes` into a vector for a memory instruction.
pub(super) fn load(op: u32, bytes: &[u8], current: u128, lane: u8) -> u128 {
    let mut buffer = [0u8; 16];
    buffer[..bytes.len()].copy_from_slice(bytes);
    let low = u128::from_le_bytes(buffer);
    let narrow = u64::from_le_bytes(buffer[..8].try_into().expect("eight bytes"));
    match op {
        0x00 | 0x5c | 0x5d => low,
        0x01..=0x06 => {
            let half = u128::from(narrow) | (u128::from(narrow) << 64);
            match op {
                0x01 | 0x02 => extend!(half, false, op == 0x01, i8x16, u8x16, i16, 8, from_i16x8),
                0x03 | 0x04 => extend!(half, false, op == 0x03, i16x8, u16x8, i32, 4, from_i32x4),
                _ => extend!(half, false, op == 0x05, i32x4, u32x4, i64, 2, from_i64x2),
            }
        }
        0x07 => from_u8x16([buffer[0]; 16]),
        0x08 => from_u16x8([u16::from_le_bytes([buffer[0], buffer[1]]); 8]),
        0x09 => from_u32x4([narrow as u32; 4]),
        0x0a => from_u64x2([narrow; 2]),
        _ => {
            let width = bytes.len();
            let mut lanes = current.to_le_bytes();
            let start = usize::from(lane) * width;
            lanes[start..start + width].copy_from_slice(bytes);
            u128::from_le_bytes(lanes)
        }
    }
}

/// Bytes stored by `v128.store` or a lane store.
pub(super) fn stored(value: u128, width: usize, lane: u8) -> [u8; 16] {
    let bytes = value.to_le_bytes();
    let mut out = [0u8; 16];
    let start = usize::from(lane) * width;
    out[..width].copy_from_slice(&bytes[start..start + width]);
    out
}

impl super::state::State<'_> {
    /// Execute a vector load or store. `vector` is the stored value or the
    /// vector whose lane a lane load replaces.
    pub(super) fn simd_access(
        &mut self,
        op: u32,
        memory: u32,
        address: u64,
        vector: Option<u128>,
        lane: u8,
        offset: usize,
    ) -> Result<Option<Value>, super::ExecutionError> {
        use crate::validate::numeric::{SimdMemory, simd_memory};
        let (kind, alignment, _) = simd_memory(op).expect("validated vector memory opcode");
        let memory = &self.memories[memory as usize];
        let width = 1usize << alignment;
        let range = super::state::checked_range(
            memory.len(),
            address,
            width as u64,
            offset,
            Fault::MemoryOutOfBounds,
        )?;
        match kind {
            SimdMemory::Store | SimdMemory::StoreLane => {
                let lane = if kind == SimdMemory::Store { 0 } else { lane };
                let bytes = stored(vector.expect("stored vector"), width, lane);
                memory.write(|target| target[range].copy_from_slice(&bytes[..width]));
                Ok(None)
            }
            SimdMemory::Load | SimdMemory::LoadLane => {
                let loaded =
                    memory.read(|source| load(op, &source[range], vector.unwrap_or(0), lane));
                Ok(Some(Value::V128(loaded)))
            }
        }
    }
}
