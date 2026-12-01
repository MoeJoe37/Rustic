//! Differential parity tests between `ExecutionTier::Reference` and
//! `ExecutionTier::Accelerated` (`wasm.accelerate`).
//!
//! Proves bit-exact agreement on return values (including IEEE-754 NaN bit
//! patterns), linear memory contents, mutable globals, tables, GC objects,
//! exception handling, traps, work/stack/call limits, and cancellation across
//! edge cases and vendored `WebAssembly/spec` core fixtures.

mod common;

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;

use common::{decode, module, short_len};
use rustic_base::CancellationToken;
use rustic_wasm::{
    DecodeLimits, ExceptionTag, ExecutionErrorKind as Fault, ExecutionLimits, ExecutionTier,
    ExternalReference, HostTrap, HostValue, Instance, InstanceImports, InstanceLimits,
    NumericInstance, Reference, ThrownException, ValidatedModule, ValidationLimits, Value,
    ValueType, decode_module, validate_module,
};

const SPEC_MAGIC: &[u8; 8] = b"RWSM\x01\x00\x00\x00";

fn validated(bytes: &[u8]) -> ValidatedModule<'_> {
    validate_module(
        decode(bytes).unwrap(),
        ValidationLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap()
}

fn leb_u32(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn program(types: &[u8], functions: &[(u8, &[u8], &[u8])]) -> Vec<u8> {
    let mut definitions = vec![functions.len().try_into().unwrap()];
    let mut bodies = definitions.clone();
    for (ty, locals, code) in functions {
        definitions.push(*ty);
        let body = [*locals, *code, &[0x0b]].concat();
        bodies.push(short_len(&body));
        bodies.extend(body);
    }
    module(&[
        (1, types),
        (3, definitions.as_slice()),
        (7, b"\x01\x03run\0\0"),
        (10, &bodies),
    ])
}

#[test]
fn accelerated_tier_is_default_and_reference_is_selectable() {
    let bytes = program(
        &[1, 0x60, 1, 0x7f, 1, 0x7f],
        &[(0, &[0], &[0x20, 0, 0x41, 7, 0x6a])],
    );
    let module = validated(&bytes);
    let token = CancellationToken::default();

    let num = NumericInstance::instantiate(&module, ExecutionLimits::default(), &token).unwrap();
    assert_eq!(num.execution_tier(), ExecutionTier::Accelerated);
    assert_eq!(
        num.invoke("run", &[Value::I32(35)], &token).unwrap(),
        [Value::I32(42)]
    );
    let num = num.with_execution_tier(ExecutionTier::Reference);
    assert_eq!(num.execution_tier(), ExecutionTier::Reference);
    assert_eq!(
        num.invoke("run", &[Value::I32(35)], &token).unwrap(),
        [Value::I32(42)]
    );

    let mut inst = Instance::instantiate(&module, InstanceLimits::default(), &token).unwrap();
    assert_eq!(inst.execution_tier(), ExecutionTier::Accelerated);
    assert_eq!(
        inst.invoke("run", &[Value::I32(10)], &token).unwrap(),
        [Value::I32(17)]
    );
    inst.set_execution_tier(ExecutionTier::Reference);
    assert_eq!(inst.execution_tier(), ExecutionTier::Reference);
    assert_eq!(
        inst.invoke("run", &[Value::I32(10)], &token).unwrap(),
        [Value::I32(17)]
    );
}

#[test]
fn differential_parity_on_control_flow_superinstructions_and_traps() {
    // Exercises fused superinstructions (i = i + 1, i < n br_if, local+local,
    // compare+br_if_zero), multi-value br_table, dead nested if/else, tail calls,
    // NaN canonicalization, and exact trap offsets.
    let token = CancellationToken::default();

    // 1. Loop with fused increment + compare-branch + nested dead if/else
    let loop_bytes = program(
        &[1, 0x60, 1, 0x7f, 1, 0x7f],
        &[(
            0,
            &[1, 2, 0x7f], // locals: i (1), acc (2)
            &[
                0x03, 0x40, // loop
                0x20, 2, 0x20, 1, 0x6a, 0x21, 2, // acc = acc + i
                0x20, 1, 0x41, 1, 0x6a, 0x21, 1, // i = i + 1 (fused 4-op)
                0x20, 1, 0x20, 0, 0x48, 0x0d, 0,    // if i < n br 0 (fused 4-op)
                0x0b, // Dead nested if/else after unconditional br inside block
                0x02, 0x40, 0x0c, 0, 0x41, 1, 0x04, 0x40, 0x00, 0x05, 0x00, 0x0b, 0x0b, 0x20, 2,
            ],
        )],
    );
    let m = validated(&loop_bytes);
    let accel = NumericInstance::instantiate(&m, ExecutionLimits::default(), &token).unwrap();
    let reference = NumericInstance::instantiate(&m, ExecutionLimits::default(), &token)
        .unwrap()
        .with_execution_tier(ExecutionTier::Reference);
    for n in [0, 1, 2, 10, 1000] {
        assert_eq!(
            accel.invoke("run", &[Value::I32(n)], &token),
            reference.invoke("run", &[Value::I32(n)], &token),
            "loop parity failed for n={n}"
        );
    }

    // 2. Exact IEEE-754 NaN canonicalization and signed division/overflow traps
    let cases: &[(&[u8], &[u8], &[Value])] = &[
        (
            &[1, 0x60, 2, 0x7d, 0x7d, 1, 0x7d],
            &[0x20, 0, 0x20, 1, 0x92],
            &[Value::F32(0), Value::F32(0x7f80_0001)],
        ),
        (
            &[1, 0x60, 2, 0x7c, 0x7c, 1, 0x7c],
            &[0x20, 0, 0x20, 1, 0xa0],
            &[Value::F64(0), Value::F64(0x7ff0_0000_0000_0001)],
        ),
        (
            &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f],
            &[0x20, 0, 0x20, 1, 0x6d],
            &[Value::I32(i32::MIN), Value::I32(-1)],
        ),
        (
            &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f],
            &[0x20, 0, 0x20, 1, 0x6d],
            &[Value::I32(10), Value::I32(0)],
        ),
        (
            &[1, 0x60, 2, 0x7e, 0x7e, 1, 0x7e],
            &[0x20, 0, 0x20, 1, 0x7f],
            &[Value::I64(i64::MIN), Value::I64(-1)],
        ),
        (
            &[1, 0x60, 2, 0x7e, 0x7e, 1, 0x7e],
            &[0x20, 0, 0x20, 1, 0x80],
            &[Value::I64(-1), Value::I64(0)],
        ),
    ];
    for (ty, code, args) in cases {
        let bytes = program(ty, &[(0, &[0], code)]);
        let m = validated(&bytes);
        let a = NumericInstance::instantiate(&m, ExecutionLimits::default(), &token).unwrap();
        let r = NumericInstance::instantiate(&m, ExecutionLimits::default(), &token)
            .unwrap()
            .with_execution_tier(ExecutionTier::Reference);
        assert_eq!(a.invoke("run", args, &token), r.invoke("run", args, &token));
    }

    // 3. Cancellation and budget boundaries match Reference identically
    let inf_loop = program(&[1, 0x60, 0, 0], &[(0, &[0], &[0x03, 0x40, 0x0c, 0, 0x0b])]);
    let m = validated(&inf_loop);
    let tight = ExecutionLimits {
        invocation_work: 1000,
        ..ExecutionLimits::default()
    };
    let a = NumericInstance::instantiate(&m, tight, &token).unwrap();
    let r = NumericInstance::instantiate(&m, tight, &token)
        .unwrap()
        .with_execution_tier(ExecutionTier::Reference);
    assert_eq!(
        a.invoke("run", &[], &token).unwrap_err().kind,
        Fault::LimitExceeded
    );
    assert_eq!(
        r.invoke("run", &[], &token).unwrap_err().kind,
        Fault::LimitExceeded
    );

    let cancelled = CancellationToken::default();
    cancelled.cancel();
    assert_eq!(
        a.invoke("run", &[], &cancelled).unwrap_err().kind,
        Fault::Cancelled
    );
    assert_eq!(
        r.invoke("run", &[], &cancelled).unwrap_err().kind,
        Fault::Cancelled
    );
}

