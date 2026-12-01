# ADR 0109 — Service Worker lifecycle, brokered FetchEvent interception and partition isolation

Date: 2026-12-01
Status: Accepted for M9

## Context

`ADR 0107` established `StorageKey`-partitioned on-disk persistence for Cache
API stores and Service Worker registrations in `rustic-storage`
(`sw/<hex16(sha256(storage_key))>/registrations`), and `ADR 0108` established
isolated per-worker `Agent` instances with bounded heap, step, and cancellation
budgets.

M9 (`storage.offline`) completes the Service Worker execution layer:
`navigator.serviceWorker` registration and updates, the 6-state worker
lifecycle (`install`, `activate`, `ExtendableEvent.waitUntil`,
`self.skipWaiting()`, `clients.claim()`), and `FetchEvent.respondWith` network
interception.

Because Rustic enforces Content Security Policy, mixed-content checks,
`NetworkPolicy` origin grants, and Rustic Block / extension content filtering
in the broker (`ADR 0061`, `ADR 0102`), Service Worker fetch interception is a
security-critical authority boundary: a Service Worker must never be able to
circumvent content filtering, CSP, mixed-content, or cross-site storage
partitioning.

## Decision

1. **Registration persistence and scope matching (building on `ADR 0107`):**
   - Service Worker registrations are stored per `StorageKey` (origin +
     top-level site) in `rustic-storage`'s `sw/<key_hash>/registrations` file
     and accounted against the profile's unified quota (`ADR 0107`).
   - Registration and controller matching require a secure context (`https:` or
     loopback `http://localhost` / `127.0.0.1` / `[::1]`) and a non-opaque
     tuple origin.
   - The worker script URL must be same-origin with the registering document
     and served with an accepted JavaScript MIME type. Requested scope URLs
     are normalized and bounded by the script's directory unless widened by a
     valid `Service-Worker-Allowed` response header.
   - Client-to-registration selection uses deterministic longest-prefix
     matching over normalized scope URLs within the client's `StorageKey`.

2. **Lifecycle state machine (`install`, `activate`, `waitUntil`, `skipWaiting`, `clients.claim`):**
   - Each `ServiceWorker` follows the W3C Service Workers 6-state machine:
     `parsed -> installing -> installed -> activating -> activated -> redundant`.
   - Each registration maintains three slots (`installing`, `waiting`,
     `active`). Only committed `waiting` and `active` state is persisted; an
     interrupted `installing` worker is discarded cleanly on restart.
   - `ExtendableEvent.waitUntil(promise)` records extend-lifetime promises
     under bounded count and turn/wall-clock limits:
     - **Install**: if the script fails to parse/evaluate, throws uncaught,
       exceeds its `Agent` step/heap budget (`ADR 0108`), or any `install`
       `waitUntil` promise rejects, the `installing` worker transitions to
       `redundant` and any existing `waiting` or `active` worker remains
       unchanged (failure atomicity).
     - **Waiting and `skipWaiting()`**: a newly `installed` worker waits while
       any client is controlled by an older `active` worker unless
       `self.skipWaiting()` was invoked, which promotes it immediately to
       `activating`.
     - **Activate and `clients.claim()`**: `activate` runs with its own
       `waitUntil` promises before promoting the worker to `activated`.
       Calling `clients.claim()` attaches uncontrolled same-scope,
       same-`StorageKey` window clients to the active worker and dispatches
       `controllerchange`.
   - Update checks perform byte-for-byte script comparison (honoring
     `updateViaCache`) before creating a new `installing` worker.
     `registration.unregister()` marks the registration for removal and
     deletes it once no controlled clients remain.

