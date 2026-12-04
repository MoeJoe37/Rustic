//! M12 `perf.interpreter` (PERF-02) integration tests:
//! bytecode quickening, int32 overflow & string fallback, superinstruction
//! peephole fusion equivalence, PropertyIc & CallIc mono->poly->mega transitions,
//! shape mutation invalidation, and budget limits.

use rustic_js::vm::fast_path::{
    CallIc, CalleeId, FastPathError, FastPathLimits, FastPathMetrics, FastRuntime, FastValue,
    IcState, IcTransition, MAX_POLY_ENTRIES, PropertyIc, PropertyKeyId, QuickenedOp,
    QuickenedProgram, QuickenedVm, ShapeId, SlotIndex, SuperinstructionPass, TargetEntry,
    execute_reference, run_differential_equivalence,
};

#[test]
fn quickening_specializes_int32_arithmetic_and_hits_fast_path() {
    let mut program = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            QuickenedOp::LoadLocal { dst: 1, local: 1 },
            QuickenedOp::Add {
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            QuickenedOp::Sub {
                dst: 3,
                lhs: 2,
                rhs: 1,
            },
            QuickenedOp::Mul {
                dst: 4,
                lhs: 3,
                rhs: 1,
            },
            QuickenedOp::Lt {
                dst: 5,
                lhs: 0,
                rhs: 4,
            },
            QuickenedOp::JumpIfFalse { cond: 5, target: 8 },
            QuickenedOp::Return { src: 4 },
            QuickenedOp::Return { src: 0 },
        ],
        constants: vec![],
        registers: 6,
        locals: 2,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };

    let limits = FastPathLimits::default();
    let mut runtime = FastRuntime::new();
    let mut vm = QuickenedVm::new(0, 0, limits).expect("vm");
    let locals = [FastValue::Int32(7), FastValue::Int32(3)];

    // First run quickens Add, Sub, Mul, Lt in place.
    let v1 = vm
        .execute(&mut program, &mut runtime, FastValue::Undefined, &locals)
        .expect("run 1");
    assert!(v1.bit_eq(&FastValue::Int32(21)));
    assert_eq!(vm.metrics.quickenings, 4);
    assert!(matches!(program.ops[2], QuickenedOp::AddInt32 { .. }));
    assert!(matches!(program.ops[3], QuickenedOp::SubInt32 { .. }));
    assert!(matches!(program.ops[4], QuickenedOp::MulInt32 { .. }));
    assert!(matches!(program.ops[5], QuickenedOp::LtInt32 { .. }));

    // Second run hits all 4 specialized quickened ops.
    let v2 = vm
        .execute(&mut program, &mut runtime, FastValue::Undefined, &locals)
        .expect("run 2");
    assert!(v2.bit_eq(&FastValue::Int32(21)));
    assert_eq!(vm.metrics.quickened_hits, 4);
    assert_eq!(vm.metrics.dequickens, 0);

    // Matches reference interpreter bit-for-bit.
    let ref_val = execute_reference(
        &program,
        &mut runtime,
        FastValue::Undefined,
        &locals,
        &limits,
    )
    .expect("ref");
    assert!(ref_val.bit_eq(&v2));
}

