mod common;

use common::{decode, module, short_len};
use rustic_base::CancellationToken;
use rustic_wasm::{
    AddressType, BinaryErrorKind, ExecutionErrorKind as Fault, ExecutionLimits, Instance,
    InstanceImports, InstanceLimits, Limits, LinearMemory, ValidationErrorKind, Value,
    validate_module,
};

// (i32) -> i32, (i32 i32) -> i32, (i32 i32 i32) -> i32, (i32 i32 i64) -> i32,
// (i32 i64) -> i64
const TYPES: &[u8] = &[
    5, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 1, 0x7f, 0x60, 3, 0x7f, 0x7f, 0x7f, 1, 0x7f,
    0x60, 3, 0x7f, 0x7f, 0x7e, 1, 0x7f, 0x60, 2, 0x7f, 0x7e, 1, 0x7e,
];

const FUNCTIONS: &[(&str, u8, &[u8])] = &[
    ("load", 0, &[0x20, 0, 0xfe, 0x10, 2, 0]),
    (
        "store8",
        1,
        &[
            0x20, 0, 0x20, 1, 0xfe, 0x19, 0, 0, 0x20, 0, 0xfe, 0x12, 0, 0,
        ],
    ),
    ("add", 1, &[0x20, 0, 0x20, 1, 0xfe, 0x1e, 2, 0]),
    ("cmpxchg", 2, &[0x20, 0, 0x20, 1, 0x20, 2, 0xfe, 0x48, 2, 0]),
    ("wait", 3, &[0x20, 0, 0x20, 1, 0x20, 2, 0xfe, 0x01, 2, 0]),
    ("notify", 1, &[0x20, 0, 0x20, 1, 0xfe, 0x00, 2, 0]),
    ("fence", 0, &[0xfe, 0x03, 0, 0x20, 0]),
    ("xchg16", 1, &[0x20, 0, 0x20, 1, 0xfe, 0x44, 1, 0]),
    ("sub64", 4, &[0x20, 0, 0x20, 1, 0xfe, 0x26, 3, 0]),
];

/// One memory with the given limits flags, either declared or imported.
fn program(memory: &[u8], imported: bool) -> Vec<u8> {
    let mut indexes = vec![FUNCTIONS.len() as u8];
    let mut exports = indexes.clone();
    let mut bodies = indexes.clone();
    for (index, (name, ty, code)) in FUNCTIONS.iter().enumerate() {
        indexes.push(*ty);
        exports.push(short_len(name.as_bytes()));
        exports.extend(name.bytes());
        exports.extend([0, index as u8]);
        let code = [&[0], *code, &[0x0b]].concat();
        bodies.push(short_len(&code));
        bodies.extend(code);
    }
    let declared = [&[1][..], memory].concat();
    let import = [&b"\x01\x01m\x06memory\x02"[..], memory].concat();
    let mut sections = vec![(1, TYPES)];
    if imported {
        sections.push((2, import.as_slice()));
    }
    sections.push((3, indexes.as_slice()));
    if !imported {
        sections.push((5, declared.as_slice()));
    }
    sections.extend([(7, exports.as_slice()), (10, bodies.as_slice())]);
    module(&sections)
}

