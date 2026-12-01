# Rustic Embedding Contract (`release.embedding`)

This document specifies Rustic's versioned host-embedding contract implemented
in `crates/rustic-engine/src/embedding.rs`.

## 1. Versioning and Compatibility Policy

- `EMBEDDING_API_VERSION` (`u32`, currently `1`) defines the major contract
  version.
- `EmbeddingContractVersion { major, minor }` is negotiated at embedder
  construction via `EmbedderConfig::negotiate_version(requested)` /
  `Embedder::new(config)`.
- **Semver rule:** Major versions must match exactly (`supported.major ==
  requested.major`), and `requested.minor <= supported.minor`.
- **Deprecation policy:** Additive fields/capabilities bump `minor`. Breaking
  lifecycle, ownership, or error-taxonomy changes bump `major` and require an
  ADR.

## 2. Capabilities

Hosts query `EmbeddingCapabilities::engine_supported()` or declare mandatory
requirements in `EmbedderConfig::required_capabilities`:

| Capability | Description |
| --- | --- |
| `scripting` | JavaScript execution, microtasks, and timers |
| `isolated_workers` | Isolated script worlds / worker contexts |
| `canvas_2d` | HTML 2D Canvas rendering surface |
| `indexed_db` | Transactional IndexedDB storage |
| `service_workers` | Service Worker registration and lifecycle |
| `wasm` | WebAssembly compilation and execution |
| `cooperative_cancellation` | Cross-thread `CancellationToken` signalling |
| `structured_diagnostics` | Redaction-aware `rustic_base::DiagnosticLog` |

## 3. Ownership and Thread Affinity

- `Embedder` and `EmbeddedDocument` are **single-thread owned (`!Send` and
  `!Sync`)**. All DOM mutation, script evaluation, timer pumping, and rendering
  calls occur on the owning thread.
- Multiple `EmbeddedDocument` instances admitted by one `Embedder` are isolated:
  each owns its own DOM tree, JS agent/realm, timer queue, and cancellation
  scope.
- `CancellationToken` (obtained via `EmbeddedDocument::cancellation()`) is
  **`Send + Sync`** so watchdog or UI threads can cooperatively cancel in-flight
  parsing or script execution without touching engine state.

## 4. Deterministic Event Ordering

The embedding contract guarantees the turn ordering in `EVENT_LOOP_ORDER`:

1. **Parse (`EventPhase::Parse`)** — Incremental HTML tokenization, tree
   construction, and parser-inserted inline script execution.
2. **Microtask Checkpoint (`EventPhase::MicrotaskCheckpoint`)** — Promise and
   microtask jobs drain after every task.
3. **Timers (`EventPhase::Timers`)** — Due timers ordered by the document's
   monotonic `Clock` (`SystemClock` or deterministic `ManualClock`).
4. **Animation Frame (`EventPhase::AnimationFrame`)** — `requestAnimationFrame`
   callbacks run when the host offers a rendering opportunity.
5. **Render (`EventPhase::Render`)** — Host render callback receives a validated
   `RenderFrame` ticket and immutable DOM reference.

## 5. Error Taxonomy (`EmbedderError`)

All host-facing failures normalize into seven explicit categories:

- `UnsupportedVersion { requested, supported }` — contract version mismatch.
- `Cancelled` — cooperative cancellation requested via `CancellationToken` or
  parent `Embedder::shutdown()`.
- `BudgetExceeded(&'static str)` — document slot, parser, script step/job/heap,
  turn cap, or diagnostic log budget reached.
- `Parse(rustic_html::ParseError)` — fatal HTML parser condition.
- `Script(ScriptFailure)` — script parse, compile, or uncaught runtime error.
- `Shutdown` — operation attempted after `shutdown()`.
- `InvalidState(&'static str)` — invalid configuration, unsupported capability,
  or invalid lifecycle call.

## 6. Structured Diagnostics (`TD-15`)

HTML tokenizer/tree-builder recoveries, fatal HTML parse errors, and URL
validation/parse errors route through `rustic_base::Diagnostic` and
`rustic_base::DiagnosticLog`. Diagnostics carry stable lower-case codes
(`html.*`, `url.*`), severity (`Warning` / `Error`), source locations/offsets,
and render redacted by default (`RedactionPolicy::Redact`).

## 7. Clean Shutdown

- `EmbeddedDocument::shutdown()` cancels the document's `CancellationToken` and
  drops the underlying `ScriptedDocument` (timers, script agent, queues, and
  observers).
- `Embedder::shutdown()` closes document admission and signals every live
  document's `CancellationToken`.
- Both methods are **idempotent**. Post-shutdown operations fail explicitly with
  `EmbedderError::Shutdown`.

## 8. Exercising Hosts

Two distinct hosts exercise this contract:

1. **Host #1 (`rustic-cli`)** — Full browser/CLI shell hosting network loads,
   profiles, rendering, and DevTools.
2. **Host #2 (`crates/rustic-engine/examples/embed_host.rs`)** — Standalone
   headless embedder negotiating v1.0, collecting HTML/URL `rustic-base`
   diagnostics, driving turns with `ManualClock`, exercising cross-thread
   `CancellationToken` cancellation, and performing clean shutdown.
