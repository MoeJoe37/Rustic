mod common;

use common::{decode, module, short_len};
use rustic_base::CancellationToken;
use rustic_wasm::{
    ExecutionErrorKind as Fault, Instance, InstanceLimits, ValidationErrorKind, Value,
    validate_module,
};

fn leb(mut value: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            bytes.push(byte);
            return bytes;
        }
        bytes.push(byte | 0x80);
    }
}

fn simd(op: u32) -> Vec<u8> {
    [vec![0xfd], leb(op)].concat()
}

fn type_code(value: Value) -> u8 {
    match value {
        Value::I32(_) => 0x7f,
        Value::I64(_) => 0x7e,
        Value::F32(_) => 0x7d,
        Value::F64(_) => 0x7c,
        Value::V128(_) => 0x7b,
    }
}

/// One exported function `run` taking `args` as locals and ending with `code`,
/// with one page of memory.
fn program(args: &[Value], result: u8, code: &[u8]) -> Vec<u8> {
    let mut ty = vec![1, 0x60, args.len() as u8];
    ty.extend(args.iter().map(|&value| type_code(value)));
    ty.extend([1, result]);
    let mut body = vec![0];
    for index in 0..args.len() {
        body.extend([0x20, index as u8]);
    }
    body.extend(code);
    body.push(0x0b);
    let mut bodies = vec![1, short_len(&body)];
    bodies.extend(body);
    module(&[
        (1, &ty),
        (3, &[1, 0]),
        (5, &[1, 0, 1]),
        (7, &[1, 3, b'r', b'u', b'n', 0, 0]),
        (10, &bodies),
    ])
}

fn run_program(bytes: &[u8], args: &[Value]) -> Result<Value, Fault> {
    let token = CancellationToken::default();
    let module = validate_module(decode(bytes).unwrap(), Default::default(), &token).unwrap();
    let mut instance =
        Instance::instantiate_owned(module, InstanceLimits::default(), &token).unwrap();
    instance
        .invoke("run", args, &token)
        .map(|results| results[0])
        .map_err(|error| error.kind)
}

fn run(args: &[Value], result: u8, code: &[u8]) -> Value {
    run_program(&program(args, result, code), args).unwrap()
}

fn v(bytes: [u8; 16]) -> Value {
    Value::V128(u128::from_le_bytes(bytes))
}

fn i16s(lanes: [i16; 8]) -> Value {
    let mut bytes = [0u8; 16];
    for (index, lane) in lanes.iter().enumerate() {
        bytes[2 * index..2 * index + 2].copy_from_slice(&lane.to_le_bytes());
    }
    v(bytes)
}

fn i32s(lanes: [i32; 4]) -> Value {
    let mut bytes = [0u8; 16];
    for (index, lane) in lanes.iter().enumerate() {
        bytes[4 * index..4 * index + 4].copy_from_slice(&lane.to_le_bytes());
    }
    v(bytes)
}

fn f32s(lanes: [f32; 4]) -> Value {
    i32s(lanes.map(|lane| lane.to_bits() as i32))
}

fn u32_bits(lanes: [u32; 4]) -> Value {
    i32s(lanes.map(|lane| lane as i32))
}

fn i64s(lanes: [i64; 2]) -> Value {
    Value::V128(u128::from(lanes[0] as u64) | (u128::from(lanes[1] as u64) << 64))
}

const V: u8 = 0x7b;