#[test]
fn int32_overflow_and_negative_zero_dequicken_to_exact_f64() {
    let limits = FastPathLimits::default();
    let mut runtime = FastRuntime::new();

    // 1. Addition overflow: i32::MAX + 1 -> 2147483648.0
    let mut add_prog = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            QuickenedOp::LoadLocal { dst: 1, local: 1 },
            QuickenedOp::Add {
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            QuickenedOp::Return { src: 2 },
        ],
        constants: vec![],
        registers: 3,
        locals: 2,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };
    let mut vm = QuickenedVm::new(0, 0, limits).expect("vm");
    // Warm up to quicken Add -> AddInt32.
    let warm = vm
        .execute(
            &mut add_prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Int32(10), FastValue::Int32(20)],
        )
        .expect("warm");
    assert!(warm.bit_eq(&FastValue::Int32(30)));
    assert!(matches!(add_prog.ops[2], QuickenedOp::AddInt32 { .. }));

    // Trigger overflow: i32::MAX + 1 must de-quicken and produce exact f64.
    let overflow_locals = [FastValue::Int32(i32::MAX), FastValue::Int32(1)];
    let fast_ov = vm
        .execute(
            &mut add_prog,
            &mut runtime,
            FastValue::Undefined,
            &overflow_locals,
        )
        .expect("overflow");
    let ref_ov = execute_reference(
        &add_prog,
        &mut runtime,
        FastValue::Undefined,
        &overflow_locals,
        &limits,
    )
    .expect("ref overflow");
    assert!(fast_ov.bit_eq(&ref_ov));
    assert!(fast_ov.bit_eq(&FastValue::Float64(2_147_483_648.0)));
    assert!(matches!(add_prog.ops[2], QuickenedOp::Add { .. }));
    assert_eq!(vm.metrics.dequickens, 1);
    assert_eq!(vm.metrics.overflow_fallbacks, 1);

    // 2. Subtraction overflow: i32::MIN - 1 -> -2147483649.0
    let mut sub_prog = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            QuickenedOp::LoadLocal { dst: 1, local: 1 },
            QuickenedOp::Sub {
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            QuickenedOp::Return { src: 2 },
        ],
        constants: vec![],
        registers: 3,
        locals: 2,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };
    let _ = vm
        .execute(
            &mut sub_prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Int32(5), FastValue::Int32(2)],
        )
        .expect("sub warm");
    let sub_locals = [FastValue::Int32(i32::MIN), FastValue::Int32(1)];
    let fast_sub = vm
        .execute(
            &mut sub_prog,
            &mut runtime,
            FastValue::Undefined,
            &sub_locals,
        )
        .expect("sub ov");
    let ref_sub = execute_reference(
        &sub_prog,
        &mut runtime,
        FastValue::Undefined,
        &sub_locals,
        &limits,
    )
    .expect("ref sub");
    assert!(fast_sub.bit_eq(&ref_sub));
    assert!(fast_sub.bit_eq(&FastValue::Float64(-2_147_483_649.0)));

    // 3. Multiplication overflow & IEEE-754 negative zero (-1 * 0 == -0.0)
    let mut mul_prog = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            QuickenedOp::LoadLocal { dst: 1, local: 1 },
            QuickenedOp::Mul {
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            QuickenedOp::Return { src: 2 },
        ],
        constants: vec![],
        registers: 3,
        locals: 2,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };
    let _ = vm
        .execute(
            &mut mul_prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Int32(3), FastValue::Int32(4)],
        )
        .expect("mul warm");
    let neg_zero_locals = [FastValue::Int32(-1), FastValue::Int32(0)];
    let fast_nz = vm
        .execute(
            &mut mul_prog,
            &mut runtime,
            FastValue::Undefined,
            &neg_zero_locals,
        )
        .expect("mul neg zero");
    let ref_nz = execute_reference(
        &mul_prog,
        &mut runtime,
        FastValue::Undefined,
        &neg_zero_locals,
        &limits,
    )
    .expect("ref neg zero");
    assert!(fast_nz.bit_eq(&ref_nz));
    assert_eq!(fast_nz.canonical_number_bits(), Some((-0.0_f64).to_bits()));

    let big_mul_locals = [FastValue::Int32(100_000), FastValue::Int32(100_000)];
    let fast_big = vm
        .execute(
            &mut mul_prog,
            &mut runtime,
            FastValue::Undefined,
            &big_mul_locals,
        )
        .expect("mul ov");
    let ref_big = execute_reference(
        &mul_prog,
        &mut runtime,
        FastValue::Undefined,
        &big_mul_locals,
        &limits,
    )
    .expect("ref big");
    assert!(fast_big.bit_eq(&ref_big));
    assert!(fast_big.bit_eq(&FastValue::Float64(10_000_000_000.0)));
}