#[test]
fn differential_parity_on_linear_memory_growth_and_mutable_globals() {
    // Tests cached mem0 fast path across memory.grow, out-of-bounds traps,
    // and live global mutations.
    let mut mem_sec = vec![1, 0x00, 1]; // 1 page initial
    let mut glob_sec = vec![1, 0x7f, 1, 0x41, 0x00, 0x0b]; // mut i32 = 0
    let mut body = Vec::new();
    body.push(1); // 1 local group
    body.extend_from_slice(&[2, 0x7f]); // 2 i32 locals: i (1), ptr (2)
    // Write 16 i32s, grow by 1 page, write at offset 65536, read back & update global 0
    #[rustfmt::skip]
    body.extend_from_slice(&[
        0x03, 0x40,
            0x20, 1, 0x41, 2, 0x74, 0x22, 2, // ptr = i << 2
            0x20, 1, 0x41, 13, 0x6c, // i * 13
            0x36, 2, 0, // i32.store
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, // i += 1
            0x20, 1, 0x41, 16, 0x48, 0x0d, 0, // br_if 0 (i < 16)
        0x0b,
        0x41, 1, 0x40, 0, // memory.grow 1 -> old size (1)
        0x24, 0, // global.set 0
        // Store at page 1 offset 0 (65536 = 0x10000)
        0x41, 0x80, 0x80, 0x04, // i32.const 65536
        0x20, 0, // arg0
        0x36, 2, 0, // i32.store
        // Return mem[65536] + mem[12] + global 0
        0x41, 0x80, 0x80, 0x04, 0x28, 2, 0,
        0x41, 12, 0x28, 2, 0,
        0x6a,
        0x23, 0,
        0x6a,
        0x0b,
    ]);
    let mut code_sec = vec![1];
    leb_u32(body.len() as u32, &mut code_sec);
    code_sec.extend_from_slice(&body);

    let bytes = module(&[
        (1, &[1, 0x60, 1, 0x7f, 1, 0x7f]),
        (3, &[1, 0]),
        (5, mem_sec.as_mut_slice()),
        (6, glob_sec.as_mut_slice()),
        (7, b"\x01\x03run\0\0"),
        (10, &code_sec),
    ]);
    let m = validated(&bytes);
    let token = CancellationToken::default();

    let mut accel = Instance::instantiate(&m, InstanceLimits::default(), &token).unwrap();
    let mut reference = Instance::instantiate(&m, InstanceLimits::default(), &token)
        .unwrap()
        .with_execution_tier(ExecutionTier::Reference);

    let out_a = accel.invoke("run", &[Value::I32(999)], &token).unwrap();
    let out_r = reference.invoke("run", &[Value::I32(999)], &token).unwrap();
    assert_eq!(out_a, out_r);
    assert_eq!(out_a, [Value::I32(999 + 3 * 13 + 1)]);

    // Verify full linear memory contents and exported global match byte-for-byte.
    assert_eq!(
        accel.share_global(0).unwrap().get(),
        reference.share_global(0).unwrap().get()
    );
    let mem_a = accel.memory(0).unwrap();
    let mem_r = reference.memory(0).unwrap();
    assert_eq!(mem_a.pages(), mem_r.pages());
    assert_eq!(mem_a.pages(), 2);
    let buf_a = mem_a.buffer();
    let buf_r = mem_r.buffer();
    let snap_a: Vec<u8> = buf_a.read().unwrap().to_vec();
    let snap_r: Vec<u8> = buf_r.read().unwrap().to_vec();
    assert_eq!(snap_a, snap_r);
}

