# ADR 0097 — WebAssembly SIMD in the interpreter

Date: 2026-11-29
Status: Accepted for M9

## Context

Fixed-width SIMD is part of WebAssembly 2.0 and relaxed SIMD of 3.0.
Toolchains emit both by default for many targets. Relaxed operators allow
an implementation-defined choice per operator, and the core specification
defines a deterministic profile that fixes each choice.

## Decision

`Value::V128` carries a little-endian `u128` through the operand stack,
locals, globals, select and the Rust embedding boundary. The decoder reads
the `0xFD` instructions with their memory, lane, shuffle and constant
immediates and rejects reserved codes as malformed. The validator checks
lane indices, shuffle indices below 32 and alignment no larger than the
natural one, and accepts `v128.const` in constant expressions.

The interpreter computes each lane with the scalar rules, including
canonical NaN results, signed-zero ordering for `min`/`max`, and operand
selection for `pmin`/`pmax`. Relaxed operators always take the
deterministic profile's first choice: unfused multiply-add, saturating
truncation, swizzle semantics, full-mask lane select, signed dot products
and the scalar `min`/`max`. Results are therefore identical on every host.

JavaScript calls and globals that carry `v128` throw TypeError, as the JS
API requires. Machine SIMD acceleration is part of `wasm.accelerate`.

## Alternatives considered

Taking the host's hardware choice for relaxed operators would make results
depend on the platform and break cross-platform reproducibility tests.
A separate vector stack would avoid widening scalar slots, but would need
its own locals, globals and frames.

## Consequences and revisit trigger

Operand slots grow from 16 to 32 bytes. Revisit with the accelerated tier,
which can choose faster relaxed results only behind an explicit embedder
option.

## Validation

`crates/rustic-wasm/tests/simd.rs` covers integer, float, lane, memory,
relaxed and validation behavior. The pinned core suite's `simd` directory
is the conformance follow-up once the suite gate runs.

[Fixed-width SIMD overview](https://github.com/WebAssembly/spec/blob/main/proposals/simd/SIMD.md),
[relaxed SIMD overview](https://github.com/WebAssembly/spec/blob/main/proposals/relaxed-simd/Overview.md)
