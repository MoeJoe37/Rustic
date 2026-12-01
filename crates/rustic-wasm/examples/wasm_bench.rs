//! Benchmark comparing `ExecutionTier::Accelerated` against
//! `ExecutionTier::Reference` across realistic WebAssembly workloads.
//!
//! Run with:
//! `cargo run --release -p rustic-wasm --example wasm_bench`

use std::time::Instant;

use rustic_base::CancellationToken;
use rustic_wasm::{
    DecodeLimits, ExecutionLimits, ExecutionTier, Instance, InstanceLimits, NumericInstance,
    ValidationLimits, Value, decode_module, validate_module,
};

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

fn leb_i32(mut v: i32, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if (v == 0 && (b & 0x40) == 0) || (v == -1 && (b & 0x40) != 0) {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn section(id: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    leb_u32(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

type FuncSpec<'a> = (u32, &'a [(u32, u8)], &'a [u8]);

fn build_module(
    types: &[(&[u8], &[u8])],
    memories: Option<u32>,
    funcs: &[FuncSpec<'_>],
    export_name: &str,
    export_func: u32,
) -> Vec<u8> {
    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

    let mut sec = Vec::new();
    leb_u32(types.len() as u32, &mut sec);
    for (params, results) in types {
        sec.push(0x60);
        leb_u32(params.len() as u32, &mut sec);
        sec.extend_from_slice(params);
        leb_u32(results.len() as u32, &mut sec);
        sec.extend_from_slice(results);
    }
    section(1, &sec, &mut out);

    sec.clear();
    leb_u32(funcs.len() as u32, &mut sec);
    for (ty, _, _) in funcs {
        leb_u32(*ty, &mut sec);
    }
    section(3, &sec, &mut out);

    if let Some(pages) = memories {
        sec.clear();
        sec.push(1);
        sec.push(0x00);
        leb_u32(pages, &mut sec);
        section(5, &sec, &mut out);
    }

    sec.clear();
    sec.push(1);
    leb_u32(export_name.len() as u32, &mut sec);
    sec.extend_from_slice(export_name.as_bytes());
    sec.push(0x00);
    leb_u32(export_func, &mut sec);
    section(7, &sec, &mut out);

    sec.clear();
    leb_u32(funcs.len() as u32, &mut sec);
    for (_, locals, code) in funcs {
        let mut body = Vec::new();
        leb_u32(locals.len() as u32, &mut body);
        for (count, ty) in *locals {
            leb_u32(*count, &mut body);
            body.push(*ty);
        }
        body.extend_from_slice(code);
        body.push(0x0b);
        leb_u32(body.len() as u32, &mut sec);
        sec.extend_from_slice(&body);
    }
    section(10, &sec, &mut out);
    out
}

/// Tight loop summing `i * 3 ^ (i >> 2)` for `i in 0..n`.
fn loop_hash_module() -> Vec<u8> {
    // params: (n: i32) -> i32; locals: i: i32 (1), acc: i32 (2)
    #[rustfmt::skip]
    let code = [
        0x03, 0x40, // loop
            0x20, 2, // local.get $acc
            0x20, 1, 0x41, 3, 0x6c, // i * 3
            0x20, 1, 0x41, 2, 0x76, // i >> 2
            0x73, // xor
            0x6a, // add
            0x21, 2, // local.set $acc
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, // i = i + 1
            0x20, 1, 0x20, 0, 0x48, 0x0d, 0, // if i < n, br 0
        0x0b,
        0x20, 2,
    ];
    build_module(
        &[(&[0x7f], &[0x7f])],
        None,
        &[(0, &[(2, 0x7f)], &code)],
        "run",
        0,
    )
}

/// Recursive Fibonacci `fib(n)`.
fn fib_module() -> Vec<u8> {
    #[rustfmt::skip]
    let code = [
        0x20, 0, 0x41, 2, 0x48, // n < 2
        0x04, 0x7f,
            0x20, 0,
        0x05,
            0x20, 0, 0x41, 1, 0x6b, 0x10, 0,
            0x20, 0, 0x41, 2, 0x6b, 0x10, 0,
            0x6a,
        0x0b,
    ];
    build_module(&[(&[0x7f], &[0x7f])], None, &[(0, &[], &code)], "run", 0)
}

/// Linear memory write + read + accumulate over `n` i32 elements.
fn memory_scan_module() -> Vec<u8> {
    // params: (n: i32) -> i32; locals: i: i32 (1), sum: i32 (2), addr: i32 (3)
    #[rustfmt::skip]
    let code = [
        // Fill memory[i*4] = i * 7 + 1
        0x03, 0x40,
            0x20, 1, 0x41, 2, 0x74, 0x22, 3, // addr = i << 2
            0x20, 1, 0x41, 7, 0x6c, 0x41, 1, 0x6a, // i * 7 + 1
            0x36, 2, 0, // i32.store
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, // i += 1
            0x20, 1, 0x20, 0, 0x48, 0x0d, 0, // br_if 0 (i < n)
        0x0b,
        // Sum memory[i*4] over 8 passes
        0x41, 0, 0x21, 1, // i = 0
        0x03, 0x40,
            0x20, 1, 0x41, 2, 0x74, 0x21, 3, // addr = i << 2
            0x20, 2,
            0x20, 3, 0x28, 2, 0, // i32.load
            0x6a, 0x21, 2, // sum += val
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, // i += 1
            0x20, 1, 0x20, 0, 0x48, 0x0d, 0, // br_if 0 (i < n)
        0x0b,
        0x20, 2,
    ];
    build_module(
        &[(&[0x7f], &[0x7f])],
        Some(4),
        &[(0, &[(3, 0x7f)], &code)],
        "run",
        0,
    )
}

/// Floating-point f64 dot-product loop in linear memory.
fn f64_dot_module() -> Vec<u8> {
    // params: (n: i32) -> f64; locals: i: i32 (1), addr: i32 (2), sum: f64 (3)
    let mut code = Vec::new();
    // Initialize a[i] and b[i]
    #[rustfmt::skip]
    code.extend_from_slice(&[
        0x03, 0x40,
            0x20, 1, 0x41, 3, 0x74, 0x22, 2, // addr = i << 3
            0x20, 1, 0xb7, // f64.convert_i32_s
            0x39, 3, 0, // f64.store offset=0
            0x20, 2,
            0x20, 1, 0x41, 1, 0x6a, 0xb7, // f64(i+1)
            0x39, 3,
    ]);
    leb_u32(32_768, &mut code);
    #[rustfmt::skip]
    code.extend_from_slice(&[
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1,
            0x20, 1, 0x20, 0, 0x48, 0x0d, 0,
        0x0b,
        0x41, 0, 0x21, 1,
        0x03, 0x40,
            0x20, 1, 0x41, 3, 0x74, 0x21, 2,
            0x20, 3,
            0x20, 2, 0x2b, 3, 0, // f64.load offset=0
            0x20, 2, 0x2b, 3,
    ]);
    leb_u32(32_768, &mut code);
    #[rustfmt::skip]
    code.extend_from_slice(&[
            0xa2, // f64.mul
            0xa0, // f64.add
            0x21, 3,
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1,
            0x20, 1, 0x20, 0, 0x48, 0x0d, 0,
        0x0b,
        0x20, 3,
    ]);
    build_module(
        &[(&[0x7f], &[0x7c])],
        Some(2),
        &[(0, &[(2, 0x7f), (1, 0x7c)], &code)],
        "run",
        0,
    )
}

/// Tail-recursive accumulator countdown `sum(n, 0)`.
fn tail_sum_module() -> Vec<u8> {
    let mut code = Vec::new();
    // (param n: i32, acc: i32) -> i32
    #[rustfmt::skip]
    code.extend_from_slice(&[
        0x20, 0, 0x45,
        0x04, 0x40,
            0x20, 1, 0x0f,
        0x0b,
        0x20, 0, 0x41,
    ]);
    leb_i32(1, &mut code);
    #[rustfmt::skip]
    code.extend_from_slice(&[
        0x6b,
        0x20, 1, 0x20, 0, 0x6a,
        0x12, 0,
    ]);
    build_module(
        &[(&[0x7f, 0x7f], &[0x7f])],
        None,
        &[(0, &[], &code)],
        "run",
        0,
    )
}

fn bench_numeric(name: &str, bytes: &[u8], args: &[Value], rounds: usize) -> f64 {
    let token = CancellationToken::default();
    let decoded = decode_module(bytes, DecodeLimits::default(), &token).unwrap();
    let validated = validate_module(decoded, ValidationLimits::default(), &token).unwrap();
    let limits = ExecutionLimits {
        invocation_work: 500_000_000,
        ..ExecutionLimits::default()
    };

    let inst = NumericInstance::instantiate(&validated, limits, &token).unwrap();
    assert_eq!(inst.execution_tier(), ExecutionTier::Accelerated);

    // Warmup & verify bit-exact parity.
    let accel_val = inst.invoke("run", args, &token).unwrap();
    inst.set_execution_tier(ExecutionTier::Reference);
    let ref_val = inst.invoke("run", args, &token).unwrap();
    assert_eq!(accel_val, ref_val, "{name} tier mismatch");

    let t_ref = Instant::now();
    for _ in 0..rounds {
        let out = inst.invoke("run", args, &token).unwrap();
        std::hint::black_box(out);
    }
    let ref_ns = t_ref.elapsed().as_nanos() as f64 / rounds as f64;

    inst.set_execution_tier(ExecutionTier::Accelerated);
    let t_acc = Instant::now();
    for _ in 0..rounds {
        let out = inst.invoke("run", args, &token).unwrap();
        std::hint::black_box(out);
    }
    let acc_ns = t_acc.elapsed().as_nanos() as f64 / rounds as f64;

    let speedup = ref_ns / acc_ns;
    println!(
        "{name:<22} ref={:>8.3} ms  accel={:>8.3} ms  speedup={:>5.2}x  out={:?}",
        ref_ns / 1e6,
        acc_ns / 1e6,
        speedup,
        accel_val
    );
    speedup
}

fn bench_stateful(name: &str, bytes: &[u8], args: &[Value], rounds: usize) -> f64 {
    let token = CancellationToken::default();
    let decoded = decode_module(bytes, DecodeLimits::default(), &token).unwrap();
    let validated = validate_module(decoded, ValidationLimits::default(), &token).unwrap();
    let limits = InstanceLimits {
        execution: ExecutionLimits {
            invocation_work: 500_000_000,
            ..ExecutionLimits::default()
        },
        ..InstanceLimits::default()
    };

    let mut inst = Instance::instantiate(&validated, limits, &token).unwrap();
    assert_eq!(inst.execution_tier(), ExecutionTier::Accelerated);

    let accel_val = inst.invoke("run", args, &token).unwrap();
    inst.set_execution_tier(ExecutionTier::Reference);
    let ref_val = inst.invoke("run", args, &token).unwrap();
    assert_eq!(accel_val, ref_val, "{name} tier mismatch");

    let t_ref = Instant::now();
    for _ in 0..rounds {
        let out = inst.invoke("run", args, &token).unwrap();
        std::hint::black_box(out);
    }
    let ref_ns = t_ref.elapsed().as_nanos() as f64 / rounds as f64;

    inst.set_execution_tier(ExecutionTier::Accelerated);
    let t_acc = Instant::now();
    for _ in 0..rounds {
        let out = inst.invoke("run", args, &token).unwrap();
        std::hint::black_box(out);
    }
    let acc_ns = t_acc.elapsed().as_nanos() as f64 / rounds as f64;

    let speedup = ref_ns / acc_ns;
    println!(
        "{name:<22} ref={:>8.3} ms  accel={:>8.3} ms  speedup={:>5.2}x  out={:?}",
        ref_ns / 1e6,
        acc_ns / 1e6,
        speedup,
        accel_val
    );
    speedup
}

fn main() {
    println!("Rustic WebAssembly Execution Tier Benchmark (Reference vs Accelerated)");
    println!("-----------------------------------------------------------------------");
    let speedups = [
        bench_numeric(
            "loop_hash(500k)",
            &loop_hash_module(),
            &[Value::I32(500_000)],
            5,
        ),
        bench_numeric("fib(26)", &fib_module(), &[Value::I32(26)], 5),
        bench_numeric(
            "tail_sum(200k)",
            &tail_sum_module(),
            &[Value::I32(200_000), Value::I32(0)],
            5,
        ),
        bench_stateful(
            "memory_scan(64k)",
            &memory_scan_module(),
            &[Value::I32(65_536)],
            5,
        ),
        bench_stateful("f64_dot(4096)", &f64_dot_module(), &[Value::I32(4_096)], 10),
    ];
    let geomean = speedups
        .iter()
        .copied()
        .product::<f64>()
        .powf(1.0 / speedups.len() as f64);
    println!("-----------------------------------------------------------------------");
    println!("Geometric mean speedup: {geomean:.2}x");
}
