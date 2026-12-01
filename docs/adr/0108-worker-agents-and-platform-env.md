# ADR 0108 — Worker agents, cross-agent messaging and `blob:` URL resolution

Date: 2026-12-01
Status: Accepted for M9

## Context

M5–M8 executed all author JavaScript inside a single document-owned `Agent`
(`ADR 0002`, `ADR 0021`, `ADR 0032`). Two deliberate M9 technical-debt items
deferred cross-agent infrastructure until workers landed:

- **TD-255**: `MessagePort` cores (`page/messaging.rs`) were agent-independent,
  but delivery scheduled tasks only inside one page's event loop, a port waiting
  for a transferred peer could be collected before the peer arrived, and
  `BroadcastChannel` reached only channels in the same page.
- **TD-260**: `blob:` URLs were resolved at fetch-start time inside `fetch()`
  only; URL records did not bind the store entry at parse time, subresource and
  worker loaders could not load `blob:` URLs, and `Range` requests were ignored.

M9 (`storage.workers`) introduces `Worker` (`DedicatedWorkerGlobalScope`),
`SharedWorker` (`SharedWorkerGlobalScope`), cross-agent `MessageChannel` /
`BroadcastChannel` delivery, transferable streams/buffers/ports, and `blob:`
URL loading across documents and workers while preserving `#![forbid(unsafe_code)]`,
bounded memory/CPU execution, and `StorageKey` partitioning (`ADR 0107`).

## Decision

1. **Isolated per-worker `Agent` instances with bounded budgets:**
   - Each dedicated `Worker` and `SharedWorker` runs in its own `rustic_js::Agent`
     with a dedicated global scope (`DedicatedWorkerGlobalScope` or
     `SharedWorkerGlobalScope`), event loop, timer queue, and microtask queue.
     Workers have no DOM tree reference and cannot touch any document's
     `PageTree`.
   - Every worker is admitted under explicit, checked budgets:
     - **Count and nesting**: bounded active workers per document/origin and
       bounded nested-worker depth; exceeding either fails synchronously or via
       an `error` event without mutating existing workers.
     - **Heap, step, and job limits**: each worker `Agent` enforces its own
       `heap_bytes`, `steps_per_turn`, and `jobs_per_checkpoint` budgets
       (mirroring `TaskLimits` in `rustic-engine`). Exhausting a worker's
       budget terminates only that worker and delivers an error notification to
       its owner without taking down the document.
     - **Coordinated cancellation**: each worker derives a child
       `CancellationToken` from its owning scope so `worker.terminate()`,
       `self.close()`, or document teardown halts execution at the next VM safe
       point and releases all worker heap and queue resources.
   - Worker globals expose the standard worker platform environment (`self`,
     `WorkerLocation`, `WorkerNavigator`, `performance`, `console`, timers,
     `fetch`, `WebSocket`, `URL`/`URLSearchParams`, `TextEncoder`/`TextDecoder`,
     `structuredClone`, `MessageChannel`/`MessagePort`, `BroadcastChannel`,
     `Blob`/`File`/`FileReaderSync`, `IndexedDB`, `Cache`, `WebAssembly`,
     `importScripts` for classic workers, and module evaluation for
     `type: "module"` workers).

2. **Cross-agent structured clone, transferables and `BroadcastChannel` (pays TD-255):**
   - `MessagePort` cores are owned by an agent-cluster router rather than a
     single document's event loop. Posting to a port serializes the payload
     (under bounded depth, node-count, and byte limits, preserving cycles) and
     validates the entire transfer list atomically before detaching or
     transferring any object:
     - `ArrayBuffer`: detached in the sender and adopted by the receiver without
       copying the backing buffer.
     - `MessagePort`: disentangled from the sender's wrapper, queued in-flight
       with its core kept alive, and re-entangled in the target agent.
     - `ReadableStream` / `WritableStream` / `TransformStream`: transferred by
       pairing internal bounded chunk/backpressure channels over a hidden
       `MessagePort` pair.
   - A `MessagePort` wrapper with an active `onmessage` handler or `"message"`
     listener is held as a host root for as long as its entangled peer core is
     live (including while the peer is in flight), preventing premature GC.
   - `BroadcastChannel` registries are keyed by `(StorageKey, channel_name)`
     across all documents and workers in the same storage partition, excluding
     the posting channel itself and never crossing top-level-site partitions.

