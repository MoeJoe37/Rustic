//! Typed function references: concrete reference types, `call_ref`,
//! `return_call_ref`, `br_on_null`, `br_on_non_null` and non-nullable locals.

mod common;

use common::{decode, module, short_len};
use rustic_base::CancellationToken;
use rustic_wasm::{
    ExecutionErrorKind as Fault, Instance, InstanceLimits, ValidationErrorKind, Value,
    validate_module,
};

// 0: (i32) -> i32, 1: () -> i32, 2: (i32) -> i32 (equivalent to 0)
const TYPES: &[u8] = &[
    3, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f,
];
const SELECT: [u8; 9] = [0xd2, 0, 0xd0, 0, 0x20, 0, 0x1c, 1, 0x63]; // + 0: ref.func 0 or null

fn program(functions: &[(&str, u8, &[u8], &[u8])], tables: &[u8]) -> Vec<u8> {
    let mut indexes = vec![functions.len() as u8];
    let mut exports = indexes.clone();
    let mut bodies = indexes.clone();
    for (index, (name, ty, locals, code)) in functions.iter().enumerate() {
        indexes.push(*ty);
        exports.push(short_len(name.as_bytes()));
        exports.extend(name.bytes());
        exports.extend([0, index as u8]);
        let code = [*locals, *code, &[0x0b]].concat();
        bodies.push(short_len(&code));
        bodies.extend(code);
    }
    let mut sections: Vec<(u8, &[u8])> = vec![(1, TYPES), (3, &indexes)];
    if !tables.is_empty() {
        sections.push((4, tables));
    }
    sections.extend([(7, exports.as_slice()), (10, bodies.as_slice())]);
    module(&sections)
}

fn validate(bytes: &[u8]) -> Result<(), ValidationErrorKind> {
    validate_module(
        decode(bytes).unwrap(),
        Default::default(),
        &CancellationToken::default(),
    )
    .map(|_| ())
    .map_err(|error| error.kind)
}

#[test]
fn function_references_call_branch_and_narrow_by_type() {
    let select = |code: &[u8]| [&SELECT[..], &[0], code].concat();
    let on_null = [
        &[0x02, 0x7f, 0x41, 7][..],
        &select(&[0xd5, 0, 0x14, 0, 0x0b]),
    ]
    .concat();
    let non_null = [
        &[0x02, 0x64, 0][..],
        &select(&[0xd6, 0, 0x41, 0x7f, 0x0f, 0x0b]),
        &[0x21, 1, 0x41, 5, 0x20, 1, 0x14, 0],
    ]
    .concat();
    let functions: &[(&str, u8, &[u8], &[u8])] = &[
        ("double", 0, &[0], &[0x20, 0, 0x20, 0, 0x6a]),
        ("apply", 0, &[0], &[0x20, 0, 0xd2, 0, 0x14, 0]),
        ("null_call", 0, &[0], &[0x20, 0, 0xd0, 0, 0x14, 0]),
        ("on_null", 0, &[0], &on_null),
        ("non_null", 0, &[1, 1, 0x64, 0], &non_null),
        ("tail", 0, &[0], &[0x20, 0, 0xd2, 0, 0x15, 0]),
        // A reference to a type-0 function calls through equivalent type 2.
        ("equivalent", 2, &[0], &[0x20, 0, 0xd2, 0, 0x14, 2]),
        (
            "as_non_null",
            0,
            &[0],
            &[&[0x20, 0][..], &select(&[0xd4, 0x14, 0])].concat(),
        ),
    ];
    let token = CancellationToken::default();
    let bytes = program(functions, &[]);
    let module = validate_module(decode(&bytes).unwrap(), Default::default(), &token).unwrap();
    let mut wasm = Instance::instantiate_owned(module, InstanceLimits::default(), &token).unwrap();
    let mut call = |name: &str, arg: i32| {
        wasm.invoke(name, &[Value::I32(arg)], &token)
            .map(|results| results[0])
            .map_err(|error| error.kind)
    };
    assert_eq!(call("apply", 4), Ok(Value::I32(8)));
    assert_eq!(call("null_call", 4), Err(Fault::NullReference));
    assert_eq!(call("on_null", 1), Ok(Value::I32(14)));
    assert_eq!(call("on_null", 0), Ok(Value::I32(7)));
    assert_eq!(call("non_null", 1), Ok(Value::I32(10)));
    assert_eq!(call("non_null", 0), Ok(Value::I32(-1)));
    assert_eq!(call("tail", 6), Ok(Value::I32(12)));
    assert_eq!(call("equivalent", 3), Ok(Value::I32(6)));
    assert_eq!(call("as_non_null", 1), Ok(Value::I32(2)));
    assert_eq!(call("as_non_null", 0), Err(Fault::NullReference));
}