3. **Brokered `FetchEvent.respondWith` interception boundary:**
   - Every navigation and subresource fetch passes through a strict four-stage
     broker pipeline so a Service Worker can never bypass browser policy:
     1. **Pre-SW broker enforcement**: CSP (`connect-src`, `script-src`,
        `img-src`, etc.), mixed-content blocking, Rustic Block and extension
        `RequestInterceptor` rules (cancel wins, `ADR 0102`), and
        `NetworkPolicy` checks run *before* `FetchEvent` dispatch. Blocked
        requests never reach the Service Worker.
     2. **Controlled `FetchEvent` dispatch**: for allowed requests matching an
        active registration's scope and `StorageKey`, the broker dispatches a
        `FetchEvent` (carrying a cloned `Request`, `clientId`, and
        `resultingClientId`) to the active worker's isolated `Agent` under its
        step, heap, and timeout budgets.
     3. **`respondWith` validation and fallback**: if the worker synchronously
        calls `event.respondWith(promise)` during dispatch, the broker
        validates the settled `Response` (valid status/body, opaque-response
        CORS rules, redirect mode, and MIME/`nosniff` checks) before returning
        it to the client. If `respondWith` is not called, the request falls
        through to the broker's standard network fetch path. If `respondWith`
        rejects, returns a non-`Response`, times out, or the worker terminates,
        the request fails with a network error.
     4. **Worker-initiated fetches**: any `fetch()` performed inside the
        Service Worker re-enters the broker's full policy stack (Rustic Block,
        CSP, CORS, `NetworkPolicy`, and `rustic __network` transport) under
        the worker's origin and `StorageKey`.

4. **Partition isolation and `Clear-Site-Data`:**
   - Registrations, `CacheStorage` (`caches`), `IndexedDB`, and `Clients`
     queries are strictly partitioned by `StorageKey` (origin + top-level
     site). Third-party iframes cannot register, observe, or be intercepted by
     a top-level document's Service Worker for the same origin.
   - `Clear-Site-Data: "storage"` or `"*"` (as well as quota LRU eviction
     under `ADR 0107`) terminates active Service Workers for the affected
     `StorageKey`, transitions their workers to `redundant`, removes persisted
     registration and cache data atomically, and detaches controlled clients.
   - `ProfileKind::Private` profiles keep registrations strictly in memory and
     discard them when the private session ends.

## Alternatives considered

- **Running `FetchEvent` inside the renderer before broker policy checks**:
  would let a malicious or compromised Service Worker answer blocked tracker
  URLs or circumvent CSP/mixed-content before Rustic Block or broker policy
  sees the request, violating `ADR 0061` and `ADR 0102`.
- **Sharing Service Worker registrations across top-level sites by origin**:
  would allow cross-site tracking via `CacheStorage` or registration state in
  third-party iframes, contradicting `ADR 0054` and `ADR 0107`.
- **Persisting `installing` workers across restarts**: complicates crash
  recovery with half-installed state; discarding incomplete installs on
  restart matches browser behavior and preserves atomicity.

## Consequences

- Service Worker offline caching and fetch interception work end-to-end while
  preserving broker authority over content filtering, CSP, mixed-content, and
  storage partitioning.
- Reuses `rustic-storage`'s `RUSTICPF` v1 envelope and unified quota/eviction
  (`ADR 0107`) and per-worker `Agent` isolation (`ADR 0108`) with zero new
  external dependencies and `#![forbid(unsafe_code)]`.
- Background push (`PushManager`), periodic background sync, and navigation
  preload remain out of scope for M9 and are not exposed until specified.

## Validation

- `crates/rustic-storage/tests/cache_and_sw.rs`: scope normalization,
  longest-prefix matching, 6-state lifecycle persistence, unified quota, LRU
  eviction, and `Clear-Site-Data`.
- Service Worker lifecycle tests covering `install`/`activate`, `waitUntil`
  rejection rollback, `skipWaiting()`, `clients.claim()`, `unregister()`,
  `FetchEvent.respondWith` interception and fallback, pre-SW CSP/Rustic Block
  enforcement, and cross-site `StorageKey` partition isolation.

## Revisit trigger

Revisit when moving Service Worker agents into a dedicated broker-managed
service-worker OS process in split-process mode, or when adding Push API,
Background Sync, or Navigation Preload in later milestones.
