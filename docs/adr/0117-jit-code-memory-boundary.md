# ADR 0117 — JIT code memory boundary

Date: 2026-12-03
Status: Accepted for M12 (PERF-03/PERF-04). Verified on x86-64 Linux
natively and on aarch64 Linux under QEMU user mode on 2026-12-04; the
native macOS, Windows and Linux ARM64 runners in CI exercise the same tests.

## Context

PERF-03 and PERF-04 ([ROADMAP.md §15](../ROADMAP.md#15-m12--performance-leadership))
add baseline and optimizing JIT tiers to the JavaScript engine. A JIT needs
two things that safe Rust cannot express:

1. memory the processor may execute, which only the operating system can
   provide (`mmap`/`mprotect`, `VirtualAlloc`/`VirtualProtect`, Apple's
   `MAP_JIT`), plus instruction-cache maintenance on ARM64; and
2. a call from Rust into machine code that Rust did not compile.

The workspace sets `unsafe_code = "forbid"`. The existing exceptions
(ADR 0059, 0060, 0063, 0078) are narrow OS adapters. Executable memory is a
classic exploitation target: a writable-and-executable page turns any
memory-corruption bug into code injection, so the boundary must make W^X
structural rather than a convention, and must let locked-down processes and
platforms run without it.

## Decision

1. **One crate, `rustic-jit-mem`, holds the only `unsafe` code for
   executable memory.** Its manifest *denies* rather than forbids
   `unsafe_code`; the `os` module and the two operations in `lib.rs`
   (the entry call and the hook trampoline) allow it with a reason, and
   Clippy's `undocumented_unsafe_blocks` and `multiple_unsafe_ops_per_block`
   are on, so every block performs one operation and states why it is
   sound. The crate is under 700 lines including tests.
2. **API (safe):**
   - `ExecutableCode::new(code, entries, layout)` maps whole pages
     read-write, copies the code in, switches them to read-execute and
     flushes the instruction cache before returning. **No API makes
     mapped code writable again** and no page is ever writable and
     executable at once: code is immutable after construction; recompiling
     produces a new unit and the old one is unmapped on drop.
   - `ExecutableCode::call(entry, frame, scratch, ctx, hooks)` enters the
     code through one fixed signature,
     `extern "C" fn(frame: *mut u64, scratch: *mut u64, env, target) -> u64`.
     The entry index and both buffer lengths are checked against what the
     code was built for. `ctx: &mut C` and `hooks: &[fn(&mut C, u64, u64,
     u64) -> u64]` are reachable from machine code only through a generic
     trampoline; a panicking hook is caught (`catch_unwind`) and the panic
     resumes after the code has returned, so no unwinding ever crosses
     generated frames.
   - `availability()`, `native_target()` and `disable_for_process()`
     express the platform policy (point 5).
3. **The code contract.** Safe Rust cannot verify machine code, so the bytes
   handed to `new` are trusted. They come only from Rustic's own code
   generator, `rustic-jit`, which is safe Rust and is in the trusted base
   exactly as the interpreter is. The contract, stated in the crate root:
   generated code reads and writes only `frame[..frame_slots]`,
   `scratch[..scratch_slots]`, its own stack frame and two fields of the
   hook environment; calls nothing but the trampoline; restores
   callee-saved registers; and starts every indirect-branch target with an
   ARM64 BTI landing pad. The generator enforces the first rule
   structurally: every memory operand it emits is `frame + 8 * register`
   with the register bounded by the function's register count, or
   `scratch + 8 * slot` bounded by the scratch layout, and its unit tests
   check the emitted bytes against independently assembled encodings.
   Generated code never addresses heap objects: property reads, environment
   slots and globals go through typed hooks that use the interpreter's
   ordinary safe accessors.
4. **Per-OS implementation.**
   - Linux and Android: `mmap(PROT_READ|PROT_WRITE)`, copy, then
     `mprotect(PROT_READ|PROT_EXEC)`; on ARM64 `PROT_BTI` is requested first
     and the plain read-execute mapping is the fallback for kernels without
     BTI. ARM64 cache maintenance is the architected `dc cvau`/`ic ivau`
     sequence with the line sizes from `CTR_EL0`.
   - macOS x86-64: as Linux. macOS ARM64: a `MAP_JIT` mapping, written
     between `pthread_jit_write_protect_np(0)` and `(1)` on the compiling
     thread, then `sys_icache_invalidate`. Hardened-runtime builds need the
     `com.apple.security.cs.allow-jit` entitlement; release signing adds it
     with the JIT (TD-280).
   - Windows: `VirtualAlloc(PAGE_READWRITE)`, copy,
     `VirtualProtect(PAGE_EXECUTE_READ)`, `FlushInstructionCache`.
   - ARM64 code is generated with `bti c`/`bti j` landing pads and signs
     its saved link register with `paciasp`/`autiasp` (hint-space
     instructions, no-ops on cores without BTI or PAC).
5. **Policy.** The JIT exists for x86-64 and ARM64 on Linux, Android,
   macOS and Windows. Everything else is interpreter-only and the crate
   compiles there without any executable-memory code: iOS, iPadOS, tvOS
   and visionOS (no JIT without Apple's browser-engine entitlement, which
   Rustic does not have yet), 32-bit ARM and x86, RISC-V, s390x and other
   instruction sets. `disable_for_process()` turns the JIT off irrevocably
   for a process; an embedder or a renderer whose sandbox forbids
   executable mappings calls it before entering the sandbox. The engine
   tiers up only when its own switch is on (`RUSTIC_JIT`, see
   [JS.md](../JS.md#jit-tiers-m12)), and falls back to the interpreter
   whenever mapping fails.
6. **Sandboxes (M7).** None of Rustic's renderer confinements currently
   blocks executable memory: the Linux seccomp allowlist (ADR 0058) allows
   `mmap` and `mprotect` without argument filtering, the Windows
   AppContainer launcher (ADR 0060) sets no dynamic-code mitigation
   (Arbitrary Code Guard), and the macOS Seatbelt profile (ADR 0063) does
   not restrict `MAP_JIT` (code signing does, point 4). The JIT therefore
   runs inside sandboxed renderers. A future hardening that filters
   `PROT_EXEC` in seccomp or enables ACG must call `disable_for_process()`
   in the affected process type (TD-280 records the deliberate choice of
   not filtering `PROT_EXEC` yet).

## Dependencies

No package enters `Cargo.lock`. `libc` 0.2.191 (MIT OR Apache-2.0,
already locked through `getrandom`, `rustix` and others) is used on Unix
for `mmap`, `mprotect`, `munmap`, `sysconf`, `MAP_JIT` and
`pthread_jit_write_protect_np`, with default features off. `windows-sys`
0.61.2 (already reviewed for `rustic-sandbox`, ADR 0060) is used on
Windows with the `Win32_Foundation`, `Win32_System_Diagnostics_Debug`,
`Win32_System_Memory` and `Win32_System_Threading` feature modules.

## Alternatives considered

- **Generated code addressing the interpreter's value stack directly.**
  Faster entry, but it would need a raw pointer into a `Vec` the
  interpreter may reallocate, and `unsafe` reinterpretation of `[Value]`
  as `[u64]` inside `rustic-js`. Rejected: generated code works on a
  copy of the frame's registers (`frame`) and writes them back on every
  exit; the copy is small and keeps the boundary free of engine types.
- **A writable-executable mapping or dual mapping (one RW view, one RX
  view).** Rejected: RWX defeats W^X, and a dual mapping keeps a writable
  alias of executable code for its whole life.
- **An existing assembler or JIT crate (Cranelift, dynasm-rs, iced).**
  Rejected by scope (ADR 0001: the code generator is Rustic's own) and
  because each brings a large `unsafe` surface or a macro DSL.
- **No JIT.** The interpreter fast paths (PERF-02) remain the product on
  platforms without one; on desktop and Android the gap to the reference
  engines measured in [PERFORMANCE.md](../PERFORMANCE.md) needs native code.

## Consequences

- `rustic-js` depends on `rustic-jit` (safe Rust), which depends on this
  crate; nothing else does.
- A bug in the generator can now corrupt memory, unlike a bug in the
  interpreter. Mitigations: the code contract, encoder tests against
  `llvm-mc` encodings, differential testing of every tier against the
  interpreter, a deopt stress mode and a fuzz target
  (`rustic-fuzz`, `jit_differential`).
- The JIT is off by default until the native CI matrix and the fuzzer have
  run it for a release cycle (TD-276).

## Validation

`cargo test -p rustic-jit-mem` runs hand-assembled code for the host
(System V or Windows x64, or AArch64 with BTI and PAC hints), calls hooks,
catches a panicking hook, rejects bad entries and layouts, reads
`/proc/self/maps` on Linux to check the pages are `r-x` and unmapped on
drop, and checks in a separate process that `disable_for_process()` refuses
later mappings. The same tests ran under `qemu-aarch64` for
`aarch64-unknown-linux-musl`. Clippy is clean for x86-64 and ARM64 Linux,
macOS and Windows, iOS and RISC-V.

## Revisit when

Apple grants a browser-engine JIT entitlement to Rustic, a sandbox starts
filtering executable mappings, or a second producer of machine code (the
Wasm tiers, `wasm.accelerate`) needs the boundary.
