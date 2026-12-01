# ADR 0103 — WebAssembly exceptions at the host boundary

Date: 2026-11-29
Status: Accepted for M9 (extends [ADR 0099](0099-wasm-exceptions-in-one-invocation.md))

## Context

ADR 0099 kept tags local to their module and ended an invocation with
`UncaughtException` when nothing caught a throw. The WebAssembly JS API
needs tag identity across instances, `WebAssembly.Tag`,
`WebAssembly.Exception` and `WebAssembly.JSTag`, and exceptions that pass
through import calls in both directions.

## Decision

Each tag is an `ExceptionTag`, a reference-counted identity with its
parameter types. An instance allocates a fresh identity for every tag it
defines, and imports tags in their own index space through
`InstanceImports::tags`, which must match the declared types exactly.
Handlers match by identity, so two tags with the same type stay distinct.

An exception that no handler catches leaves its tag, payload and origin as
a `ThrownException` in the instance; the host takes it with
`Instance::take_exception`. A host raises an exception into the
invocation that called it with `Instance::raise` and then returns
`HostTrap`; the interpreter throws it at the call site. A raised payload
must match its tag and cannot contain an `exnref`, whose slot belongs to
another invocation. The origin is the host's identity for the exception;
it is traced while the exception is in the invocation's arena and comes
back unchanged when the exception leaves.

Window adds `WebAssembly.Tag`, `WebAssembly.Exception` (with `is`,
`getArg` and `traceStack`) and `WebAssembly.JSTag`, and links and exports
tags. A JavaScript throw from an import becomes a raised exception: a
`WebAssembly.Exception` keeps its tag and payload, and any other value
travels under `JSTag` with the value as its `externref` payload. The thrown
value is the origin, so an exception that leaves Wasm again is the same
JavaScript value. An exception thrown in Wasm leaves as a new
`WebAssembly.Exception`, or as its payload when the tag is `JSTag`. Traps,
cancellation and resource failures are not exceptions and cannot be caught.

## Alternatives considered

Carrying the exception inside `HostTrap` and `ExecutionError` would make
both types non-`Copy` and change every embedding. A per-instance pending
slot keeps the existing types, and only the embedder that raises or takes
an exception touches it. Matching tags by type would merge unrelated
tags and break the JS API's identity rules.

## Consequences and revisit trigger

Toolchain output that throws across JavaScript, such as C++ exceptions
through JS frames, links and runs in Window. `exnref` still cannot be
stored in tables or globals or passed across the boundary, the legacy
`try`/`catch`/`delegate` instructions stay unsupported, and the `stack`
of a traced exception is empty (TD-234). Revisit with garbage-collected
references, which give exceptions a heap identity.

## Validation

`crates/rustic-wasm/tests/exceptions.rs` covers tag identity, import type
checks, raised and uncaught exceptions, origins kept through `throw_ref`,
bad payloads and plain host traps. `crates/rustic-bindings/tests/page.rs`
(`wasm_exceptions_cross_javascript_with_tags_identity_and_js_tag`) covers
the Window interfaces, catching JavaScript exceptions, identity on rethrow,
`JSTag`, exceptions crossing two instances and tag link errors.

[WebAssembly JS API, exceptions](https://webassembly.github.io/spec/js-api/#exceptions)