#[test]
fn non_numeric_string_concat_dequickens_add_and_matches_reference() {
    let limits = FastPathLimits::default();
    let mut runtime = FastRuntime::new();
    let mut prog = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            QuickenedOp::LoadLocal { dst: 1, local: 1 },
            QuickenedOp::Add {
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            QuickenedOp::Return { src: 2 },
        ],
        constants: vec![],
        registers: 3,
        locals: 2,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };
    let mut vm = QuickenedVm::new(0, 0, limits).expect("vm");

    // Warm up with Int32 so op quickens to AddInt32.
    let _ = vm
        .execute(
            &mut prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Int32(1), FastValue::Int32(2)],
        )
        .expect("warm");
    assert!(matches!(prog.ops[2], QuickenedOp::AddInt32 { .. }));

    // Now execute with string + int32: must de-quicken and concatenate identically.
    let str_locals = [FastValue::Str(String::from("count=")), FastValue::Int32(42)];
    let fast = vm
        .execute(&mut prog, &mut runtime, FastValue::Undefined, &str_locals)
        .expect("str concat");
    let reference = execute_reference(
        &prog,
        &mut runtime,
        FastValue::Undefined,
        &str_locals,
        &limits,
    )
    .expect("ref concat");
    assert!(fast.bit_eq(&reference));
    assert_eq!(fast, FastValue::Str(String::from("count=42")));
    assert!(matches!(prog.ops[2], QuickenedOp::Add { .. }));
    assert_eq!(vm.metrics.dequickens, 1);
}

