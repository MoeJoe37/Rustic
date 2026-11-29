mod common;

use common::{decode, module, short_len};
use rustic_base::CancellationToken;
use rustic_wasm::{
    ExecutionErrorKind as Fault, IndexSpace, Instance, InstanceLimits, ValidationErrorKind, Value,
    validate_module,
};

const TYPES: &[u8] = &[
    6, // (i32) -> i32, (i32 i64), () -> i32, () -> (i32 i64), (i32), ()
    0x60, 1, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7e, 0, 0x60, 0, 1, 0x7f, 0x60, 0, 2, 0x7f, 0x7e, 0x60,
    1, 0x7f, 0, 0x60, 0, 0,
];
// Tag 0 carries (i32 i64); tag 1 carries nothing.
const TAGS: &[u8] = &[2, 0, 1, 0, 5];

const FUNCTIONS: &[(&str, u8, &[u8])] = &[
    (
        "catch",
        0,
        &[
            0x02, 3, // block (type 3) -> (i32 i64)
            0x1f, 0x40, 1, 0x00, 0, 0, // try_table (catch 0 0)
            0x20, 0, 0x10, 1, // local.get 0; call $thrower
            0x0b, 0x41, 0x7f, 0x0f, // end; i32.const -1; return
            0x0b, 0x1a, // end; drop the i64
        ],
    ),
    (
        "thrower",
        4,
        &[
            0x20, 0, 0x45, 0x0d, 0, // local.get 0; i32.eqz; br_if 0
            0x20, 0, 0x42, 42, 0x08, 0, // local.get 0; i64.const 42; throw 0
        ],
    ),
    ("uncaught", 0, &[0x20, 0, 0x10, 1, 0x41, 9]),
    (
        "rethrow",
        0,
        &[
            0x02, 3, 0x1f, 0x40, 1, 0x00, 0, 0, // block; try_table (catch 0 0)
            0x02, 0x69, // block (result exnref)
            0x1f, 0x40, 1, 0x03, 0, // try_table (catch_all_ref 0)
            0x20, 0, 0x10, 1, 0x0b, // local.get 0; call; end
            0x41, 0x7e, 0x0f, 0x0b, // i32.const -2; return; end
            0x0a, 0x0b, // throw_ref; end
            0x41, 0x7f, 0x0f, 0x0b, 0x1a, // i32.const -1; return; end; drop
        ],
    ),
    ("null", 0, &[0xd0, 0x69, 0x0a]),
    (
        "other",
        0,
        &[
            0x02, 0x40, 0x1f, 0x40, 2, 0x00, 1, 0, 0x02,
            0, // try_table (catch 1 0) (catch_all 0)
            0x20, 0, 0x10, 1, 0x0b, // local.get 0; call; end
            0x41, 0, 0x0f, 0x0b, 0x41, 1, // i32.const 0; return; end; i32.const 1
        ],
    ),
];

