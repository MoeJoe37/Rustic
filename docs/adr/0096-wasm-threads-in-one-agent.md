# ADR 0096 — WebAssembly threads in one agent

Date: 2026-11-29
Status: Accepted for M9

## Context

The threads proposal adds shared memory types, atomic accesses, fences and
`memory.atomic.wait`/`notify`. Rustic has no worker agents that can map a
Wasm memory yet, and the JavaScript runtime's SharedArrayBuffer also stays
in its agent. Waiting needs a policy for agents that cannot suspend, such
as a Window event loop, and for waits that no agent can ever wake.

## Decision

The decoder accepts shared memory limits and rejects shared tables. The
validator requires a maximum for every shared memory and the natural
alignment for every atomic access. The interpreter executes all threads
instructions on the allocating agent's memory. Accesses are sequentially
consistent because no other agent observes them. Bounds are checked before
alignment.

`notify` reports no woken waiters. A wait traps on an unshared memory and
returns "not-equal" when the loaded value differs. Otherwise a finite
timeout returns "timed-out" at once, because no notification can arrive
before it expires. An infinite timeout traps instead of blocking forever.
`ExecutionLimits::can_block` defaults to true. Window sets it to false, so
a matching wait traps, mirroring `Atomics.wait` on a Window agent.

Memory imports match sharing exactly. Window rejects modules that export a
shared memory and `WebAssembly.Memory({shared: true})` until it can expose
SharedArrayBuffer views over Wasm storage (TD-223).

## Alternatives considered

Sleeping for the timeout would stall the agent with no possible wake-up.
Atomic storage behind `Arc` would add a synchronization cost to every
access before any agent can share it. Accepting shared memory in Window
with ArrayBuffer views would detach buffers that must never detach.

## Consequences and revisit trigger

Modules compiled for threads run single-threaded with exact results.
Revisit when workers can receive memories: back shared memories with
mappable storage, park waiters per address and expose the Window API.

## Validation

`crates/rustic-wasm/tests/atomics.rs` covers every instruction group,
masking of narrow widths, trap order, wait results, can-block policy,
validation errors and import matching.

[Threads proposal overview](https://github.com/WebAssembly/threads/blob/main/proposals/threads/Overview.md)