#[test]
fn superinstruction_pass_fuses_all_four_patterns_and_matches_reference() {
    let limits = FastPathLimits::default();
    let mut runtime = FastRuntime::new();
    let key_x = PropertyKeyId(1);
    let key_y = PropertyKeyId(2);
    let shape_point = ShapeId(10);
    runtime.define_shape(shape_point, &[(key_x, SlotIndex(0)), (key_y, SlotIndex(1))]);
    let obj_local =
        runtime.alloc_object(shape_point, vec![FastValue::Int32(5), FastValue::Int32(11)]);
    let obj_this = runtime.alloc_object(
        shape_point,
        vec![FastValue::Int32(100), FastValue::Int32(200)],
    );

    // Program containing all four fusible sequences plus a loop:
    // locals: 0 = i (counter), 1 = acc, 2 = obj_local
    // Loop from i = 0 while i < 50:
    //   r0 = locals[0] + 1         (LoadLocal + AddConst -> LoadLocalAddConst)
    //   r1 = locals[2].x           (LoadLocal + GetProp  -> LoadLocalGetProp)
    //   r2 = this.y                (LoadThis  + GetProp  -> LoadThisGetProp)
    //   r3 = acc + r0 + r1 + r2
    //   acc = r3
    //   i += 1; if i < limit goto loop_body  (IncLocal + JumpIfLocalLt -> IncLocalLtJump)
    let program = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadConst {
                dst: 4,
                const_idx: 0, // limit = 50
            },
            // pc 1 (loop header): LoadLocal + AddConst -> LoadLocalAddConst
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            QuickenedOp::AddConst {
                dst: 0,
                src: 0,
                imm: 1,
            },
            // pc 3: LoadLocal + GetProp -> LoadLocalGetProp
            QuickenedOp::LoadLocal { dst: 1, local: 2 },
            QuickenedOp::GetProp {
                dst: 1,
                object: 1,
                key: key_x,
                ic_site: 0,
            },
            // pc 5: LoadThis + GetProp -> LoadThisGetProp
            QuickenedOp::LoadThis { dst: 2 },
            QuickenedOp::GetProp {
                dst: 2,
                object: 2,
                key: key_y,
                ic_site: 1,
            },
            // pc 7: acc = acc + r0 + r1 + r2
            QuickenedOp::LoadLocal { dst: 3, local: 1 },
            QuickenedOp::Add {
                dst: 3,
                lhs: 3,
                rhs: 0,
            },
            QuickenedOp::Add {
                dst: 3,
                lhs: 3,
                rhs: 1,
            },
            QuickenedOp::Add {
                dst: 3,
                lhs: 3,
                rhs: 2,
            },
            QuickenedOp::StoreLocal { local: 1, src: 3 },
            // pc 12: IncLocal + JumpIfLocalLt -> IncLocalLtJump (target = 1)
            QuickenedOp::IncLocal { local: 0, step: 1 },
            QuickenedOp::JumpIfLocalLt {
                local: 0,
                limit_reg: 4,
                target: 1,
            },
            QuickenedOp::LoadLocal { dst: 3, local: 1 },
            QuickenedOp::Return { src: 3 },
        ],
        constants: vec![FastValue::Int32(50)],
        registers: 5,
        locals: 3,
        property_ic_sites: 2,
        call_ic_sites: 0,
    };

    let report = SuperinstructionPass::new()
        .optimize(&program, &limits)
        .expect("optimize");
    assert_eq!(report.fused_count, 4);
    assert_eq!(report.program.ops.len(), program.ops.len() - 4);
    assert!(matches!(
        report.program.ops[1],
        QuickenedOp::LoadLocalAddConst { .. }
    ));
    assert!(matches!(
        report.program.ops[2],
        QuickenedOp::LoadLocalGetProp { .. }
    ));
    assert!(matches!(
        report.program.ops[3],
        QuickenedOp::LoadThisGetProp { .. }
    ));
    assert!(matches!(
        report.program.ops[9],
        QuickenedOp::IncLocalLtJump { target: 1, .. }
    ));

    let initial_locals = [
        FastValue::Int32(0),
        FastValue::Int32(0),
        FastValue::Object(obj_local),
    ];
    let outcome = run_differential_equivalence(
        &program,
        &runtime,
        FastValue::Object(obj_this),
        &initial_locals,
        3,
        &limits,
    )
    .expect("differential equivalence");

    // Expected: sum_{i=0}^{49} ((i + 1) + 5 + 200) = 1275 + 50 * 205 = 11525.
    assert!(outcome.reference_value.bit_eq(&FastValue::Int32(11_525)));
    assert!(outcome.quickened_value.bit_eq(&outcome.reference_value));
    assert_eq!(outcome.fused_superinstructions, 4);
    assert!(outcome.metrics.superinstruction_hits >= 50 * 4 * 3);
    assert!(outcome.metrics.property_ic_hits > 0);
}

#[test]
fn superinstruction_pass_respects_basic_block_leaders() {
    let limits = FastPathLimits::default();
    let runtime = FastRuntime::new();

    // Jump targets pc 2 (the AddConst). Fusing pc 1 + pc 2 would be invalid
    // because jumping to pc 2 must skip LoadLocal!
    let program = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadConst {
                dst: 0,
                const_idx: 0, // r0 = 100
            },
            QuickenedOp::Jump { target: 3 },
            // pc 2: unreachable LoadLocal
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            // pc 3: jump target! Must NOT be fused with pc 2!
            QuickenedOp::AddConst {
                dst: 0,
                src: 0,
                imm: 7,
            },
            QuickenedOp::Return { src: 0 },
        ],
        constants: vec![FastValue::Int32(100)],
        registers: 1,
        locals: 1,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };

    let report = SuperinstructionPass::new()
        .optimize(&program, &limits)
        .expect("optimize");
    assert_eq!(report.fused_count, 0);

    let outcome = run_differential_equivalence(
        &program,
        &runtime,
        FastValue::Undefined,
        &[FastValue::Int32(1)],
        2,
        &limits,
    )
    .expect("differential");
    assert!(outcome.quickened_value.bit_eq(&FastValue::Int32(107)));
}

