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
