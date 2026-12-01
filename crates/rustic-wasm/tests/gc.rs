//! WebAssembly GC: structs, arrays, `i31`, subtyping casts, conversions and
//! constant-expression allocation.

mod common;

use common::{decode, module, short_len};
use rustic_base::CancellationToken;
use rustic_wasm::{
    ExecutionErrorKind as Fault, Instance, InstanceLimits, ValidationErrorKind, Value,
    validate_module,
};

#[rustfmt::skip]
const TYPES: &[u8] = &[
    7,
    0x5f, 2, 0x7f, 1, 0x78, 1,                  // 0: struct (mut i32) (mut i8)
    0x5e, 0x77, 1,                              // 1: array (mut i16)
    0x50, 0, 0x5f, 1, 0x7f, 0,                  // 2: sub struct i32
    0x50, 1, 2, 0x5f, 2, 0x7f, 0, 0x7e, 0,      // 3: sub 2 struct i32 i64
    0x60, 1, 0x7f, 1, 0x7f,                     // 4: (i32) -> i32
    0x60, 0, 1, 0x7f,                           // 5: () -> i32
    0x5e, 0x7f, 1,                              // 6: array (mut i32)
];

// A passive data segment of three little-endian i32 values: 1, 2, 3.
const DATA: &[u8] = &[1, 1, 12, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0];
// global 0: (ref null 0) = struct.new 0 (i32.const 9) (i32.const 1)
const GLOBALS: &[u8] = &[1, 0x63, 0, 0, 0x41, 9, 0x41, 1, 0xfb, 0, 0, 0x0b];

fn program(functions: &[(&str, &[u8], &[u8])]) -> Vec<u8> {
    let mut indexes = vec![functions.len() as u8];
    let mut exports = indexes.clone();
    let mut bodies = indexes.clone();
    for (index, (name, locals, code)) in functions.iter().enumerate() {
        indexes.push(4);
        exports.push(short_len(name.as_bytes()));
        exports.extend(name.bytes());
        exports.extend([0, index as u8]);
        let code = [*locals, *code, &[0x0b]].concat();
        let mut len = code.len();
        while len >= 0x80 {
            bodies.push((len as u8 & 0x7f) | 0x80);
            len >>= 7;
        }
        bodies.push(len as u8);
        bodies.extend(code);
    }
    module(&[
        (1, TYPES),
        (3, &indexes),
        (6, GLOBALS),
        (7, &exports),
        (12, &[1]),
        (10, &bodies),
        (11, DATA),
    ])
}

const NONE: &[u8] = &[0];
const STRUCT_LOCAL: &[u8] = &[1, 1, 0x63, 0];
const ARRAY_LOCAL: &[u8] = &[1, 1, 0x63, 1];
const BASE_LOCAL: &[u8] = &[1, 1, 0x63, 2];
const INTS_LOCAL: &[u8] = &[1, 1, 0x63, 6];

#[rustfmt::skip]
fn functions() -> Vec<(&'static str, &'static [u8], &'static [u8])> {
    vec![
        // p + sign-extended low byte of p, through a packed field.
        ("struct", STRUCT_LOCAL, &[
            0x20, 0, 0x20, 0, 0xfb, 0, 0, 0x21, 1,
            0x20, 1, 0xfb, 3, 0, 1,
            0x20, 1, 0xfb, 2, 0, 0,
            0x6a,
        ]),
        // Writes then reads the struct's mutable field.
        ("struct_set", STRUCT_LOCAL, &[
            0xfb, 1, 0, 0x21, 1,
            0x20, 1, 0x20, 0, 0xfb, 5, 0, 0,
            0x20, 1, 0xfb, 2, 0, 0,
        ]),
        // array (mut i16) of three p, [1] = 0xffff: get_s [1] + len + get_u [p].
        ("array", ARRAY_LOCAL, &[
            0x20, 0, 0x41, 3, 0xfb, 6, 1, 0x21, 1,
            0x20, 1, 0x41, 1, 0x41, 0xff, 0xff, 0x03, 0xfb, 14, 1,
            0x20, 1, 0x41, 1, 0xfb, 12, 1,
            0x20, 1, 0xfb, 15,
            0x6a,
            0x20, 1, 0x20, 0, 0xfb, 13, 1,
            0x6a,
        ]),
        // A subtype passes ref.test and ref.cast to itself; i31 is no struct.
        ("cast", BASE_LOCAL, &[
            0x20, 0, 0x42, 7, 0xfb, 0, 3, 0x21, 1,
            0x20, 1, 0xfb, 20, 3,
            0x20, 1, 0xfb, 22, 3, 0xfb, 2, 3, 0,
            0x6a,
            0x20, 0, 0xfb, 28, 0xfb, 20, 0x6b,
            0x6a,
        ]),
        ("cast_fail", NONE, &[0x20, 0, 0xfb, 28, 0xfb, 22, 0, 0x1a, 0x41, 0]),
        ("i31_s", NONE, &[0x20, 0, 0xfb, 28, 0xfb, 29]),
        ("i31_u", NONE, &[0x20, 0, 0xfb, 28, 0xfb, 30]),
        // Equal i31 values, then two distinct structs.
        ("eq", NONE, &[
            0x20, 0, 0xfb, 28, 0x20, 0, 0xfb, 28, 0xd3,
            0xfb, 1, 0, 0xfb, 1, 0, 0xd3,
            0x6a,
        ]),
        // br_on_cast to type 3 branches with the struct; its field is p.
        ("br_on_cast", NONE, &[
            0x02, 0x63, 3,
            0x20, 0, 0x42, 1, 0xfb, 0, 3,
            0xfb, 24, 3, 0, 0x6e, 3,
            0x1a, 0xd0, 3,
            0x0b,
            0xfb, 2, 3, 0,
        ]),
        // i31 through externref and back.
        ("convert", NONE, &[0x20, 0, 0xfb, 28, 0xfb, 27, 0xfb, 26, 0xfb, 22, 0x6c, 0xfb, 29]),
        // array.new_data at byte 4, two elements: 2 + 3.
        ("data", INTS_LOCAL, &[
            0x41, 4, 0x41, 2, 0xfb, 9, 6, 0, 0x21, 1,
            0x20, 1, 0x41, 0, 0xfb, 11, 6,
            0x20, 1, 0x41, 1, 0xfb, 11, 6,
            0x6a,
        ]),
        // array.init_data past the segment's end.
        ("data_oob", NONE, &[
            0x41, 1, 0xfb, 7, 6, 0x41, 0, 0x41, 12, 0x41, 1, 0xfb, 18, 6, 0, 0x41, 0,
        ]),
        // [1, 2, 3] copied onto itself from 1 to 0, then filled at 2 with p.
        ("copy", INTS_LOCAL, &[
            0x41, 1, 0x41, 2, 0x41, 3, 0xfb, 8, 6, 3, 0x21, 1,
            0x20, 1, 0x41, 0, 0x20, 1, 0x41, 1, 0x41, 2, 0xfb, 17, 6, 6,
            0x20, 1, 0x41, 2, 0x20, 0, 0x41, 1, 0xfb, 16, 6,
            0x20, 1, 0x41, 0, 0xfb, 11, 6,
            0x20, 1, 0x41, 1, 0xfb, 11, 6,
            0x20, 1, 0x41, 2, 0xfb, 11, 6,
            0x6a, 0x6a,
        ]),
        ("global", NONE, &[0x23, 0, 0xfb, 2, 0, 0]),
        ("big", NONE, &[0x20, 0, 0xfb, 7, 6, 0xfb, 15]),
        ("null_get", NONE, &[0xd0, 0, 0xfb, 2, 0, 0]),
    ]
}