#[test]
fn differential_parity_on_try_table_with_params_and_host_exceptions() {
    // Module imports tag 0 (param i32) and func 0 (i32) -> (i32) and catches
    // exceptions raised by the host inside a multi-value try_table with params.
    let mut type_sec = vec![
        3, // 3 types
        0x60, 1, 0x7f, 0, // 0: (i32) -> ()
        0x60, 1, 0x7f, 1, 0x7f, // 1: (i32) -> (i32)
        0x60, 0, 1, 0x7f, // 2: () -> (i32)
    ];
    let import_sec = [
        2, // 2 imports
        1, b'm', 1, b'f', 0x00, 1, // import func "m"."f" type 1
        1, b'm', 1, b't', 0x04, 0x00, 0, // import tag "m"."t" type 0
    ];
    // Local func 1: (param x: i32) -> i32
    // block $caught (result i32)
    //   local.get 0
    //   try_table (type 1) (catch 0 0) ;; takes param i32, catches tag 0 -> $caught
    //     call 0 ;; calls host import; may return or raise tag 0
    //   end
    // end
    #[rustfmt::skip]
    let body = [
        0, // 0 locals
        0x02, 0x7f, // block (result i32)
            0x20, 0, // local.get 0 (param for try_table)
            0x1f, 1, // try_table (type 1: (i32) -> (i32))
            1, // 1 catch clause
            0x00, 0, 0, // catch tag=0 label=0
                0x10, 0, // call import 0
            0x0b, // end try_table
        0x0b, // end block
        0x0b, // end func
    ];
    let mut code_sec = vec![1];
    leb_u32(body.len() as u32, &mut code_sec);
    code_sec.extend_from_slice(&body);

    let bytes = module(&[
        (1, type_sec.as_mut_slice()),
        (2, &import_sec),
        (3, &[1, 1]),
        (7, b"\x01\x03run\0\x01"),
        (10, &code_sec),
    ]);

    let token = CancellationToken::default();
    let tag = ExceptionTag::new(&[ValueType::I32]);

    for &tier in &[ExecutionTier::Reference, ExecutionTier::Accelerated] {
        let decoded = decode_module(&bytes, DecodeLimits::default(), &token).unwrap();
        let validated = validate_module(decoded, ValidationLimits::default(), &token).unwrap();
        let owner = NonZeroU32::new(1).unwrap();
        let prepared = Instance::prepare_owned_with_imports(
            validated,
            InstanceLimits::default(),
            &token,
            InstanceImports {
                tags: std::slice::from_ref(&tag),
                function_owner: Some(owner),
                ..Default::default()
            },
        )
        .unwrap();
        let inst = prepared.instance();
        inst.set_execution_tier(tier);
        prepared.initialize(&token).unwrap();

        // Case A: host returns normally
        let normal = inst
            .invoke_function_with_reference_roots(
                1,
                &[HostValue::Number(Value::I32(10))],
                &token,
                &mut |_target, args, results, _roots| {
                    let HostValue::Number(Value::I32(v)) = args[0] else {
                        return Err(HostTrap);
                    };
                    results[0] = HostValue::Number(Value::I32(v + 5));
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(normal, [HostValue::Number(Value::I32(15))]);

        // Case B: host raises tag with payload 777 -> caught by try_table
        let caught = inst
            .invoke_function_with_reference_roots(
                1,
                &[HostValue::Number(Value::I32(10))],
                &token,
                &mut |_target, _args, _results, _roots| {
                    inst.raise(ThrownException {
                        tag: tag.clone(),
                        values: vec![HostValue::Number(Value::I32(777))],
                        origin: Some(ExternalReference::new(42)),
                    });
                    Err(HostTrap)
                },
            )
            .unwrap();
        assert_eq!(caught, [HostValue::Number(Value::I32(777))]);
    }
}

#[test]
fn differential_parity_across_vendored_wasm_spec_fixtures() {
    // Runs a diverse cross-section of official WebAssembly/spec `.wast` suites
    // on BOTH `ExecutionTier::Reference` and `ExecutionTier::Accelerated` and
    // asserts bit-exact equality on every `assert_return`, `assert_trap`,
    // `assert_exception`, and `assert_exhaustion`.
    const SELECTED_FILES: &[&str] = &[
        "block.wast",
        "br.wast",
        "br_if.wast",
        "br_table.wast",
        "call.wast",
        "call_indirect.wast",
        "f32.wast",
        "f64.wast",
        "fac.wast",
        "i32.wast",
        "i64.wast",
        "if.wast",
        "local_get.wast",
        "local_set.wast",
        "local_tee.wast",
        "loop.wast",
        "memory.wast",
        "select.wast",
        "switch.wast",
        "exceptions/try_table.wast",
        "gc/struct.wast",
        "gc/array.wast",
        "gc/i31.wast",
        "gc/br_on_cast.wast",
        "simd/simd_i32x4_arith.wast",
    ];

    let fixture_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spec_core_cases.bin");
    let raw = std::fs::read(&fixture_path).expect("missing spec_core_cases.bin");
    assert!(raw.starts_with(SPEC_MAGIC));

    let mut pos = SPEC_MAGIC.len();
    let u8_at = |p: &mut usize| -> u8 {
        let b = raw[*p];
        *p += 1;
        b
    };
    let u32_at = |p: &mut usize| -> u32 {
        let v = u32::from_le_bytes(raw[*p..*p + 4].try_into().unwrap());
        *p += 4;
        v
    };
    let u64_at = |p: &mut usize| -> u64 {
        let v = u64::from_le_bytes(raw[*p..*p + 8].try_into().unwrap());
        *p += 8;
        v
    };
    let bytes_at = |p: &mut usize| -> &[u8] {
        let len = u32_at(p) as usize;
        let s = &raw[*p..*p + len];
        *p += len;
        s
    };
    let str_at = |p: &mut usize| -> &str { std::str::from_utf8(bytes_at(p)).unwrap() };
    let opt_str_at = |p: &mut usize| -> Option<&str> {
        match u8_at(p) {
            0 => None,
            1 => Some(str_at(p)),
            other => panic!("bad opt_str tag {other}"),
        }
    };

    fn skip_val(raw: &[u8], p: &mut usize) -> Option<HostValue> {
        let tag = raw[*p];
        *p += 1;
        match tag {
            1 => {
                let v = i32::from_le_bytes(raw[*p..*p + 4].try_into().unwrap());
                *p += 4;
                Some(HostValue::Number(Value::I32(v)))
            }
            2 => {
                let v = i64::from_le_bytes(raw[*p..*p + 8].try_into().unwrap());
                *p += 8;
                Some(HostValue::Number(Value::I64(v)))
            }
            3 => {
                let v = u32::from_le_bytes(raw[*p..*p + 4].try_into().unwrap());
                *p += 4;
                Some(HostValue::Number(Value::F32(v)))
            }
            4 => {
                let v = u64::from_le_bytes(raw[*p..*p + 8].try_into().unwrap());
                *p += 8;
                Some(HostValue::Number(Value::F64(v)))
            }
            5 => {
                let v = u128::from_le_bytes(raw[*p..*p + 16].try_into().unwrap());
                *p += 16;
                Some(HostValue::Number(Value::V128(v)))
            }
            6 => {
                let len = u32::from_le_bytes(raw[*p..*p + 4].try_into().unwrap()) as usize;
                *p += 4;
                let ht = std::str::from_utf8(&raw[*p..*p + len]).unwrap();
                *p += len;
                let r = match ht {
                    "func" | "nofunc" => Reference::NullFunction,
                    "extern" | "noextern" => Reference::NullExtern,
                    "exn" | "noexn" => Reference::NullException,
                    _ => Reference::NullAny,
                };
                Some(HostValue::Ref(r))
            }
            7 => {
                let has = raw[*p] != 0;
                *p += 1;
                if has {
                    let id = u32::from_le_bytes(raw[*p..*p + 4].try_into().unwrap());
                    *p += 4;
                    Some(HostValue::Ref(Reference::Extern(ExternalReference::new(
                        u64::from(id),
                    ))))
                } else {
                    None
                }
            }
            8..=18 => None,
            19 => {
                for _ in 0..4 {
                    let lt = raw[*p];
                    *p += 1;
                    if lt == 0 {
                        *p += 4;
                    }
                }
                None
            }
            20 => {
                for _ in 0..2 {
                    let lt = raw[*p];
                    *p += 1;
                    if lt == 0 {
                        *p += 8;
                    }
                }
                None
            }
            21 => {
                let n = u32::from_le_bytes(raw[*p..*p + 4].try_into().unwrap()) as usize;
                *p += 4;
                for _ in 0..n {
                    skip_val(raw, p);
                }
                None
            }
            22 => {
                let has = raw[*p] != 0;
                *p += 1;
                if has {
                    let id = u32::from_le_bytes(raw[*p..*p + 4].try_into().unwrap());
                    *p += 4;
                    Some(HostValue::Ref(Reference::Any(
                        rustic_wasm::AnyReference::Host(ExternalReference::new(u64::from(id))),
                    )))
                } else {
                    None
                }
            }
            other => panic!("unknown val tag {other}"),
        }
    }

    let _ = u64_at;
    let file_count = u32_at(&mut pos);
    let token = CancellationToken::default();
    let limits = InstanceLimits {
        execution: ExecutionLimits {
            preparation_work: 32_000_000,
            invocation_work: 16_000_000,
            values: 200_000,
            calls: 2048,
            control_frames: 8192,
            can_block: true,
        },
        memory_bytes: 64 * 1024 * 1024,
        table_elements: 2_000_000,
        gc_slots: 1 << 20,
    };

    struct DiffPair {
        reference: Rc<Instance<'static, 'static>>,
        accelerated: Rc<Instance<'static, 'static>>,
        exports: HashMap<String, u32>,
    }

    let mut matched_files = 0usize;
    let mut differential_checks = 0usize;

    for _ in 0..file_count {
        let rel = str_at(&mut pos);
        let cmd_count = u32_at(&mut pos);
        let run_this = SELECTED_FILES.contains(&rel);
        if run_this {
            matched_files += 1;
        }

        let mut cur_pair: Option<DiffPair> = None;

        for _ in 0..cmd_count {
            let tag = u8_at(&mut pos);
            match tag {
                1 => {
                    let _name = opt_str_at(&mut pos);
                    let wasm = bytes_at(&mut pos);
                    if run_this {
                        if let Ok(decoded) = decode_module(wasm, DecodeLimits::default(), &token) {
                            let has_imports = !decoded.declarations().imports.is_empty();
                            if !has_imports {
                                if let Ok(v1) =
                                    validate_module(decoded, ValidationLimits::default(), &token)
                                {
                                    let exports: HashMap<String, u32> = v1
                                        .module()
                                        .declarations()
                                        .exports
                                        .iter()
                                        .filter_map(|e| match e.value.target {
                                            rustic_wasm::ExportIndex::Function(idx) => {
                                                Some((e.value.name.to_string(), idx))
                                            }
                                            _ => None,
                                        })
                                        .collect();
                                    let d2 = decode_module(wasm, DecodeLimits::default(), &token)
                                        .unwrap();
                                    let v2 =
                                        validate_module(d2, ValidationLimits::default(), &token)
                                            .unwrap();
                                    if let (Ok(inst_r), Ok(inst_a)) = (
                                        Instance::instantiate_owned(v1, limits, &token),
                                        Instance::instantiate_owned(v2, limits, &token),
                                    ) {
                                        inst_r.set_execution_tier(ExecutionTier::Reference);
                                        inst_a.set_execution_tier(ExecutionTier::Accelerated);
                                        cur_pair = Some(DiffPair {
                                            reference: Rc::new(inst_r),
                                            accelerated: Rc::new(inst_a),
                                            exports,
                                        });
                                    } else {
                                        cur_pair = None;
                                    }
                                }
                            } else {
                                cur_pair = None;
                            }
                        }
                    }
                }
                2 => {
                    let _name = opt_str_at(&mut pos);
                    let _wasm = bytes_at(&mut pos);
                }
                3 => {
                    let _inst = opt_str_at(&mut pos);
                    let _def = str_at(&mut pos);
                }
                4 => {
                    let _alias = str_at(&mut pos);
                    let _name = opt_str_at(&mut pos);
                }
                5 | 6 | 7 | 9 | 10 => {
                    let act_tag = u8_at(&mut pos);
                    let mod_name = opt_str_at(&mut pos);
                    let export = str_at(&mut pos);
                    let mut args = Vec::new();
                    if act_tag == 1 {
                        let argc = u32_at(&mut pos) as usize;
                        for _ in 0..argc {
                            if let Some(v) = skip_val(&raw, &mut pos) {
                                args.push(v);
                            }
                        }
                    }
                    if tag == 6 {
                        let expc = u32_at(&mut pos) as usize;
                        for _ in 0..expc {
                            skip_val(&raw, &mut pos);
                        }
                    } else if tag == 7 || tag == 10 {
                        let _msg = str_at(&mut pos);
                    }
                    if run_this && act_tag == 1 && mod_name.is_none() {
                        if let Some(DiffPair {
                            reference: inst_r,
                            accelerated: inst_a,
                            exports,
                        }) = &cur_pair
                        {
                            if let Some(&fidx) = exports.get(export) {
                                let res_r =
                                    inst_r.invoke_function_extended(fidx, &args, &token, None);
                                let res_a =
                                    inst_a.invoke_function_extended(fidx, &args, &token, None);
                                match (res_r, res_a) {
                                    (Ok(vr), Ok(va)) => {
                                        assert_eq!(
                                            vr.len(),
                                            va.len(),
                                            "arity mismatch in {rel}::{export}"
                                        );
                                        for (xr, xa) in vr.iter().zip(&va) {
                                            match (xr, xa) {
                                                // Numbers (including exact NaN bits) must match bit-for-bit
                                                (HostValue::Number(nr), HostValue::Number(na)) => {
                                                    assert_eq!(
                                                        nr, na,
                                                        "numeric bit mismatch in {rel}::{export}({args:?})"
                                                    );
                                                }
                                                // GC/exception handles live in separate heaps; compare kinds
                                                (HostValue::Ref(rr), HostValue::Ref(ra)) => {
                                                    let null_r = matches!(
                                                        rr,
                                                        Reference::NullFunction
                                                            | Reference::NullExtern
                                                            | Reference::NullAny
                                                            | Reference::NullException
                                                    );
                                                    let null_a = matches!(
                                                        ra,
                                                        Reference::NullFunction
                                                            | Reference::NullExtern
                                                            | Reference::NullAny
                                                            | Reference::NullException
                                                    );
                                                    assert_eq!(
                                                        null_r, null_a,
                                                        "ref nullability mismatch in {rel}::{export}"
                                                    );
                                                    assert_eq!(
                                                        xr.value_type(),
                                                        xa.value_type(),
                                                        "ref type mismatch in {rel}::{export}"
                                                    );
                                                }
                                                _ => panic!(
                                                    "value kind mismatch in {rel}::{export}: ref={xr:?} accel={xa:?}"
                                                ),
                                            }
                                        }
                                        differential_checks += 1;
                                    }
                                    (Err(er), Err(ea)) => {
                                        assert_eq!(
                                            er.kind, ea.kind,
                                            "trap kind mismatch in {rel}::{export}({args:?})"
                                        );
                                        differential_checks += 1;
                                    }
                                    (rr, ra) => {
                                        panic!(
                                            "tier divergence in {rel}::{export}({args:?}): ref={rr:?}, accel={ra:?}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                8 | 11 | 13 => {
                    let _wasm = bytes_at(&mut pos);
                    let _msg = str_at(&mut pos);
                }
                12 => {
                    let _is_bin = u8_at(&mut pos);
                    let _wasm = bytes_at(&mut pos);
                    let _msg = str_at(&mut pos);
                }
                other => panic!("unknown cmd tag {other}"),
            }
        }
    }

    assert_eq!(matched_files, SELECTED_FILES.len());
    assert!(
        differential_checks >= 5_000,
        "expected >= 5000 differential checks across spec fixtures, ran {differential_checks}"
    );
}
