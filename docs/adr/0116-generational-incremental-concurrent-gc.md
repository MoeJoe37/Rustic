# ADR 0116 — Generational, incremental and concurrent GC

Date: 2026-12-04
Status: Accepted for M12 (`perf.gc`, PERF-05); revisits [ADR 0016](0016-js-garbage-collection.md)

## Context

ADR 0016 chose a nonmoving stop-the-world mark/sweep over typed arenas
indexed by `u32`, with side mark bits, and deferred generational and
incremental collection until measurements asked for them. JS-09 measured
the longest pause at about 0.17 ms per MiB of live heap, over the 5 ms
budget of [PERFORMANCE.md](../PERFORMANCE.md#javascript-runtime) above
roughly 30 MiB live (TD-95). The `perf.gc` baseline
(`examples/gc_bench.rs`, recorded in PERFORMANCE.md) confirms it: every
collection is full, so a program with a large old heap pays for all of it
on every collection, however little it allocates that survives.

Constraints carried over: safe Rust only (`unsafe_code = forbid`), no
moving (handles are indices that Rust code holds across calls), no stack
scanning (collection happens only at safe points with explicit
`Roots`), and the DOM shares one marking phase with the JS heap through
`HostTracer` (ADR 0016, ADR 0026).

## Decision

**The barrier lives in the arena.** `Arena<T>` (`runtime/arena.rs`) is the
only owner of heap cells, and `Arena::get_mut` is the only way to change
one. It runs the write barrier before handing out `&mut T`. Every writer
(interpreter, built-ins, weak collections, host bindings, the Wasm JS API)
already goes through it, so the barrier is complete by construction rather
than by auditing call sites. The barrier is *cell-granular*: it records the
index of the cell that changes, and the collector rescans the whole cell.
Safe Rust cannot watch the fields of a `&mut Object` once it is handed out,
so a slot-precise barrier would need every store API rewritten; the coarse
one costs a branch and, on the first store to a cell, one bit and one push.
The two places that store through a `Cell` inside a heap cell note the
barrier themselves: a tagged template's object (`Heap::set_template_object`)
and traced host state behind an `Rc` (`Internal::HostState` with a trace
function), whose objects are kept in `Heap::traced_states`, always
remembered and rescanned at the end of a major cycle. Inline-cache entries
are plain integers and add no edges.

What the barrier records depends on the arena's `Track`:

- `Off` (reference collector, or an execution host attached): nothing.
- `Generational`: in the nursery arenas (strings, BigInts, objects,
  environments, closures) a new cell is *young*; elsewhere (symbols,
  compiled code) a new cell is logged at birth. A store into an old cell
  logs it: the log is the remembered set.
- `Marking` (an incremental major cycle is marking): every new or changed
  cell is logged; each slice *shades* the logged cells (marks them and
  queues them for rescan). This is an incremental-update barrier at cell
  granularity: a black cell that changes turns gray again.

**Generations.** The nursery is logical: cells carry a "young" bit in a
side bit set, not a separate space, because cells cannot move. A minor
collection marks from the roots and the remembered set, traces young cells
only (an edge to an old cell stops the trace), clears weak references,
weak-map entries and registry cells whose young targets died, frees young
cells it did not reach and promotes every survivor (tenuring on the first
survival). After it no cell is young and the remembered set is empty.
Atoms, symbols, shapes and compiled code are never young: the atom table
and shapes name them from outside the traced graph. Minor collections run
every 2 MiB of allocation.

**Incremental major cycles.** When the bytes that survive a minor collection
reach the trigger of ADR 0016 (twice the live footprint), a cycle starts:
a minor collection empties the nursery, the roots are scanned and the
barrier switches to `Marking`. Each later safe point (every 256 KiB of
allocation, or an idle callback through `Agent::collect_idle`) runs a slice
that shades the log and traces at least 40,000 values, more if the program
allocated faster than that. Allocation during marking is born logged and
therefore survives the cycle (floating garbage, freed by the next one).
When the worklist runs dry the next step is the *atomic finish*: rescan the
roots (registers and frames are not barriered), shade the last log, rescan
traced host state, run the ephemeron fixpoint, fix up weak references and
recount table iterators. The finish frees symbols, code and shapes and
rebuilds the atom table at once (they are small); the nursery arenas are
swept lazily, 32,768 cells per step, and their free lists are rebuilt as
the sweep passes, so allocation never reuses a slot the sweep has not
reached. A cell the sweep has not reached yet can be dead but is never
reachable, which the verifier checks.

**Concurrency.** Marking cannot run on another thread in this design: the
heap holds `Rc`s and other non-`Send` state, and in safe Rust the mutator
cannot share its arenas with a thread while it changes them. What is
concurrent is the release of memory: a sweep moves what dead cells own
(object slot and element vectors, string storage, BigInt digits — all
`Send`) into a batch and hands it to one process-wide sweeper thread over a
bounded channel; the thread returns it to the allocator while script runs.
Small batches, a full queue or a platform without threads fall back to
freeing inline. Concurrent marking over a snapshot is TD-272.

**Scheduling and pressure.** A step is due every 2 MiB of allocation when
idle, every 256 KiB while marking and every 128 KiB while sweeping. When
the heap is over seven eighths of its limit, or the allocation since the
last step would exhaust it within two more steps, the full collector runs
instead: increments are for pauses, not for running out of memory.

**The reference collector stays.** `Agent::collect_garbage` is always the
full stop-the-world collector of ADR 0016; it abandons a cycle in progress
and redoes its work. `GcMode::Reference` runs it at every safe point,
`$262.gc()` and host requests use it, and an attached execution host
(`rustic-bindings` pages) keeps its joint DOM/JS collector, which is full
and stop-the-world, with generations off (TD-271).

**Verification.** `Agent::verify_heap` (`gc/verify.rs`) checks arena
structure (live counts, free and young lists, logs), that no root or edge
names a dead cell, remembered-set completeness (an old unlogged cell names
no young cell, weak edges included) and the tri-color invariant while
marking (a black cell — marked, not queued, not logged — names no white
cell). `Heap::set_gc_verify` runs it after every collector step;
`Heap::set_gc_stress` with the generational mode runs a minor collection or
an incremental step with tiny budgets at every safe point.

## Alternatives

- *Slot-precise or card-marking barrier*: rescans less for a large array
  stored into once, but needs every store path to name the slot it
  changes; recorded as TD-270 with the cell-granular barrier as the
  correct fallback.
- *A copying nursery*: better locality and bump allocation, but moving
  needs every handle held by Rust code to be updated, which safe Rust
  cannot do without an indirection on every access (ADR 0016).
- *Snapshot-at-the-beginning (Yuasa) barrier*: needs the old value of every
  overwritten slot, which the coarse barrier does not see; the
  incremental-update barrier needs only the changed cell, and the atomic
  finish rescans the roots.
- *Concurrent marking with locks or atomics on every cell*: would put a
  synchronization cost on every store and is not possible with `Rc` in
  cells; see TD-272.
- *Aging (survive N minors before promotion)*: keeps more medium-lived
  garbage out of the old generation, but needs per-cell ages; promotion on
  first survival is simplest and the measurements below do not ask for
  more yet (TD-274).

## Consequences

Pause length now follows the nursery (minor collections), the slice budget
(marking) and the roots plus logs (the finish), not the whole live heap,
for agents that collect at their own safe points. Old-to-young stores pay
one bit and one push the first time per cell; every other store pays one
predictable branch. Collections are no longer exact at every step: between
major cycles the budget counts promoted garbage until the next cycle frees
it, and a full collection (or `$262.gc()`) is still exact. Inline caches
restart on every minor collection, finish and freeing sweep step, because
object indices are reused.

Gaps are recorded as TD-270 to TD-275 in [TECH_DEBT.md](../TECH_DEBT.md):
the cell-granular barrier (TD-270), browser pages that keep the full joint
collector (TD-271), no concurrent marking (TD-272), no nursery while a
cycle marks or sweeps (TD-273), promotion on first survival (TD-274) and an
atomic finish whose cost follows the roots and weak maps (TD-275).

## Validation and revisit trigger

`tests/gc_generational.rs` runs programs (cycles, deep lists, barrier-heavy
mutation, closures, weak maps, ephemeron chains, weak refs, Map and Set
iterators, ropes and template objects, generators, symbols, proxies,
BigInts, typed arrays, dictionary and sparse objects) under the reference
collector and under generational stress with the verifier after every
step, and requires identical results; it tests promotion, the remembered
set, weak targets in minor collections, incremental cycles with mutation
between slices, a full collection in the middle of a cycle and a switch of
mode during a lazy sweep. Unit tests show the verifier rejecting a store
that skips the barrier and a black-to-white edge. The rest of the
`rustic-js` suite, which now runs the generational mode by default
(including its stress-mode tests), and the Test262 gates must not change.
`examples/gc_bench.rs` measures pauses per collector. Revisit when a page
workload shows long joint DOM collections (TD-271), when slices miss the
pause budget because single cells are huge (TD-270), or when the finish
pause exceeds the budget on real pages (TD-275).