fn program(tags: &[u8], functions: &[(&str, u8, &[u8])]) -> Vec<u8> {
    let mut indexes = vec![functions.len() as u8];
    let mut exports = indexes.clone();
    let mut bodies = indexes.clone();
    for (index, (name, ty, code)) in functions.iter().enumerate() {
        indexes.push(*ty);
        exports.push(short_len(name.as_bytes()));
        exports.extend(name.bytes());
        exports.extend([0, index as u8]);
        let code = [&[0], *code, &[0x0b]].concat();
        bodies.push(short_len(&code));
        bodies.extend(code);
    }
    module(&[
        (1, TYPES),
        (3, &indexes),
        (13, tags),
        (7, &exports),
        (10, &bodies),
    ])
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
fn handlers_unwind_calls_and_receive_payloads_and_references() {
    let token = CancellationToken::default();
    let bytes = program(TAGS, FUNCTIONS);
    let module = validate_module(decode(&bytes).unwrap(), Default::default(), &token).unwrap();
    let mut wasm = Instance::instantiate_owned(module, InstanceLimits::default(), &token).unwrap();
    let mut call = |name: &str, arg: i32| {
        wasm.invoke(name, &[Value::I32(arg)], &token)
            .map(|results| results[0])
            .map_err(|error| error.kind)
    };
    assert_eq!(call("catch", 5), Ok(Value::I32(5)));
    assert_eq!(call("catch", 0), Ok(Value::I32(-1)));
    assert_eq!(call("uncaught", 0), Ok(Value::I32(9)));
    assert_eq!(call("uncaught", 3), Err(Fault::UncaughtException));
    // A caught reference rethrows the original payload to an outer handler.
    assert_eq!(call("rethrow", 7), Ok(Value::I32(7)));
    assert_eq!(call("rethrow", 0), Ok(Value::I32(-2)));
    assert_eq!(call("null", 0), Err(Fault::NullReference));
    // Handlers are tried in order; catch_all accepts any tag.
    assert_eq!(call("other", 4), Ok(Value::I32(1)));
    assert_eq!(call("other", 0), Ok(Value::I32(0)));
    // State stays usable after an uncaught exception.
    assert_eq!(call("catch", 11), Ok(Value::I32(11)));
}

#[test]
fn validation_checks_tags_labels_and_exception_reference_storage() {
    // A catch whose label expects nothing cannot receive the tag payload.
    let mismatch: &[(&str, u8, &[u8])] = &[(
        "run",
        0,
        &[0x02, 0x40, 0x1f, 0x40, 1, 0x00, 0, 0, 0x0b, 0x0b, 0x41, 0],
    )];
    assert_eq!(
        validate(&program(TAGS, mismatch)),
        Err(ValidationErrorKind::TypeMismatch)
    );
    let unknown: &[(&str, u8, &[u8])] = &[("run", 0, &[0x08, 2])];
    assert_eq!(
        validate(&program(TAGS, unknown)),
        Err(ValidationErrorKind::InvalidIndex(IndexSpace::Tag))
    );
    // throw makes the rest of the block polymorphic, like unreachable.
    let polymorphic: &[(&str, u8, &[u8])] = &[("run", 0, &[0x08, 1, 0x6a])];
    assert_eq!(validate(&program(TAGS, polymorphic)), Ok(()));
    // Exception references stay inside function frames in this profile.
    let global = module(&[(1, TYPES), (6, &[1, 0x69, 0, 0xd0, 0x69, 0x0b])]);
    assert_eq!(validate(&global), Err(ValidationErrorKind::UnsupportedType));
    let table = module(&[(4, &[1, 0x69, 0, 1])]);
    assert_eq!(validate(&table), Err(ValidationErrorKind::UnsupportedType));
    // A tag type must not have results.
    assert_eq!(
        validate(&module(&[(1, TYPES), (13, &[1, 0, 0])])),
        Err(ValidationErrorKind::InvalidSignature)
    );
}

/// A module that imports a host function and a tag, defines one more tag of
/// the same type, and throws or catches across the host boundary.
fn host_program() -> Vec<u8> {
    let types: &[u8] = &[2, 0x60, 1, 0x7f, 0, 0x60, 0, 1, 0x7f]; // (i32), () -> i32
    let imports: &[u8] = &[
        2, 1, b'h', 4, b'c', b'a', b'l', b'l', 0x00, 1, // func h.call: () -> i32
        1, b'h', 3, b't', b'a', b'g', 0x04, 0, 0, // tag h.tag: (i32)
    ];
    let functions: &[(&str, &[u8])] = &[
        (
            "catch_host",
            &[
                0x02, 0x7f, 0x1f, 0x40, 1, 0x00, 0, 0, // block (i32); try_table (catch 0 0)
                0x10, 0, 0x0f, 0x0b, // call h.call; return; end
                0x41, 0x7f, 0x0f, 0x0b, // i32.const -1; return; end
            ],
        ),
        ("throw_local", &[0x41, 5, 0x08, 1]),
        ("throw_imported", &[0x41, 6, 0x08, 0]),
        (
            "rethrow_host",
            &[
                0x02, 0x69, 0x1f, 0x40, 1, 0x03,
                0, // block (exnref); try_table (catch_all_ref 0)
                0x10, 0, 0x0f, 0x0b, // call h.call; return; end
                0x41, 0, 0x0f, 0x0b, 0x0a, // i32.const 0; return; end; throw_ref
            ],
        ),
    ];
    let mut indexes = vec![functions.len() as u8];
    let mut exports = indexes.clone();
    let mut bodies = indexes.clone();
    for (index, (name, code)) in functions.iter().enumerate() {
        indexes.push(1);
        exports.push(short_len(name.as_bytes()));
        exports.extend(name.bytes());
        exports.extend([0, index as u8 + 1]);
        let code = [&[0], *code, &[0x0b]].concat();
        bodies.push(short_len(&code));
        bodies.extend(code);
    }
    module(&[
        (1, types),
        (2, imports),
        (3, &indexes),
        (13, &[1, 0, 0]),
        (7, &exports),
        (10, &bodies),
    ])
}

#[test]
fn exceptions_cross_the_host_boundary_with_tag_identity_and_origin() {
    use std::cell::Cell;

    use rustic_wasm::{
        ExceptionTag, ExternalReference, HostValue, InstanceImports, ThrownException, ValueType,
    };

    let token = CancellationToken::default();
    let bytes = host_program();
    let module = validate_module(decode(&bytes).unwrap(), Default::default(), &token).unwrap();
    let imported = ExceptionTag::new(&[ValueType::I32]);
    let imports = InstanceImports {
        tags: std::slice::from_ref(&imported),
        ..InstanceImports::default()
    };
    let prepared =
        Instance::prepare_owned_with_imports(module, InstanceLimits::default(), &token, imports)
            .unwrap();
    let wasm = prepared.instance();
    prepared.initialize(&token).unwrap();
    assert!(wasm.tag(0).unwrap().same(&imported));
    let local = wasm.tag(1).unwrap();
    assert!(!local.same(&imported) && local.params() == [ValueType::I32]);

    // What the host does on h.call: 0 returns 3, otherwise it raises.
    let mode = Cell::new(0);
    let origin = ExternalReference::new(77);
    let raised = |tag: &ExceptionTag, value: HostValue| ThrownException {
        tag: tag.clone(),
        values: vec![value],
        origin: Some(origin),
    };
    let call = |name: &str| {
        let index = [
            "catch_host",
            "throw_local",
            "throw_imported",
            "rethrow_host",
        ]
        .iter()
        .position(|n| *n == name)
        .unwrap() as u32
            + 1;
        wasm.invoke_function_with_reference_roots(index, &[], &token, &mut |_, _, results, _| {
            match mode.get() {
                0 => {
                    results[0] = HostValue::Number(Value::I32(3));
                    Ok(())
                }
                1 => {
                    wasm.raise(raised(&imported, HostValue::Number(Value::I32(8))));
                    Err(rustic_wasm::HostTrap)
                }
                2 => {
                    wasm.raise(raised(&local, HostValue::Number(Value::I32(9))));
                    Err(rustic_wasm::HostTrap)
                }
                3 => {
                    wasm.raise(raised(&imported, HostValue::Number(Value::I64(1))));
                    Err(rustic_wasm::HostTrap)
                }
                _ => Err(rustic_wasm::HostTrap),
            }
        })
        .map(|results| results[0])
        .map_err(|error| error.kind)
    };
    let number = |value: i32| HostValue::Number(Value::I32(value));
    assert_eq!(call("catch_host"), Ok(number(3)));
    // A raised exception with the imported tag is caught by its handler.
    mode.set(1);
    assert_eq!(call("catch_host"), Ok(number(8)));
    // A different tag of the same type is not caught and goes back to the host.
    mode.set(2);
    assert_eq!(call("catch_host"), Err(Fault::UncaughtException));
    let thrown = wasm.take_exception().unwrap();
    assert!(thrown.tag.same(&local) && thrown.origin == Some(origin));
    assert!(wasm.take_exception().is_none());
    // A payload that does not match its tag is a host result error.
    mode.set(3);
    assert_eq!(call("catch_host"), Err(Fault::HostResultType));
    // A plain host trap is not an exception.
    mode.set(4);
    assert_eq!(call("catch_host"), Err(Fault::HostTrap));
    // An exception rethrown from a caught reference keeps its host identity.
    mode.set(1);
    assert_eq!(call("rethrow_host"), Err(Fault::UncaughtException));
    let thrown = wasm.take_exception().unwrap();
    assert!(thrown.tag.same(&imported) && thrown.origin == Some(origin));
    assert_eq!(thrown.values, [number(8)]);
    // Exceptions thrown in Wasm leave with their tag and payload and no origin.
    for (name, tag, value) in [("throw_local", &local, 5), ("throw_imported", &imported, 6)] {
        assert_eq!(call(name), Err(Fault::UncaughtException));
        let thrown = wasm.take_exception().unwrap();
        assert!(thrown.tag.same(tag) && thrown.origin.is_none());
        assert_eq!(thrown.values, [number(value)]);
    }
}

#[test]
fn tag_imports_must_be_supplied_with_matching_types() {
    use rustic_wasm::{ExceptionTag, InstanceImports, ValueType};

    let token = CancellationToken::default();
    let bytes = host_program();
    for (tags, expected) in [
        (vec![], Fault::MissingImport),
        (
            vec![ExceptionTag::new(&[ValueType::I64])],
            Fault::ImportTypeMismatch,
        ),
        (
            vec![ExceptionTag::new(&[ValueType::I32]), ExceptionTag::new(&[])],
            Fault::ImportTypeMismatch,
        ),
    ] {
        let module = validate_module(decode(&bytes).unwrap(), Default::default(), &token).unwrap();
        let imports = InstanceImports {
            tags: &tags,
            ..InstanceImports::default()
        };
        let result = Instance::prepare_owned_with_imports(
            module,
            InstanceLimits::default(),
            &token,
            imports,
        );
        assert_eq!(result.err().map(|error| error.kind), Some(expected));
    }
}
