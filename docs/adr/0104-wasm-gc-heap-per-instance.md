# ADR 0104 — WebAssembly GC heap per instance

Date: 2026-11-29
Status: Accepted for M9 (extends [ADR 0103](0103-wasm-exceptions-at-the-host-boundary.md))

## Context

The GC proposal adds recursion groups, declared subtypes, struct and array
types, `i31ref`, the `any`, `eq`, `struct`, `array` and `none` heap types,
casts and conversions between `externref` and `anyref`. Toolchains for
managed languages (Kotlin, Dart, OCaml, Java) emit it. Rustic's interpreter
keeps every value in a `Copy` slot, and the embedder traces host identities
through instance roots.

## Decision

Types are compared iso-recursively. `TypeTable` gives each defined type
the index of the first type at the same position of an equivalent
recursion group, with references inside the group encoded relative to the
group. Validation checks that a supertype is earlier, not final and
structurally compatible, and uses the table for every match.

Each instance owns one GC heap: an arena of objects, each a type index and
its field or element values. Packed `i8` and `i16` fields keep their low
bits in an `i32` slot. A reference to an object is a `GcObject` holding the
heap's identity and the object's slot; heap identities are never reused,
so an object from another heap is opaque: it matches only `any` and `eq`
and traps as a cast failure anywhere it would be read. `i31ref` is
unboxed. `any.convert_extern` wraps a host value in the `any` hierarchy
and `extern.convert_any` wraps a GC value as `externref`; converting back
unwraps either, so host identities survive the round trip.

The heap is never collected while the instance lives. Each object costs
one slot plus one per field or element against `InstanceLimits::gc_slots`,
and allocation past it fails with `LimitExceeded`. Window reserves the
full slot budget against the JavaScript heap, as it does for memories and
tables, only for modules that declare struct or array types. Instance root
tracing visits host identities stored in objects.

GC references do not cross the host boundary: Window rejects exports with
`anyref`-hierarchy types at link time, and a GC value that reaches
JavaScript through `externref` throws a `TypeError`. Host tables answer
`None` for such entries.

## Alternatives considered

A collector inside rustic-wasm would need to find roots in the machine's
operand, local and exception stacks and in tables and globals of every
instance that could hold a reference; with references confined to one
instance, an arena gives the same results for programs whose live set fits
the budget, and the budget is accounted up front. Tracing objects through
the JavaScript collector would let them cross into JavaScript but couples
every slot read to the JS heap.

## Consequences and revisit trigger

GC modules validate and run, including constant-expression allocation in
globals, tables and element segments. Long-running programs that allocate
more than their budget trap even when most objects are dead, and GC values
cannot be passed to JavaScript (TD-254). Revisit when js.wasm needs GC
values in JavaScript, or when real content exhausts the budget.

## Validation

`crates/rustic-wasm/tests/gc.rs` runs structs, packed fields, arrays,
data and element initialization, copies, fills, `i31`, `ref.eq`, casts,
`br_on_cast`, conversions, constant allocation and the slot limit, and
checks validation of field types and mutability. The Window test
`wasm_gc_objects_run_inside_an_instance_and_stay_out_of_javascript` in
`crates/rustic-bindings/tests/page.rs` validates and runs a GC module and
checks that GC values stay out of JavaScript.
