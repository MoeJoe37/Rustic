# ADR 0121 — Threading model for parallel style, layout and compositing

Date: 2026-12-04
Status: Accepted for M12 (PERF-06, PERF-07, PERF-08)

## Context

M12 asks for parallel style resolution, incremental and parallel layout, and
off-main-thread compositing with threaded scrolling
([ROADMAP.md](../ROADMAP.md) §15, PERF-06..08). The engine's document agents
own the DOM and serialize observable mutation
([ADR 0002](0002-ownership-and-execution.md)); the
[optimization order](../PERFORMANCE.md#optimization-order) requires a
reference path and differential tests before any parallel fast path, and
forbids putting live DOM or page JS behind locks.

## Decision

1. **Read-only fan-out on scoped threads.** Style (and any later parallel
   layout work) runs on `std::thread::scope` threads that borrow the
   document, the cascade and already-computed parent data immutably for the
   duration of one call. No `Arc<Mutex<_>>` around engine graphs, no global
   pool, no new dependency. Threads are spawned per whole-document pass and
   joined before the call returns, so callers keep the single-owner model.
2. **Sequential reconciliation.** Workers produce values; the calling thread
   merges them in document order and runs everything with side effects or
   order-dependent bookkeeping (animation controllers, `css.invalidation`
   records, diagnostics order). A worker result is only taken when the
   inputs it assumed (parent and root style) are the final ones.
3. **Reference path kept.** `rustic_style::StyleOptions::reference()` is the
   plain sequential cascade (no Bloom filter, no sharing, one thread);
   differential tests compare production output against it byte for byte.
4. **Fallbacks are sequential, not errors.** Below a size threshold, with
   shadow roots or `@container` rules, in scoped `querySelector` contexts and
   for incremental restyles the walk stays sequential; a thread that cannot
   be spawned has its share done on the calling thread; a worker panic is
   resumed on the caller.
5. **Bounded.** At most `MAX_STYLE_THREADS` (16) workers and at most
   `available_parallelism()`; share caches hold at most
   `DEFAULT_MAX_SHARED_STYLES` entries and 2^20 interned ancestor chains per
   walk.

## Alternatives

- A persistent work-stealing pool (rayon or an own pool): faster spawn, but a
  new dependency or a long-lived engine-global resource; revisit when
  profiles show spawn cost dominating (it is tens of microseconds per walk,
  against milliseconds of styling above the threshold).
- Fine-grained per-element tasks with atomics on shared style slots: more
  parallelism on narrow-and-deep trees, but shared mutable state across
  threads; rejected for now.

## Consequences

Whole-document style walks above 1,024 elements use every core (up to 16).
Results are identical to the sequential reference on the WPT and corpus
fixtures (`crates/rustic-style/tests/m12_parallel_style.rs`). Shared
`CustomProperties` storage is per thread rather than per walk, so equal
custom-property sets compare equal but may live in up to one allocation per
thread. Restyles after invalidation are sequential (TD-282).

## Revisit when

A profile shows incremental restyles or shadow-heavy pages dominating style
time, or a persistent pool is needed elsewhere (layout, raster).
