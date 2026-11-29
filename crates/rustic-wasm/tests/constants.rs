mod common;

use common::{decode, module};
use rustic_base::CancellationToken;
use rustic_wasm::{Instance, InstanceLimits, ValidationErrorKind, Value, validate_module};

#[test]
fn extended_constant_expressions_compute_globals_and_segment_offsets() {
    let token = CancellationToken::default();
    // global 0 = 6; global 1 = (6 * 7) - 2 as i64; data lands at 6 + 4.
    let bytes = module(&[
        (1, &[1, 0x60, 0, 1, 0x7e]),
        (3, &[1, 0]),
        (5, &[1, 0, 1]),
        (
            6,
            &[
                2, 0x7f, 0, 0x41, 6, 0x0b, 0x7e, 0, 0x42, 6, 0x42, 7, 0x7e, 0x42, 2, 0x7d, 0x0b,
            ],
        ),
        (7, &[1, 1, b'g', 0, 0]),
        (10, &[1, 8, 0, 0x41, 10, 0x2d, 0, 0, 0xad, 0x0b][..]),
        (11, &[1, 0, 0x23, 0, 0x41, 4, 0x6a, 0x0b, 1, 0x63]),
    ]);
    let module = validate_module(decode(&bytes).unwrap(), Default::default(), &token).unwrap();
    let mut wasm = Instance::instantiate_owned(module, InstanceLimits::default(), &token).unwrap();
    assert_eq!(wasm.global_value(1), Some(Value::I64(40)));
    assert_eq!(wasm.invoke("g", &[], &token).unwrap(), [Value::I64(0x63)]);
}

#[test]
fn constant_expressions_still_reject_other_operators() {
    let bytes = module(&[(6, &[1, 0x7f, 0, 0x41, 6, 0x41, 2, 0x6d, 0x0b])]);
    let error = validate_module(
        decode(&bytes).unwrap(),
        Default::default(),
        &CancellationToken::default(),
    )
    .unwrap_err();
    assert_eq!(error.kind, ValidationErrorKind::NonConstant);
}
