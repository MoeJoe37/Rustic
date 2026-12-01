# ADR 0099 — WebAssembly exceptions within one invocation

Date: 2026-11-29
Status: Accepted for M9; tags and the host boundary extended by [ADR 0103](0103-wasm-exceptions-at-the-host-boundary.md)

## Context

WebAssembly 3.0 exception handling adds tags, `throw`, `throw_ref`,
`try_table` and the `exnref` type. Exceptions can also cross into the
host, where the JavaScript API represents them as `WebAssembly.Exception`
objects with `WebAssembly.Tag` identities. Rustic has no such objects yet.

## Decision

The decoder reads `throw`, `throw_ref` and `try_table` with its four catch
forms. The legacy `try`/`catch`/`delegate` instructions stay unsupported.
Validation types each catch against its label outside the `try_table`
frame, treats `throw` and `throw_ref` as stack-polymorphic and checks tag
signatures. `exnref` may appear in locals, parameters, results and blocks,
but not in tables or globals.

An invocation keeps its thrown exceptions in an arena bounded by the value
limit, and `exnref` names an arena slot. A throw searches the control stack
from the innermost frame across the invocation's calls, takes the first
matching handler, unwinds the frames above it and branches to the handler's
label with the payload and, for the `_ref` forms, the reference. A
`throw_ref` of an existing reference reuses its slot, so the payload and
identity survive rethrowing. An exception without a handler ends the
invocation with `UncaughtException`.

Tags are module-local: tag imports are unsupported, and Window rejects
modules that export tags. Functions whose signatures contain `exnref`
cannot cross the host boundary.

## Alternatives considered

Reference-counted exception objects would let `exnref` live in tables and
globals, but would need host tracing before the JavaScript objects exist.
Unwinding through Rust panics or results per frame would lose the explicit
stack budget.

## Consequences and revisit trigger

Toolchain-generated code that uses exceptions inside one module runs.
Revisit with the Window `Tag` and `Exception` interfaces: give exceptions
host identity, allow tag imports and exports, and translate exceptions at
host calls in both directions (tracked as TD-234).

## Validation

`crates/rustic-wasm/tests/exceptions.rs` covers payload and reference
catches, unwinding across calls, rethrow, null references, handler order,
uncaught exceptions and validation errors.

[Exception handling overview](https://github.com/WebAssembly/spec/blob/main/proposals/exception-handling/Exceptions.md)
