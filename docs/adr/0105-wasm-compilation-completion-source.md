# ADR 0105 — WebAssembly helper completion through a host signal

Date: 2026-11-29
Status: Accepted for M9 (amends [ADR 0101](0101-wasm-helper-thread-compilation.md))

## Context

ADR 0101 compiled bytes on a helper thread and settled the promise from a
zero-delay Window task that joined the helper, so the agent could still
wait for a slow helper inside that task. Streaming compilation pulled
response chunks and decoded them on the agent in a promise reaction
(TD-200).

## Decision

A host opts in with `ScriptedDocument::set_compilation_signal`, giving the
page a process-wide `rustic_net::Signal`. A helper bumps the signal when it
finishes. `poll_host_sources` polls the page's helpers and queues one
native task, on the same host task path as WebSocket events, for each
helper that has finished; that task joins it without waiting and settles
the promise. `has_pending_compilations` tells the event loop to wait on the
signal, and the CLI loader waits in short slices so a renderer whose
WebSockets wake the broker still sees its helpers finish. Without a
signal, compilation stays on the agent as before.

`ScriptBodyReader::detach` hands the rest of a response body to a `Send`
reader. When it succeeds, `compileStreaming()` and
`instantiateStreaming()` read, decode and validate the body on a helper.
The agent keeps the original reader until the task runs, so the host's
in-flight body count still covers it, reserves the largest admitted
input's decoder scratch against the JavaScript heap, and pays for the
decoding work when it collects the module. MIME, status, CSP and option
checks still run on the agent before the helper starts. The direct network
session's response reader detaches; the brokered renderer's reader does
not, because it reads over the renderer's IPC link, so that mode still
reads and decodes streamed bodies on the agent.

## Alternatives considered

Polling the helper from repeated timers spends the page's timer turns.
A channel per page would need its own wait in every host; one signal per
process lets the existing WebSocket wait serve both.

## Consequences and revisit trigger

Byte compilation and single-process streaming no longer run decoding on
the agent or wait for a helper in a task. Brokered renderers keep agent
reads for streamed bodies (TD-200). Revisit when the broker streams body
chunks into the renderer without a request per chunk.

## Validation

`crates/rustic-engine/tests/wasm_compile.rs` drives helper settlement
through the signal and `poll_host_sources`.
`wasm_streaming_decodes_partial_network_bodies_in_both_renderer_modes` in
`crates/rustic-cli/tests/network.rs` runs streaming compilation in both
renderer modes, including rejection from a partial body.
