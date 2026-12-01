# ADR 0101 — WebAssembly byte compilation on a helper thread

Date: 2026-11-29
Status: Accepted for Window in M9

## Context

[ADR 0080](0080-window-wasm-module-compilation.md) compiled
`WebAssembly.compile()` and `instantiate()` input in a promise job. That
job runs at the next microtask checkpoint, so decoding and validating a
large module stalls the agent. Script cannot run, and neither can other
tasks, until the module is checked. TD-200 tracked moving that work off
the agent.

## Decision

When the Window has an event loop, byte compilation runs on a helper
thread. The agent snapshots the bytes, checks CSP, charges the work and
reserves the helper's scratch as the footprint of a private task object.
It then starts a thread named `rustic-wasm-compile`. The thread owns the
bytes, options and the page's cancellation token, decodes and validates the
module, and returns the bytes with plain metadata or a failure.

A zero-delay Window timer task collects the result. The helper has been
working since the compile call, while the rest of the script and its
microtasks ran; the task waits for whatever remains, builds the
`WebAssembly.Module` wrapper and settles the promise from the event loop,
never inside the microtask checkpoint that started the compile. Each
compile uses exactly one task turn, so pages stay within the loader's
timer-turn limit.

At most four helpers run at once in a process. A request beyond that, a
Window without an event loop, or a failed thread start keeps the ADR 0080
promise-job path. Cancelling the page stops the helper through the shared
token, and dropping the task detaches the thread, which then releases its
slot. Streaming compilation still pulls and decodes on the agent (ADR 0094).

## Alternatives considered

A worker pool shared by all pages would reuse threads, but it needs a
scheduler and fairness policy that the renderer does not have yet. A
helper per request is bounded by the slot count and is simple to cancel.
Waking the event loop from the thread would avoid waiting in the task,
but the document task queue has no cross-thread wake source. Re-queueing
the task until the helper finished let more tasks run in between, but it
spent one timer turn per poll and exhausted the loader's 256-turn limit on
pages with many compiles.

## Consequences and revisit trigger

Compiling a large module no longer blocks script on the agent. Results
still settle in task order on the agent, which keeps module wrappers and
promises single-threaded. The Linux renderer filter already allows thread
creation without new namespaces. Revisit when the event loop gains a
cross-thread completion source, when streaming compilation should leave the
agent, or when ahead-of-time code generation (`wasm.accelerate`) needs a
compile pool.

## Validation

`crates/rustic-engine/tests/wasm_compile.rs` shows that valid, invalid and
`instantiate()` byte inputs settle only from later tasks, after script and
its microtasks have run. It also checks that the input is snapshotted
before the helper starts. The Window WPT `wasm/jsapi` files exercise the
same path through the automate driver.

[WebAssembly JS API, asynchronously compile a WebAssembly module](https://webassembly.github.io/spec/js-api/#asynchronously-compile-a-webassembly-module)