#[test]
fn property_ic_transitions_mono_poly_mega_and_invalidates_on_shape_mutation() {
    let limits = FastPathLimits::default();
    let mut metrics = FastPathMetrics::default();
    let mut ic = PropertyIc::new(2, &limits).expect("property ic");
    let key = PropertyKeyId(42);

    assert_eq!(ic.state(0), Some(&IcState::Uninitialized));

    // 1. Uninitialized -> Monomorphic
    let t1 = ic
        .update(0, ShapeId(1), key, SlotIndex(0), &mut metrics)
        .expect("mono");
    assert_eq!(t1, IcTransition::ToMonomorphic);
    assert!(matches!(ic.state(0), Some(IcState::Monomorphic(_))));
    assert_eq!(
        ic.lookup(0, ShapeId(1), key, &mut metrics),
        Some(SlotIndex(0))
    );

    // 2. Monomorphic -> Polymorphic (2, 3, 4 shapes)
    for idx in 2..=(MAX_POLY_ENTRIES as u32) {
        let tr = ic
            .update(0, ShapeId(idx), key, SlotIndex(idx), &mut metrics)
            .expect("poly");
        assert_eq!(tr, IcTransition::ToPolymorphic);
        assert!(matches!(
            ic.state(0),
            Some(IcState::Polymorphic { len, .. }) if usize::from(*len) == idx as usize
        ));
        assert_eq!(
            ic.lookup(0, ShapeId(idx), key, &mut metrics),
            Some(SlotIndex(idx))
        );
    }

    // 3. 5th distinct shape -> Megamorphic
    let t_mega = ic
        .update(0, ShapeId(5), key, SlotIndex(5), &mut metrics)
        .expect("mega");
    assert_eq!(t_mega, IcTransition::ToMegamorphic);
    assert_eq!(ic.state(0), Some(&IcState::Megamorphic));
    assert_eq!(ic.lookup(0, ShapeId(1), key, &mut metrics), None);
    assert_eq!(metrics.property_ic_transitions, 5);

    // 4. End-to-end GetPropSlot quickening + shape mutation invalidation in QuickenedVm
    let mut runtime = FastRuntime::new();
    let shape_a = ShapeId(100);
    runtime.define_shape(shape_a, &[(key, SlotIndex(0))]);
    let obj = runtime.alloc_object(shape_a, vec![FastValue::Int32(111), FastValue::Int32(222)]);

    let mut prog = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadLocal { dst: 0, local: 0 },
            QuickenedOp::GetProp {
                dst: 1,
                object: 0,
                key,
                ic_site: 0,
            },
            QuickenedOp::Return { src: 1 },
        ],
        constants: vec![],
        registers: 2,
        locals: 1,
        property_ic_sites: 1,
        call_ic_sites: 0,
    };

    let mut vm = QuickenedVm::new(1, 0, limits).expect("vm");
    let locals = [FastValue::Object(obj)];

    // Run 1 populates PropertyIc (Monomorphic).
    let r1 = vm
        .execute(&mut prog, &mut runtime, FastValue::Undefined, &locals)
        .expect("r1");
    assert!(r1.bit_eq(&FastValue::Int32(111)));
    assert!(vm.property_ic.state(0).expect("s0").is_monomorphic());

    // Run 2 hits Monomorphic IC and quickens GetProp -> GetPropSlot.
    let r2 = vm
        .execute(&mut prog, &mut runtime, FastValue::Undefined, &locals)
        .expect("r2");
    assert!(r2.bit_eq(&FastValue::Int32(111)));
    assert!(matches!(
        prog.ops[1],
        QuickenedOp::GetPropSlot {
            shape_id: ShapeId(100),
            slot: SlotIndex(0),
            ..
        }
    ));

    // Run 3 takes the specialized GetPropSlot fast path directly.
    let r3 = vm
        .execute(&mut prog, &mut runtime, FastValue::Undefined, &locals)
        .expect("r3");
    assert!(r3.bit_eq(&FastValue::Int32(111)));
    assert_eq!(vm.metrics.quickened_hits, 1);

    // Mutate shape_a so `key` now lives in SlotIndex(1) and invalidate PropertyIc!
    runtime.mutate_shape(
        shape_a,
        key,
        Some(SlotIndex(1)),
        Some((&mut vm.property_ic, &mut vm.metrics)),
    );
    assert!(vm.property_ic.state(0).expect("s0").is_uninitialized());
    assert_eq!(vm.metrics.property_ic_invalidations, 1);

    // Run 4 detects stale epoch on GetPropSlot, de-quickens, and reads updated slot 1 (222)!
    let r4 = vm
        .execute(&mut prog, &mut runtime, FastValue::Undefined, &locals)
        .expect("r4");
    let ref_r4 = execute_reference(&prog, &mut runtime, FastValue::Undefined, &locals, &limits)
        .expect("ref r4");
    assert!(r4.bit_eq(&ref_r4));
    assert!(r4.bit_eq(&FastValue::Int32(222)));
    assert_eq!(vm.metrics.dequickens, 1);
}