3. **`SharedWorker` identity, fan-out and lifecycle:**
   - `SharedWorker` instances are keyed in the host registry by
     `(StorageKey, normalized_script_url, name, worker_type, credentials)`.
     Matching `new SharedWorker(...)` calls from any document or worker in the
     same partition attach to the existing worker and enqueue a `connect`
     `MessageEvent` whose `ports` array contains the worker's end of a fresh
     `MessageChannel`.
   - Cross-site iframes carry a distinct `StorageKey` (origin + top-level site)
     and therefore never share a `SharedWorker` with top-level documents of the
     same origin.
   - A `SharedWorker` stays live while at least one connected client remains
     active and shuts down cleanly once all clients disconnect or `self.close()`
     is invoked.

4. **Partitioned `blob:` URL store and parse-time entry binding (pays TD-260):**
   - The `blob:` URL store is keyed by `StorageKey` and shared by a document and
     its same-partition dedicated and shared workers. Creating a `blob:` URL via
     `URL.createObjectURL(blob)` charges its immutable backing bytes to the
     partition's blob store budget; `URL.revokeObjectURL(url)` removes the
     lookup entry while keeping already-bound snapshots alive.
   - URL records constructed by the bindings bind the resolved `Blob` entry at
     URL-parse / `Request`-construction time (per File API §8.2 and Fetch), so
     revoking a `blob:` URL after constructing a `Request` or starting a worker
     load does not invalidate that bound reference.
   - `blob:` fetches are answered directly from the partition's in-memory store
     (supporting `GET`, `HEAD`, `Content-Type`, and single-range `Range`
     requests returning `206 Partial Content` or `416 Range Not Satisfiable`)
     for `fetch()`, `Worker`/`SharedWorker` script loads, `importScripts()`,
     and document subresources without crossing into the unprivileged network
     process.

## Alternatives considered

- **Running workers inside the document's `Agent` as separate realms**: avoids
  cross-agent serialization overhead, but violates HTML's agent-isolation model,
  allows a runaway worker to exhaust the page's heap or block rendering turns,
  and breaks `Atomics.wait` / synchronous `FileReaderSync` semantics.
- **Routing `blob:` URLs through the network process (`rustic __network`)**:
  unnecessarily copies in-memory blobs over IPC to a process that has no
  authority over document storage partitions and violates least privilege
  (`ADR 0061`).
- **Keying `SharedWorker` and `BroadcastChannel` by origin alone**: leaks
  cross-site tracking state across third-party iframes, contradicting Rustic's
  `StorageKey` partitioning (`ADR 0054`, `ADR 0107`).

## Consequences

- Pays **TD-255** (cross-agent messaging, in-flight port rooting, partitioned
  `BroadcastChannel`) and **TD-260** (parse-time `blob:` entry binding, worker
  and subresource `blob:` resolution, `Range` support).
- Preserves `#![forbid(unsafe_code)]`, bounded memory/step accounting, and
  deterministic cancellation across all worker types.
- Dedicated and shared workers currently run under the renderer/host's
  brokered storage and network grants; moving `SharedWorker` across multiple
  OS renderer processes in a split-process site cluster requires forwarding
  `MessagePort` frames over the broker IPC channel (`ADR 0056`).

## Validation

- Worker lifecycle, budget exhaustion (heap, steps, nesting, count), and
  cancellation tests for `Worker` and `SharedWorker`.
- Cross-agent `MessageChannel` / `MessagePort` transfer, GC-rooting while
  in-flight, `ArrayBuffer` detachment, transferable streams, and partitioned
  `BroadcastChannel` tests.
- `blob:` URL parse-time binding (revoke after `new Request(blobUrl)`),
  `Range` requests, worker script loading (`new Worker(blobUrl)`), and
  cross-site partition isolation tests.

## Revisit trigger

Revisit when routing `SharedWorker` or `MessagePort` channels across separate
sandboxed OS renderer processes over `rustic-ipc`, when adding `SharedArrayBuffer`
cross-thread worker execution under COOP/COEP (`ADR 0057`, `ADR 0096`), or when
exposing `OffscreenCanvas` worker rendering.
