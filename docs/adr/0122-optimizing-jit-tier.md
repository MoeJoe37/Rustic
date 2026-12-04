# ADR 0122 — Optimizing JIT tier: feedback-driven speculation with exact-frame deoptimization

Date: 2026-12-04
Status: Accepted for M12 (PERF-04). Verified by differential tests in CI on
the native x86-64 and ARM64 runners (Linux, macOS, Windows).

## Context

PERF-04 ([ROADMAP.md §15](../ROADMAP.md#15-m12--performance-leadership))
asks for an optimizing tier above the baseline JIT of
[ADR 0117](0117-jit-code-memory-boundary.md): type feedback, speculation,
deoptimization and on-stack replacement. The baseline tier already
records, per op, whether its Number fast path or its hook path ran, and it
writes every register back to the frame copy after every op. Optimizing
compilers usually keep values in machine registers across many ops and
need deoptimization metadata (where each bytecode register lives at each
guard) to rebuild an interpreter frame when a guard fails. That metadata
is the classic source of subtle JIT bugs.

## Decision

1. **Same instruction set, second code generator.** The optimizing tier
   (`rustic-jit/src/opt.rs`) compiles the same `Insn` translation as the
   baseline tier through the same macro assembler, so it needs no new
   `unsafe`, no new assembler and no new engine hooks. Ops it does not
   specialize use the baseline templates with feedback recording off.
2. **Speculation from baseline feedback.** An arithmetic or comparison op
   whose baseline feedback is exactly "Number path only" is compiled for
   Numbers: guards check unproven operands, and the op has no hook path.
3. **A type analysis removes checks.** A forward dataflow analysis over
   the control-flow graph tracks Number and Boolean registers; proven
   operands get no type check, no ToBoolean hook and no TDZ check. Loop
   headers assume the types their bodies guard before writing (values
   carried around the loop), so those guards move to the loop's entry
   edges and run once per loop entry instead of on every iteration.
4. **Write-through frames make deoptimization exact and trivial.** The
   optimizing code, like the baseline code, stores every result to the
   frame copy at once (Numbers are additionally kept unboxed in spare
   floating-point registers within a block). A failed guard therefore
   only has to return the pc of the op or block it protects: the frame is
   already the interpreter's frame at that pc. The pc is written to scratch
   slot 1 so the engine can count deoptimizations.
5. **Invalidation and re-optimization.** After 8 deoptimizations the
   engine throws the optimized code away and runs the baseline code again,
   which records the feedback that broke the speculation; the function
   can be optimized again once hot (at most 3 times).
6. **On-stack replacement by entry stubs.** Every entry pc (function
   start, loop headers, the op after a call or an exit, handler targets)
   gets a stub that checks the types the code assumes there, so the
   interpreter moves a running frame into optimized code at a loop header.
7. **Off by default with the baseline tier** (TD-276): `RUSTIC_JIT=opt`
   or `JitConfig { tier: JitTier::Optimizing, .. }` turns both tiers on.

## Alternatives considered

- **A separate SSA IR with register allocation and materialized deopt
  frames.** Faster code (no write-through stores), but a large amount of
  deoptimization metadata whose bugs surface as wrong results. Kept as
  the next step once the write-through tier has a fuzz target and a
  Test262 run with the JIT on.
- **Speculating in the interpreter only (quickening, ADR 0120).** Already
  done; it cannot remove dispatch or type checks across ops.
- **Cranelift or LLVM as the back end.** Large dependencies with their own
  `unsafe` and executable memory, against ADR 0117's single boundary.

## Consequences

- Hot numeric loops run without per-op type checks or hook calls, and
  loop-invariant checks run once per loop entry.
- Calls still leave for the interpreter: no inlining (TD-296), and no
  property-access or call speculation beyond the baseline hooks (TD-297).
- The frame copy is written on every op, which caps the gain over
  baseline code on store-heavy loops.

## Validation

`rustic-jit` differential tests run optimized code against a reference
interpreter on random programs with both real baseline feedback and
deliberately wrong feedback (every guard may fail), check that loop guards
are hoisted, that a type change deoptimizes, and that the code assembles
for AArch64 and both x86-64 ABIs on any host. `rustic-js/tests/jit.rs`
runs the corpus and the JS-09 benchmarks with both tiers and compares
results with the interpreter, and checks on-stack replacement,
deoptimization with invalidation and re-optimization, and step budgets.

## Revisit trigger

Profiles where write-through stores or calls dominate optimized code, a
correctness bug traced to the analysis, or turning the JIT on by default.