#[test]
fn call_ic_transitions_mono_poly_mega_and_call_mono_fallback() {
    let limits = FastPathLimits::default();
    let mut metrics = FastPathMetrics::default();
    let mut call_ic = CallIc::new(1, &limits).expect("call ic");

    assert!(call_ic.state(0).expect("s0").is_uninitialized());
    for id in 1..=5u32 {
        let target = TargetEntry {
            function_index: id - 1,
            expected_argc: 1,
        };
        let tr = call_ic
            .update(0, CalleeId(id), target, &mut metrics)
            .expect("update");
        match id {
            1 => {
                assert_eq!(tr, IcTransition::ToMonomorphic);
                assert!(call_ic.state(0).expect("s0").is_monomorphic());
            }
            2..=4 => {
                assert_eq!(tr, IcTransition::ToPolymorphic);
                assert!(call_ic.state(0).expect("s0").is_polymorphic());
            }
            5 => {
                assert_eq!(tr, IcTransition::ToMegamorphic);
                assert!(call_ic.state(0).expect("s0").is_megamorphic());
            }
            _ => unreachable!(),
        }
    }

    // End-to-end CallMono quickening + polymorphic callee switch in QuickenedVm.
    let mut runtime = FastRuntime::new();
    fn double_fn(args: &[FastValue]) -> FastValue {
        match args.first() {
            Some(FastValue::Int32(n)) => FastValue::Int32(n.saturating_mul(2)),
            Some(other) => FastValue::Float64(other.to_f64() * 2.0),
            None => FastValue::Int32(0),
        }
    }
    fn triple_fn(args: &[FastValue]) -> FastValue {
        match args.first() {
            Some(FastValue::Int32(n)) => FastValue::Int32(n.saturating_mul(3)),
            Some(other) => FastValue::Float64(other.to_f64() * 3.0),
            None => FastValue::Int32(0),
        }
    }

    let c1 = CalleeId(10);
    let c2 = CalleeId(20);
    runtime.register_host_fn(c1, 1, double_fn);
    runtime.register_host_fn(c2, 1, triple_fn);

    let mut prog = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadLocal { dst: 0, local: 0 }, // callee
            QuickenedOp::LoadLocal { dst: 1, local: 1 }, // arg0
            QuickenedOp::Call {
                dst: 2,
                callee: 0,
                args_start: 1,
                argc: 1,
                ic_site: 0,
            },
            QuickenedOp::Return { src: 2 },
        ],
        constants: vec![],
        registers: 3,
        locals: 2,
        property_ic_sites: 0,
        call_ic_sites: 1,
    };

    let mut vm = QuickenedVm::new(0, 1, limits).expect("vm");

    // Call 1 populates CallIc (Monomorphic).
    let r1 = vm
        .execute(
            &mut prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Closure(c1), FastValue::Int32(21)],
        )
        .expect("call 1");
    assert!(r1.bit_eq(&FastValue::Int32(42)));
    assert!(vm.call_ic.state(0).expect("s0").is_monomorphic());

    // Call 2 hits Monomorphic CallIc and quickens Call -> CallMono.
    let r2 = vm
        .execute(
            &mut prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Closure(c1), FastValue::Int32(10)],
        )
        .expect("call 2");
    assert!(r2.bit_eq(&FastValue::Int32(20)));
    assert!(matches!(
        prog.ops[2],
        QuickenedOp::CallMono {
            callee_id: CalleeId(10),
            argc: 1,
            ..
        }
    ));

    // Call 3 hits CallMono directly.
    let r3 = vm
        .execute(
            &mut prog,
            &mut runtime,
            FastValue::Undefined,
            &[FastValue::Closure(c1), FastValue::Int32(5)],
        )
        .expect("call 3");
    assert!(r3.bit_eq(&FastValue::Int32(10)));
    assert_eq!(vm.metrics.quickened_hits, 1);

    // Call 4 switches callee to c2 -> de-quickens CallMono -> Call, CallIc transitions to Polymorphic!
    let poly_locals = [FastValue::Closure(c2), FastValue::Int32(5)];
    let r4 = vm
        .execute(&mut prog, &mut runtime, FastValue::Undefined, &poly_locals)
        .expect("call 4");
    let ref_r4 = execute_reference(
        &prog,
        &mut runtime,
        FastValue::Undefined,
        &poly_locals,
        &limits,
    )
    .expect("ref call 4");
    assert!(r4.bit_eq(&ref_r4));
    assert!(r4.bit_eq(&FastValue::Int32(15)));
    assert!(matches!(prog.ops[2], QuickenedOp::Call { .. }));
    assert!(vm.call_ic.state(0).expect("s0").is_polymorphic());
    assert_eq!(vm.metrics.dequickens, 1);
}