#[test]
fn validation_checks_reference_types_and_local_initialization() {
    let check = |ty: u8, locals: &[u8], code: &[u8]| {
        validate(&program(
            &[
                ("double", 0, &[0], &[0x20, 0]),
                ("other", 1, &[0], &[0x41, 0]),
                ("f", ty, locals, code),
            ],
            &[],
        ))
    };
    let non_null_local: &[u8] = &[1, 1, 0x64, 0];
    // A non-nullable local must be set before it is read.
    assert_eq!(
        check(0, non_null_local, &[0x20, 1, 0x1a, 0x20, 0]),
        Err(ValidationErrorKind::UninitializedLocal)
    );
    assert_eq!(
        check(
            0,
            non_null_local,
            &[0xd2, 0, 0x21, 1, 0x20, 0, 0x20, 1, 0x14, 0]
        ),
        Ok(())
    );
    // Setting it inside a block does not outlive the block.
    assert_eq!(
        check(
            0,
            non_null_local,
            &[
                0x02, 0x40, 0xd2, 0, 0x21, 1, 0x0b, 0x20, 0, 0x20, 1, 0x14, 0
            ]
        ),
        Err(ValidationErrorKind::UninitializedLocal)
    );
    // call_ref checks the reference's function type.
    assert_eq!(
        check(0, &[0], &[0x20, 0, 0xd2, 1, 0x14, 0]),
        Err(ValidationErrorKind::TypeMismatch)
    );
    // A typed reference is a funcref, but a funcref is not a typed reference.
    assert_eq!(check(1, &[0], &[0xd2, 0, 0xd1]), Ok(()));
    assert_eq!(
        check(0, &[0], &[0x20, 0, 0xd0, 0x70, 0x14, 0]),
        Err(ValidationErrorKind::TypeMismatch)
    );
    // nofunc is the bottom of the function hierarchy.
    assert_eq!(check(0, &[0], &[0x20, 0, 0xd0, 0x73, 0x14, 0]), Ok(()));
    // Concrete types must exist.
    assert_eq!(
        check(1, &[0], &[0xd0, 9, 0xd1]),
        Err(ValidationErrorKind::UnsupportedType)
    );
    // br_on_non_null needs a label ending in a reference.
    assert_eq!(
        check(
            0,
            &[0],
            &[0x02, 0x40, 0xd2, 0, 0xd6, 0, 0x1a, 0x0b, 0x20, 0]
        ),
        Err(ValidationErrorKind::TypeMismatch)
    );
    // A table of non-nullable references needs an initializer.
    let functions: &[(&str, u8, &[u8], &[u8])] = &[("double", 0, &[0], &[0x20, 0])];
    assert_eq!(
        validate(&program(functions, &[1, 0x64, 0, 0, 1])),
        Err(ValidationErrorKind::TypeMismatch)
    );
    assert_eq!(validate(&program(functions, &[1, 0x63, 0, 0, 1])), Ok(()));
    assert_eq!(
        validate(&program(
            functions,
            &[1, 0x40, 0, 0x64, 0, 0, 1, 0xd2, 0, 0x0b]
        )),
        Ok(())
    );
}