fn instance(bytes: &[u8], can_block: bool) -> Instance<'static, 'static> {
    let module = validate_module(
        decode(bytes).unwrap(),
        Default::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let limits = InstanceLimits {
        execution: ExecutionLimits {
            can_block,
            ..ExecutionLimits::default()
        },
        ..InstanceLimits::default()
    };
    Instance::instantiate_owned(module, limits, &CancellationToken::default()).unwrap()
}

fn call(instance: &mut Instance<'_, '_>, name: &str, args: &[Value]) -> Result<Value, Fault> {
    instance
        .invoke(name, args, &CancellationToken::default())
        .map(|results| results[0])
        .map_err(|error| error.kind)
}

const SHARED: &[u8] = &[3, 1, 1];

#[test]
fn read_modify_writes_return_the_old_value_and_mask_narrow_widths() {
    let mut wasm = instance(&program(SHARED, false), true);
    let i = Value::I32;
    assert_eq!(call(&mut wasm, "add", &[i(8), i(5)]), Ok(i(0)));
    assert_eq!(call(&mut wasm, "add", &[i(8), i(-6)]), Ok(i(5)));
    assert_eq!(call(&mut wasm, "load", &[i(8)]), Ok(i(-1)));
    assert_eq!(call(&mut wasm, "cmpxchg", &[i(8), i(0), i(7)]), Ok(i(-1)));
    assert_eq!(call(&mut wasm, "load", &[i(8)]), Ok(i(-1)));
    assert_eq!(call(&mut wasm, "cmpxchg", &[i(8), i(-1), i(7)]), Ok(i(-1)));
    assert_eq!(call(&mut wasm, "load", &[i(8)]), Ok(i(7)));
    // Narrow stores keep the low bytes and narrow loads zero-extend.
    assert_eq!(call(&mut wasm, "store8", &[i(0), i(0x1ff)]), Ok(i(0xff)));
    assert_eq!(call(&mut wasm, "xchg16", &[i(2), i(0x12345)]), Ok(i(0)));
    assert_eq!(call(&mut wasm, "xchg16", &[i(2), i(1)]), Ok(i(0x2345)));
    assert_eq!(call(&mut wasm, "fence", &[i(3)]), Ok(i(3)));
    // A 64-bit subtraction wraps and reads all eight bytes back.
    assert_eq!(
        call(&mut wasm, "sub64", &[i(16), Value::I64(1)]),
        Ok(Value::I64(0))
    );
    assert_eq!(
        call(&mut wasm, "sub64", &[i(16), Value::I64(0)]),
        Ok(Value::I64(-1))
    );
}

#[test]
fn atomic_accesses_check_bounds_before_alignment() {
    let mut wasm = instance(&program(SHARED, false), true);
    let i = Value::I32;
    assert_eq!(
        call(&mut wasm, "load", &[i(1)]),
        Err(Fault::UnalignedAtomic)
    );
    assert_eq!(
        call(&mut wasm, "load", &[i(65_535)]),
        Err(Fault::MemoryOutOfBounds)
    );
    assert_eq!(call(&mut wasm, "load", &[i(65_532)]), Ok(i(0)));
    assert_eq!(
        call(&mut wasm, "load", &[i(-4)]),
        Err(Fault::MemoryOutOfBounds)
    );
    assert_eq!(
        call(&mut wasm, "xchg16", &[i(1), i(0)]),
        Err(Fault::UnalignedAtomic)
    );
    assert_eq!(
        call(&mut wasm, "notify", &[i(2), i(1)]),
        Err(Fault::UnalignedAtomic)
    );
    // Unshared memories accept every atomic access except waiting.
    let mut unshared = instance(&program(&[1, 1, 1], false), true);
    assert_eq!(call(&mut unshared, "add", &[i(0), i(2)]), Ok(i(0)));
    assert_eq!(call(&mut unshared, "notify", &[i(0), i(1)]), Ok(i(0)));
    assert_eq!(
        call(&mut unshared, "wait", &[i(1), i(0), Value::I64(0)]),
        Err(Fault::ExpectedSharedMemory)
    );
}

#[test]
fn waits_compare_then_time_out_without_another_agent() {
    let i = Value::I32;
    let mut wasm = instance(&program(SHARED, false), true);
    assert_eq!(call(&mut wasm, "add", &[i(4), i(9)]), Ok(i(0)));
    assert_eq!(
        call(&mut wasm, "wait", &[i(4), i(8), Value::I64(-1)]),
        Ok(i(1))
    );
    assert_eq!(
        call(&mut wasm, "wait", &[i(4), i(9), Value::I64(0)]),
        Ok(i(2))
    );
    assert_eq!(
        call(&mut wasm, "wait", &[i(4), i(9), Value::I64(1_000_000)]),
        Ok(i(2))
    );
    assert_eq!(
        call(&mut wasm, "wait", &[i(4), i(9), Value::I64(-1)]),
        Err(Fault::AtomicWaitDeadlock)
    );
    assert_eq!(
        call(&mut wasm, "wait", &[i(6), i(9), Value::I64(0)]),
        Err(Fault::UnalignedAtomic)
    );
    assert_eq!(call(&mut wasm, "notify", &[i(4), i(-1)]), Ok(i(0)));
    // An agent that cannot suspend rejects every wait on shared memory.
    let mut window = instance(&program(SHARED, false), false);
    assert_eq!(
        call(&mut window, "wait", &[i(4), i(1), Value::I64(0)]),
        Err(Fault::AtomicWaitUnavailable)
    );
}

#[test]
fn validation_requires_natural_alignment_and_bounded_shared_memory() {
    let token = CancellationToken::default();
    let validate = |bytes: &[u8]| {
        validate_module(decode(bytes).unwrap(), Default::default(), &token)
            .map(|_| ())
            .map_err(|error| error.kind)
    };
    assert_eq!(
        validate(&program(&[2, 1], false)),
        Err(ValidationErrorKind::SharedMemoryWithoutMaximum)
    );
    assert_eq!(
        validate(&program(&[2, 1], true)),
        Err(ValidationErrorKind::SharedMemoryWithoutMaximum)
    );
    let misaligned = module(&[
        (1, &[1, 0x60, 1, 0x7f, 1, 0x7f]),
        (3, &[1, 0]),
        (5, &[1, 3, 1, 1]),
        (10, &[1, 8, 0, 0x20, 0, 0xfe, 0x10, 1, 0, 0x0b][..]),
    ]);
    assert_eq!(
        validate(&misaligned),
        Err(ValidationErrorKind::AtomicAlignment)
    );
    let fence = module(&[
        (1, &[1, 0x60, 0, 0]),
        (3, &[1, 0]),
        (10, &[1, 5, 0, 0xfe, 0x03, 1, 0x0b][..]),
    ]);
    assert_eq!(
        decode(&fence).unwrap_err().kind,
        BinaryErrorKind::InvalidInstruction
    );
    let shared_table = module(&[(4, &[1, 0x70, 3, 1, 1])]);
    assert_eq!(
        decode(&shared_table).unwrap_err().kind,
        BinaryErrorKind::UnsupportedType
    );
}

#[test]
fn memory_imports_match_sharing_exactly() {
    let token = CancellationToken::default();
    let bytes = program(SHARED, true);
    let link = |memory: LinearMemory| {
        let module = validate_module(decode(&bytes).unwrap(), Default::default(), &token).unwrap();
        let imports = InstanceImports {
            memories: &[memory],
            ..Default::default()
        };
        Instance::prepare_owned_with_imports(module, InstanceLimits::default(), &token, imports)
            .map(|prepared| prepared.instance())
            .map_err(|error| error.kind)
    };
    let limits = |shared| Limits {
        address_type: AddressType::I32,
        min: 1,
        max: Some(1),
        shared,
    };
    let unshared = LinearMemory::with_limits(limits(false), 1 << 16).unwrap();
    assert!(!unshared.is_shared());
    assert_eq!(link(unshared).err(), Some(Fault::ImportTypeMismatch));
    let shared = LinearMemory::with_limits(limits(true), 1 << 16).unwrap();
    assert!(shared.is_shared());
    let wasm = link(shared.clone()).unwrap();
    let results = wasm
        .invoke_function_with_host(
            2,
            &[Value::I32(0), Value::I32(3)],
            &token,
            &mut |_, _, _| Ok(()),
        )
        .unwrap();
    assert_eq!(results, [Value::I32(0)]);
    assert_eq!(shared.buffer().read().unwrap()[0], 3);
    // A shared memory must declare its maximum.
    let unbounded = Limits {
        max: None,
        ..limits(true)
    };
    assert!(LinearMemory::with_limits(unbounded, 1 << 16).is_none());
}