#[test]
fn fast_path_budget_limits_and_validation_are_enforced() {
    let tight = FastPathLimits {
        max_ops: 2,
        max_registers: 2,
        max_locals: 2,
        max_property_ic_sites: 1,
        max_call_ic_sites: 1,
        max_steps: 5,
        max_call_depth: 2,
    };

    // Exceeds max_ops
    let too_many_ops = QuickenedProgram {
        ops: vec![
            QuickenedOp::LoadConst {
                dst: 0,
                const_idx: 0,
            },
            QuickenedOp::LoadConst {
                dst: 1,
                const_idx: 0,
            },
            QuickenedOp::Return { src: 0 },
        ],
        constants: vec![FastValue::Int32(1)],
        registers: 2,
        locals: 0,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };
    assert!(matches!(
        SuperinstructionPass::new().optimize(&too_many_ops, &tight),
        Err(FastPathError::OpsLimitExceeded { count: 3, max: 2 })
    ));

    // Exceeds IC table limits
    assert!(matches!(
        PropertyIc::new(2, &tight),
        Err(FastPathError::IcLimitExceeded {
            requested: 2,
            max: 1
        })
    ));
    assert!(matches!(
        CallIc::new(2, &tight),
        Err(FastPathError::IcLimitExceeded {
            requested: 2,
            max: 1
        })
    ));

    // Invalid jump target
    let bad_jump = QuickenedProgram {
        ops: vec![QuickenedOp::Jump { target: 99 }],
        constants: vec![],
        registers: 1,
        locals: 0,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };
    assert!(matches!(
        bad_jump.validate(&tight),
        Err(FastPathError::InvalidJumpTarget { target: 99, .. })
    ));

    // Infinite loop stopped by max_steps
    let mut inf_loop = QuickenedProgram {
        ops: vec![QuickenedOp::Jump { target: 0 }],
        constants: vec![],
        registers: 1,
        locals: 0,
        property_ic_sites: 0,
        call_ic_sites: 0,
    };
    let mut runtime = FastRuntime::new();
    let mut vm = QuickenedVm::new(0, 0, tight).expect("vm");
    assert!(matches!(
        vm.execute(&mut inf_loop, &mut runtime, FastValue::Undefined, &[]),
        Err(FastPathError::StepLimitExceeded { max_steps: 5 })
    ));
}
