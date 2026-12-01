# ADR 0111 — Versioned Rust embedding API contract

Date: 2026-12-01
Status: Accepted for M10

## Context

Prior to M10, `rustic-cli` drove `rustic-engine` directly through internal
lifecycle types (`Engine`, `ScriptedDocument`, `DocumentTurn`). Project crates
are unpublished, and `AGENTS.md` requires an ADR before establishing public API
stability or embedding guarantees.

M10 (`release.embedding`) introduces a documented, versioned Rust embedding
contract in `rustic-engine` so desktop shells, headless automation hosts, and
external Rust embedders can integrate against a clear ownership, event-loop,
error, and versioning boundary verified by at least two independent hosts.

## Decision

1. **Contract versioning and capability negotiation:**
   - `rustic_engine::EMBEDDING_API_VERSION = 1` defines the current major
     contract version, paired with `EmbeddingContractVersion { major, minor }`
     (`EmbeddingContractVersion::CURRENT = 1.0`).
   - Compatibility follows strict semver negotiation: `major` must match
     exactly, and the host's requested `minor` must be `<=` the engine's
     supported `minor`. Mismatches fail fast at `Embedder::new` with
     `EmbedderError::UnsupportedVersion`.
   - `EmbeddingCapabilities` lets hosts declare required capabilities
     (`scripting`, `isolated_workers`, `canvas_2d`, `indexed_db`,
     `service_workers`, `wasm`, `cooperative_cancellation`,
     `structured_diagnostics`) and fail fast with
     `EmbedderError::UnsupportedCapability` if a build lacks one.

2. **Thread affinity and cross-thread cancellation:**
   - `Embedder` and `EmbeddedDocument` are explicitly single-thread owned
     (`!Send` and `!Sync`, enforced via `PhantomData<Rc<()>>`). All DOM,
     script, timer, and rendering calls execute on the creating thread without
     hidden locking.
   - `CancellationToken` (from `rustic-base`) is `Send + Sync` and cheaply
     cloneable so UI or watchdog threads can request cooperative cancellation
     without touching engine state.

3. **Deterministic event-loop ordering:**
   - `EVENT_LOOP_ORDER` guarantees the five-phase turn order:
     1. `EventPhase::Parse`
     2. `EventPhase::MicrotaskCheckpoint`
     3. `EventPhase::Timers` (ordered by injectable monotonic `Clock`)
     4. `EventPhase::AnimationFrame`
     5. `EventPhase::Render` (host renderer receives a validated `RenderFrame`)
   - Hosts drive turns explicitly (`run_next_turn`, `offer_rendering_opportunity`,
     `run_next_document_turn`, or bounded `pump_until_idle(max_turns)`), keeping
     the shared engine independent of desktop/mobile OS event loops
     ([MOBILE.md](../MOBILE.md)).

4. **Error taxonomy and idempotent shutdown:**
   - `EmbedderError` provides a closed, structured taxonomy covering
     `UnsupportedVersion`, `UnsupportedCapability`, `InvalidConfig`,
     `BudgetExceeded`, `Cancelled`, `Shutdown`, and `InvalidState`.
   - `Embedder::shutdown` and `EmbeddedDocument::shutdown` are idempotent:
     shutting down cancels associated `CancellationToken`s, drops pending
     timers/queues/observers cleanly, and causes all subsequent operations to
     return `EmbedderError::Shutdown`.

5. **Semver and deprecation policy:**
   - Within `EMBEDDING_API_VERSION = 1`, additive fields/methods bump `minor`
     and preserve source compatibility for existing hosts.
   - Removing or changing an existing contract invariant requires a deprecation
     notice for at least one minor release and a major bump to
     `EMBEDDING_API_VERSION = 2`.
   - Project crates remain `publish = false` until 1.0; the contract governs
     workspace and source-level embedders without promising a C ABI yet.

6. **Two-host verification:**
   - The contract is verified by two distinct hosts: `rustic-cli` (the
     reference desktop/headless CLI host) and the standalone reference embedder
     in `crates/rustic-engine/examples/embed_host.rs`, plus the contract test
     suite in `crates/rustic-engine/tests/embedding_contract.rs`.

## Alternatives considered

- **Making `Embedder` `Send + Sync` with internal `Arc<Mutex<_>>`**: would
  conflict with `ADR 0002` (agent-owned single-thread mutation and traced
  JS/DOM graphs), add lock contention on every DOM/script turn, and risk
  reentrant deadlocks. Separating `!Send` engine ownership from `Send + Sync`
  `CancellationToken` preserves safety and performance.
- **Exposing a C FFI ABI at M10**: premature before M11–M13 parity and M14
  mobile hosts settle platform bridge shapes; a Rust-first versioned contract
  avoids freezing an unstable C ABI while still giving hosts a clean boundary.
- **Embedding a desktop event loop inside `rustic-engine`**: violates
  [MOBILE.md](../MOBILE.md) and prevents headless/custom-scheduler hosts from
  driving deterministic clocks and budgets.

## Consequences

- Embedders get a documented, version-negotiated, budget-bounded Rust API with
  compile-time thread-affinity guarantees and clean shutdown semantics.
- Adding a new host capability or breaking contract change requires updating
  `EmbeddingContractVersion`, `EmbeddingCapabilities`, and this ADR.
- C/Swift/Kotlin FFI wrappers for mobile hosts (M14) will layer on top of this
  contract rather than bypassing it.

## Validation

- `crates/rustic-engine/tests/embedding_contract.rs`: version/capability
  negotiation, `!Send`/`!Sync` affinity, `Send + Sync` cancellation, event-loop
  ordering, budget limits, and idempotent shutdown.
- `cargo run --locked -p rustic-engine --example embed_host`: standalone second
  host exercising parse, timers, rendering turns, cancellation, and shutdown.
- `rustic-cli`: primary host integrating `rustic-engine` across CLI and shell
  workflows.

## Revisit trigger

Revisit when publishing crates to crates.io, bumping `EMBEDDING_API_VERSION` to
`2`, or defining a stable C/FFI embedding layer for mobile hosts in M14.
