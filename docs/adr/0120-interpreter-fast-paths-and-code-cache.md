# ADR 0120 — Interpreter fast paths and the script code cache

Date: 2026-12-04
Status: Accepted for M12

## Context

M12 asks for the interpreter speed that platforms without a JIT rely on
(PERF-02, `perf.interpreter`) and for cheaper startup through caching
(PERF-12, `perf.startup`) ([ROADMAP.md](../ROADMAP.md)). The first attempt
(commit 5ef3cdb9) added a quickened VM and a startup snapshot that ran on
their own toy instruction set; nothing in `vm/interp.rs` or in script
loading used them. Fast paths only count if the engine's own bytecode
runs them, and they must never change what a program observes (Test262
gates, JS-09 corpus).

## Decision

1. **Fast paths live in the real bytecode.** `FunctionCode::ops` are
   `Cell<Op>` so the interpreter can rewrite an op in place:
   - *Quickening.* A generic `Binary`, `BinaryInt`, `JumpUnless`,
     `JumpUnlessInt` or `Unary` `++`/`--` that has just run on Numbers is
     replaced by a Number-specialized op (`AddNum`, `JumpUnlessLtNum`,
     `IncNum`, ...). The quickened op checks its guard on every run; on a
     miss it writes the generic op back and runs it (deoptimization). A
     code object stops quickening after `MAX_DEOPTS` (64) fallbacks.
   - *Superinstructions.* After compiling a function the compiler fuses
     `Move+GetNamed`, `Move+Move`, `Binary+Move`, `Int+Move`, `Const+Move`
     and `Inc+Loop` into the first op of the pair and leaves the second in
     place, so jump targets, handler ranges and debug points keep their
     indices.
   - *Property inline caches.* A `NamedSite` keeps its inline shape entry
     and, once a second shape is seen, up to three more (allocated and
     charged to the heap lazily), all keyed on `runtime/shape.rs` shapes.
   - *Call inline caches.* A `Call` with the compiler's usual register
     layout becomes `CallIc` with a per-site cache of the callee's code,
     environment and realm (or native behaviour), trusted only within the
     collection epoch it was written in.
   `Agent::set_fast_paths(false)` turns all of them off; the differential
   tests run the same programs both ways.
2. **A bounded, partitioned code cache for classic scripts.**
   `vm/code_cache.rs` keeps compiled scripts as heap-independent templates
   (ops in their generic form, constants as code units, numbers and BigInt
   digits, nested function templates). A key is the partition string, a
   hash of `ENGINE_CODE_VERSION` and the UTF-16 source, and the fast-path
   setting; the entry keeps the exact source and a hit compares it unit for
   unit, so the hash only picks the bucket and needs no cryptographic
   strength (bytes charged include the stored source). `Agent::evaluate_source` instantiates a hit instead
   of parsing and compiling; instantiation allocates fresh code, inline
   caches and template sites, exactly what compiling makes. Bounds: entry
   count, total bytes and bytes per entry, least recently used first out;
   sources shorter than 64 code units are not cached; nothing is written to
   disk.
3. **The embedder owns the cache and the partition.**
   `rustic_engine::Engine::set_code_cache` shares one cache with every
   scripted `http(s)` document the engine admits, partitioned by document
   origin, so no origin reads another's entries or learns from a hit's
   timing that another origin loaded a script. Opaque origins are not
   cached. Each profile and each private session needs its own cache.
4. **No startup snapshot yet.** The toy `StartupSnapshot` and
   `BytecodeCache` are removed; realm creation is measured
   (`examples/startup_bench.rs`) and a real heap snapshot is TD-267.

## Consequences

- Test262 pass lists are unchanged (exact-match gates); the JS-09 corpus
  and a dedicated corpus give identical results with fast paths on and
  off, and with a cache hit and a fresh compile.
- The heap report grows by 8 bytes per function and about 1.3 bytes per
  instruction (call-cache entries, the polymorphic-entry pointer).
- Any change to `Op` or to the compiler's output must bump
  `ENGINE_CODE_VERSION`.
- Shortcuts: TD-264 (narrow quickening, no megamorphic cache, call caches
  emptied by collection), TD-265 (classic scripts only), TD-266 (in-memory,
  origin-keyed, not attached by the CLI's one-document renderers), TD-267
  (no realm snapshot).