#[test]
fn structs_arrays_i31_and_casts_execute() {
    let token = CancellationToken::default();
    let bytes = program(&functions());
    let module = validate_module(decode(&bytes).unwrap(), Default::default(), &token).unwrap();
    let limits = InstanceLimits {
        gc_slots: 1000,
        ..InstanceLimits::default()
    };
    let mut wasm = Instance::instantiate_owned(module, limits, &token).unwrap();
    let mut call = |name: &str, arg: i32| {
        wasm.invoke(name, &[Value::I32(arg)], &token)
            .map(|results| results[0])
            .map_err(|error| error.kind)
    };
    assert_eq!(call("struct", 5), Ok(Value::I32(10)));
    assert_eq!(call("struct", 200), Ok(Value::I32(144)));
    assert_eq!(call("struct_set", 41), Ok(Value::I32(41)));
    assert_eq!(call("array", 0), Ok(Value::I32(2)));
    assert_eq!(call("array", 1), Ok(Value::I32(2 + 0xffff)));
    assert_eq!(call("array", 3), Err(Fault::ArrayOutOfBounds));
    assert_eq!(call("cast", 4), Ok(Value::I32(5)));
    assert_eq!(call("cast_fail", 4), Err(Fault::CastFailure));
    assert_eq!(call("i31_s", -1), Ok(Value::I32(-1)));
    assert_eq!(call("i31_u", -1), Ok(Value::I32(0x7fff_ffff)));
    assert_eq!(call("i31_s", 0x4000_0000), Ok(Value::I32(-0x4000_0000)));
    assert_eq!(call("eq", 3), Ok(Value::I32(1)));
    assert_eq!(call("br_on_cast", 6), Ok(Value::I32(6)));
    assert_eq!(call("convert", 12), Ok(Value::I32(12)));
    assert_eq!(call("data", 0), Ok(Value::I32(5)));
    assert_eq!(call("data_oob", 0), Err(Fault::MemoryOutOfBounds));
    assert_eq!(call("copy", 10), Ok(Value::I32(2 + 3 + 10)));
    assert_eq!(call("global", 0), Ok(Value::I32(9)));
    assert_eq!(call("big", 10), Ok(Value::I32(10)));
    // The heap is never collected, so allocation stops at its slot limit.
    assert_eq!(call("big", 5000), Err(Fault::LimitExceeded));
    assert_eq!(call("null_get", 0), Err(Fault::NullReference));
}

#[test]
fn gc_validation_rejects_mistyped_fields_and_casts() {
    let check = |code: &'static [u8]| {
        let bytes = program(&[("f", NONE, code)]);
        validate_module(
            decode(&bytes).unwrap(),
            Default::default(),
            &CancellationToken::default(),
        )
        .map(|_| ())
        .map_err(|error| error.kind)
    };
    assert_eq!(check(&[0x20, 0]), Ok(()));
    // struct.new 0 needs an i32 and an i32 for its packed field.
    assert!(matches!(
        check(&[0x42, 0, 0x41, 0, 0xfb, 0, 0, 0x1a, 0x41, 0]),
        Err(ValidationErrorKind::TypeMismatch)
    ));
    // Field 1 of struct 0 is packed, so plain struct.get is invalid.
    assert!(check(&[0xfb, 1, 0, 0xfb, 2, 0, 1]).is_err());
    // Field 0 of struct 2 is immutable.
    assert!(check(&[0x41, 0, 0xfb, 0, 2, 0x41, 1, 0xfb, 5, 2, 0, 0x41, 0]).is_err());
    // A function reference cannot be cast into the any hierarchy.
    assert!(check(&[0xd2, 0, 0xfb, 22, 0, 0x1a, 0x41, 0]).is_err());
}