#[test]
fn integer_lanes_wrap_saturate_and_widen_per_shape() {
    let a = v([120, 250, 0x80, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let b = v([10, 10, 0x80, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        run(&[a, b], V, &simd(0x6f)),
        v([127, 0x04, 0x80, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    );
    assert_eq!(
        run(&[a, b], V, &simd(0x70)),
        v([130, 255, 255, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    );
    assert_eq!(
        run(&[a, b], V, &simd(0x7b)),
        v([65, 130, 128, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    );
    let min = i16s([i16::MIN, 3, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        run(&[min, min], V, &simd(0x82)),
        i16s([i16::MAX, 0, 0, 0, 0, 0, 0, 0])
    );
    let x = i16s([1, 2, 3, 4, -1, -1, i16::MIN, i16::MIN]);
    let y = i16s([5, 6, 7, 8, 1, 1, i16::MIN, i16::MIN]);
    assert_eq!(run(&[x, y], V, &simd(0xba)), i32s([17, 53, -2, i32::MIN]));
    let wide = i32s([70_000, -70_000, 5, -5]);
    assert_eq!(
        run(&[wide, wide], V, &simd(0x85)),
        i16s([i16::MAX, i16::MIN, 5, -5, i16::MAX, i16::MIN, 5, -5])
    );
    assert_eq!(
        run(&[wide, wide], V, &simd(0x86)),
        i16s([-1, 0, 5, 0, -1, 0, 5, 0])
    );
    // i16x8.extend_high_i8x16_s and extmul_low_i8x16_u.
    let bytes = v([0, 0, 0, 0, 0, 0, 0, 0, 0xff, 1, 0x80, 0, 0, 0, 0, 0x7f]);
    assert_eq!(
        run(&[bytes], V, &simd(0x88)),
        i16s([-1, 1, -128, 0, 0, 0, 0, 127])
    );
    let wide_bytes = v([0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        run(&[wide_bytes, wide_bytes], V, &simd(0x9e)),
        i16s([-511, 4, 0, 0, 0, 0, 0, 0])
    );
    // i64x2.mul, i64x2.lt_s and i32x4.shl by a count that wraps.
    let p = i64s([i64::MAX, -3]);
    let q = i64s([2, 4]);
    assert_eq!(run(&[p, q], V, &simd(0xd5)), i64s([-2, -12]));
    assert_eq!(run(&[p, q], V, &simd(0xd8)), i64s([0, -1]));
    let shifted = run(
        &[i32s([1, -1, 3, i32::MIN]), Value::I32(33)],
        V,
        &simd(0xab),
    );
    assert_eq!(shifted, i32s([2, -2, 6, 0]));
    assert_eq!(
        run(&[i32s([-1, 1, -5, 0])], 0x7f, &simd(0xa4)),
        Value::I32(0b0101)
    );
    assert_eq!(
        run(&[i32s([-1, 1, -5, 0])], 0x7f, &simd(0xa3)),
        Value::I32(0)
    );
    assert_eq!(run(&[i32s([0, 0, 0, 1])], 0x7f, &simd(0x53)), Value::I32(1));
}

#[test]
fn lanes_shuffle_swizzle_extract_and_replace() {
    let a = v(std::array::from_fn(|index| index as u8));
    let b = v(std::array::from_fn(|index| 0x80 | index as u8));
    let mut shuffle = simd(0x0d);
    shuffle.extend([31, 0, 16, 15, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3]);
    assert_eq!(
        run(&[a, b], V, &shuffle),
        v([0x8f, 0, 0x80, 15, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3])
    );
    let indices = v([15, 16, 255, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    assert_eq!(
        run(&[b, indices], V, &simd(0x0e)),
        v([
            0x8f, 0, 0, 0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x8b,
            0x8c
        ])
    );
    let mut extract = simd(0x15);
    extract.push(3);
    assert_eq!(run(&[b], 0x7f, &extract), Value::I32(-125));
    let mut extract_u = simd(0x16);
    extract_u.push(3);
    assert_eq!(run(&[b], 0x7f, &extract_u), Value::I32(0x83));
    let mut replace = simd(0x1e);
    replace.push(1);
    assert_eq!(
        run(&[i64s([1, 2]), Value::I64(-9)], V, &replace),
        i64s([1, -9])
    );
    assert_eq!(
        run(&[Value::I32(0x1234)], V, &simd(0x10)),
        i16s([0x1234; 8])
    );
}

#[test]
fn float_lanes_follow_scalar_nan_zero_and_conversion_rules() {
    let a = f32s([-0.0, f32::NAN, 1.5, -2.0]);
    let b = f32s([0.0, 1.0, f32::INFINITY, -2.5]);
    assert_eq!(
        run(&[a, b], V, &simd(0xe8)),
        u32_bits([
            0x8000_0000,
            0x7fc0_0000,
            1.5f32.to_bits(),
            (-2.5f32).to_bits()
        ])
    );
    assert_eq!(
        run(&[a, b], V, &simd(0xe9)),
        u32_bits([0, 0x7fc0_0000, f32::INFINITY.to_bits(), (-2.0f32).to_bits()])
    );
    // pmin selects an operand bit-for-bit, so a NaN payload survives.
    let payload = u32_bits([0x7fa0_0001, 0, 0, 0]);
    assert_eq!(
        run(&[payload, f32s([1.0, 0.0, 0.0, 0.0])], V, &simd(0xea)),
        u32_bits([0x7fa0_0001, 0, 0, 0])
    );
    assert_eq!(
        run(&[f32s([f32::NAN, -1.0, 5e9, 7.9])], V, &simd(0xf9)),
        u32_bits([0, 0, u32::MAX, 7])
    );
    assert_eq!(
        run(&[f32s([2.5, -2.5, 3.5, -0.5])], V, &simd(0x6a)),
        f32s([2.0, -2.0, 4.0, -0.0])
    );
    let doubles =
        Value::V128(u128::from(1.5f64.to_bits()) | (u128::from(f64::MAX.to_bits()) << 64));
    assert_eq!(
        run(&[doubles], V, &simd(0x5e)),
        f32s([1.5, f32::INFINITY, 0.0, 0.0])
    );
    assert_eq!(
        run(&[f32s([0.25, -1.0, 9.0, 9.0])], V, &simd(0x5f)),
        Value::V128(u128::from(0.25f64.to_bits()) | (u128::from((-1.0f64).to_bits()) << 64))
    );
    assert_eq!(
        run(
            &[f32s([1.0, -0.0, 0.0, 0.0]), f32s([1.0, 0.0, f32::NAN, 0.0])],
            V,
            &simd(0x41)
        ),
        i32s([-1, -1, 0, -1])
    );
    // Relaxed madd uses the deterministic, unfused product.
    let three = f32s([2.0, 1e30, 0.0, 0.0]);
    let four = f32s([3.0, 1e30, 0.0, 0.0]);
    let addend = f32s([1.0, -f32::INFINITY, 0.0, 0.0]);
    assert_eq!(
        run(&[three, four, addend], V, &simd(0x105)),
        u32_bits([7.0f32.to_bits(), 0x7fc0_0000, 0, 0])
    );
}

#[test]
fn vector_memory_accesses_extend_zero_pad_and_address_lanes() {
    // Store 0x0102..0x10 at 8, then read it back in several shapes.
    let mut code = vec![0x41, 8];
    code.extend(simd(0x0c));
    code.extend(1u8..=16);
    code.extend(simd(0x0b));
    code.extend([4, 0]);
    let load = |op: u32, extra: &[u8]| {
        let mut bytes = code.clone();
        bytes.extend([0x41, 8]);
        bytes.extend(extra);
        bytes.extend(simd(op));
        bytes
    };
    let with = |op: u32, align: u8, tail: &[u8]| {
        let mut bytes = load(op, &[]);
        bytes.extend([align, 0]);
        bytes.extend(tail);
        bytes
    };
    let no_args: &[Value] = &[];
    assert_eq!(
        run_program(&program(no_args, V, &with(0x00, 4, &[])), no_args),
        Ok(v(std::array::from_fn(|index| index as u8 + 1)))
    );
    assert_eq!(
        run_program(&program(no_args, V, &with(0x01, 3, &[])), no_args),
        Ok(i16s([1, 2, 3, 4, 5, 6, 7, 8]))
    );
    assert_eq!(
        run_program(&program(no_args, V, &with(0x5c, 2, &[])), no_args),
        Ok(i32s([0x0403_0201, 0, 0, 0]))
    );
    assert_eq!(
        run_program(&program(no_args, V, &with(0x09, 2, &[])), no_args),
        Ok(i32s([0x0403_0201; 4]))
    );
    // A lane load keeps the other lanes of its vector operand.
    let mut lane = load(0x55, &[]);
    lane.truncate(lane.len() - simd(0x55).len());
    lane.extend(simd(0x0c));
    lane.extend([0xaa; 16]);
    lane.extend(simd(0x55));
    lane.extend([1, 0, 7]);
    let mut expected = [0xaa; 16];
    expected[14] = 1;
    expected[15] = 2;
    assert_eq!(
        run_program(&program(no_args, V, &lane), no_args),
        Ok(v(expected))
    );
    // Sixteen bytes at 65528 cross the page end; eight bytes fit.
    let address = [0x41, 0xf8, 0xff, 0x03];
    let mut out_of_bounds = address.to_vec();
    out_of_bounds.extend(simd(0x00));
    out_of_bounds.extend([4, 0]);
    assert_eq!(
        run_program(&program(no_args, V, &out_of_bounds), no_args),
        Err(Fault::MemoryOutOfBounds)
    );
    let mut fits = address.to_vec();
    fits.extend(simd(0x5d));
    fits.extend([3, 0]);
    assert_eq!(
        run_program(&program(no_args, V, &fits), no_args),
        Ok(Value::V128(0))
    );
}

#[test]
fn validation_checks_lanes_alignment_and_vector_constants() {
    let token = CancellationToken::default();
    let validate = |bytes: &[u8]| {
        validate_module(decode(bytes).unwrap(), Default::default(), &token)
            .map(|_| ())
            .map_err(|error| error.kind)
    };
    let zero = Value::V128(0);
    let mut extract = simd(0x15);
    extract.push(16);
    assert_eq!(
        validate(&program(&[zero], 0x7f, &extract)),
        Err(ValidationErrorKind::InvalidLane)
    );
    let mut shuffle = simd(0x0d);
    shuffle.extend([32; 16]);
    assert_eq!(
        validate(&program(&[zero, zero], V, &shuffle)),
        Err(ValidationErrorKind::InvalidLane)
    );
    let mut aligned = vec![0x41, 0];
    aligned.extend(simd(0x07));
    aligned.extend([1, 0]);
    assert_eq!(
        validate(&program(&[], V, &aligned)),
        Err(ValidationErrorKind::InvalidLimits)
    );
    let mut lane_store = vec![0x41, 0];
    lane_store.extend([0x20, 0]);
    lane_store.extend(simd(0x5b));
    lane_store.extend([3, 0, 2]);
    lane_store.extend([0x41, 0]);
    assert_eq!(
        validate(&program(&[zero], 0x7f, &lane_store)),
        Err(ValidationErrorKind::InvalidLane)
    );
    // Reserved opcode 0x9a is malformed.
    let reserved = program(&[zero], V, &simd(0x9a));
    assert!(decode(&reserved).is_err());
    // A vector constant initializes a global and can be read back.
    let mut constant = simd(0x0c);
    constant.extend([7; 16]);
    let global = [&[1, V, 0][..], &constant, &[0x0b]].concat();
    let bytes = module(&[
        (1, &[1, 0x60, 0, 1, V]),
        (3, &[1, 0]),
        (6, &global),
        (7, &[1, 3, b'r', b'u', b'n', 0, 0]),
        (10, &[1, 4, 0, 0x23, 0, 0x0b]),
    ]);
    assert_eq!(run_program(&bytes, &[]), Ok(v([7; 16])));
}

#[test]
fn relaxed_operators_use_the_deterministic_profile() {
    // Laneselect uses every mask bit, like bitselect.
    let mask = v([0x0f; 16]);
    assert_eq!(
        run(&[v([0xff; 16]), v([0; 16]), mask], V, &simd(0x109)),
        v([0x0f; 16])
    );
    // The dot products treat the second operand as signed and wrap at 16 bits.
    let a = v([0x80, 0x80, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let b = v([0x80, 0x80, 0xff, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        run(&[a, b], V, &simd(0x112)),
        i16s([i16::MIN, 10, 0, 0, 0, 0, 0, 0])
    );
    assert_eq!(
        run(&[a, b, i32s([1, 2, 3, 4])], V, &simd(0x113)),
        i32s([-32_768 + 10 + 1, 2, 3, 4])
    );
    // Truncation saturates and swizzle zeroes out-of-range indices.
    assert_eq!(
        run(&[f32s([f32::NAN, -3e9, 3e9, -1.5])], V, &simd(0x101)),
        i32s([0, i32::MIN, i32::MAX, -1])
    );
    assert_eq!(
        run(&[v([9; 16]), v([0x80; 16])], V, &simd(0x100)),
        v([0; 16])
    );
    assert_eq!(
        run(
            &[f32s([-0.0, 1.0, 0.0, 0.0]), f32s([0.0, f32::NAN, 0.0, 0.0])],
            V,
            &simd(0x10d)
        ),
        u32_bits([0x8000_0000, 0x7fc0_0000, 0, 0])
    );
}
