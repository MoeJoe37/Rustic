# M10 external security review packet (2026-12-01)

This packet refreshes [2026-11-22-m7-external-review-packet.md](2026-11-22-m7-external-review-packet.md)
for the M10 beta security gate
([SECURITY.md](../SECURITY.md#general-remote-browsing-release-gates),
`security.brave`). It defines the expanded M8–M10 attack surfaces, where the
code lives, how to run the automated gates and fuzzers, and what findings we
ask independent reviewers to return. It pairs with the versioned comparison in
[2026-12-01-brave-security-comparison.md](2026-12-01-brave-security-comparison.md).

Nobody outside the project has reviewed Rustic yet. The external review gate
closes only when reviewer(s) who did not write the code sign off on the scope
below (or every High/Critical finding is fixed and re-checked), and their
report is added to `docs/reviews/`.

## What Rustic is at M10

An original, from-scratch Rust browser engine and desktop beta (`rustic`)
running untrusted web content across four isolated process roles:

- **Broker (`rustic`)**: holds all ambient capabilities (profile persistence,
  network grants, downloads, extension permissions, filter lists, update
  verification, and trusted shell UI). All IPC peers are treated as hostile
  ([ADR 0056](../adr/0056-ipc-format.md)).
- **Renderer (`rustic __renderer`)**: long-lived per-site/per-frame document
  process ([ADR 0062](../adr/0062-out-of-process-frames.md),
  [ADR 0069](../adr/0069-long-lived-renderer.md)) executing HTML/CSS/layout,
  the original JavaScript bytecode VM, isolated Worker/Service Worker agents
  ([ADR 0108](../adr/0108-worker-agents-and-platform-env.md),
  [ADR 0109](../adr/0109-service-worker-lifecycle-and-fetch-interception.md)),
  and the WebAssembly 3.0 interpreter/validator
  ([ADR 0077](../adr/0077-wasm-decoding-and-execution-boundaries.md)).
- **Network process (`rustic __network`)**: runs sockets, TLS (`rustls`),
  HTTP/1.1, HTTP/2 + HPACK ([ADR 0098](../adr/0098-http2.md)), HTTP/3 over
  `quinn-proto` + QPACK ([ADR 0106](../adr/0106-http3-over-quinn-proto.md)),
  and WebSockets ([ADR 0100](../adr/0100-websockets.md)) under broker-pinned
  public addresses ([ADR 0061](../adr/0061-network-process.md),
  [ADR 0066](../adr/0066-remote-addresses-and-windows-network-container.md)).
- **GPU process (`rustic __gpu`)**: stateless confined compositor running
  `wgpu` 26 (Vulkan/Metal/D3D12) compute shaders with CPU-reference fallback
  and crash/device-loss recovery ([ADR 0068](../adr/0068-gpu-process.md),
  [ADR 0071](../adr/0071-gpu-backend.md)).
- **OS confinement (on by default on desktop)**: Linux bubblewrap + seccomp
  ([ADR 0058](../adr/0058-linux-renderer-sandbox.md)), Windows LPAC
  AppContainers + kill-on-close jobs
  ([ADR 0060](../adr/0060-windows-renderer-sandbox.md),
  [ADR 0066](../adr/0066-remote-addresses-and-windows-network-container.md)),
  macOS Seatbelt profiles ([ADR 0063](../adr/0063-macos-renderer-sandbox.md)).
  Mobile device hosts remain in M14 ([ADR 0067](../adr/0067-mobile-devices-last.md)).

## Scope, in priority order

1. **Broker authority & Service Worker fetch interception.**
   `crates/rustic-cli/src/broker.rs`, `renderer.rs`, and the 4-stage broker
   fetch pipeline ([ADR 0109](../adr/0109-service-worker-lifecycle-and-fetch-interception.md)).
   Question: can a compromised renderer or malicious Service Worker mint a
   grant, bypass CSP/mixed-content/Rustic Block, or cross a `StorageKey`
   partition?
2. **IPC framing & decoders.** `crates/rustic-ipc` (length limits, versioned
   canonical decoders, GPU/accessibility/devtools messages). Question: can a
   hostile renderer, network, or GPU child trigger unbounded allocation, panic
   the broker, or confuse message types?
3. **OS sandboxes (renderer, network, GPU).** `crates/rustic-sandbox`,
   `crates/rustic-cli/src/broker.rs`, `netproc.rs`, `gpuproc.rs`, and escape
   probes in `crates/rustic-cli/tests/isolation.rs`. Question: what OS
   resources, sockets, or GPU driver surfaces can code execution in each child
   reach on Linux, Windows, and macOS?
4. **Network protocols & policy (HTTP/1.1, HTTP/2, HTTP/3 QUIC, WebSockets).**
   `crates/rustic-net/src/policy.rs`, `fetch.rs`, `cors.rs`, `csp.rs`,
   `mixed_content.rs`, `isolation.rs`, `h2/`, `h3/` (including `quinn-proto`
   integration, QPACK, and `Alt-Svc` `RALTSVC1` persistence snapshot `TD-262`),
   and `websocket.rs`. Question: DNS rebinding, request smuggling, HTTP/2 or
   HTTP/3 DoS/flow-control bypasses, CORS/ORB leaks, or cross-partition
   connection/Alt-Svc sharing?
5. **Default privacy, anti-fingerprinting & `[SecureContext]`.**
   `crates/rustic-net/src/privacy.rs`, `crates/rustic-bindings/src/page/privacy.rs`,
   and [ADR 0110](../adr/0110-default-privacy-and-antifingerprinting.md).
   Question: can pages bypass tracking-parameter stripping, `BounceTracker`
   clearance, `Sec-GPC: 1`, cross-site referrer trimming, canvas farbling
   determinism/per-site isolation, or `[SecureContext]` member gating?
6. **WebAssembly 3.0 runtime & helper-thread compilation.**
   `crates/rustic-wasm` and `crates/rustic-bindings/src/page/wasm/`
   ([ADR 0077](../adr/0077-wasm-decoding-and-execution-boundaries.md)–[0105](../adr/0105-wasm-compilation-completion-source.md)):
   binary decoder, validator, interpreter, SIMD/relaxed SIMD, GC types,
   exceptions, Memory64, threads/atomics on agent-local shared memories, and
   bounded helper-thread compilation. Question: validation bypasses, out-of-bounds
   memory/table access, GC tracing gaps, or host-capability leaks across imports?
7. **Storage, IndexedDB WAL, Cache API & Workers.**
   `crates/rustic-storage` (`RUSTICPF` v1 envelope, IndexedDB `RUSTICWL` v1 WAL,
   Cache API, Service Worker registration store, unified quota/LRU eviction,
   `Clear-Site-Data`; [ADR 0107](../adr/0107-indexeddb-wal-cache-and-sw-storage.md))
   and worker agents ([ADR 0108](../adr/0108-worker-agents-and-platform-env.md)).
   Question: WAL corruption/recovery bugs, quota bypasses, path traversal, or
   cross-site `StorageKey` / `blob:` URL leaks?
8. **Rustic MV2 extensions & Rustic Block.**
   `crates/rustic-extensions` and `crates/rustic-block`
   ([ADR 0102](../adr/0102-extensions-and-content-filtering.md)): Ed25519
   package signature verification, isolated worlds, broker request interceptors
   (cancel wins), permission revocation, and hostile filter-list parsing/regex
   budgets. Question: privilege escalation from content scripts, untrusted
   package acceptance, or filter-list DoS?
9. **Authenticated updates & key lifecycle.**
   `crates/rustic-cli/src/updates.rs`: Ed25519 domain-separated canonical
   manifest verification, strict `https://` URLs, monotonic anti-rollback
   sequence numbers, expiry, staged key rotation/revocation, and atomic
   install/rollback on failed smoke checks. Question: rollback, key confusion,
   TOCTOU between staging and apply, or partial-write corruption?
10. **Trusted UI, DevTools automation & unsafe code inventory.**
    `crates/rustic-cli/src/chrome.rs`, `devtools.rs` (`rustic automate` over
    stdio, no listening socket, [ADR 0072](../adr/0072-automation-protocol.md)),
    and the complete project `unsafe` inventory:
    - `crates/rustic-sandbox/src/windows.rs` (Win32 LPAC launcher, `ADR 0060`)
    - `crates/rustic-sandbox/src/seatbelt_enter.rs` (macOS `sandbox_init`, `ADR 0063`)
    - `crates/rustic-android/src/jni.rs` (Android JNI descriptor adoption, `ADR 0059`)
    - `crates/rustic-native/src/direct_write.rs` and `core_text.rs` (browser-process OS font path queries, `ADR 0078`)
    Every `unsafe` block carries a `SAFETY` comment enforced by Clippy.
11. **Parsers of untrusted input & fuzz targets.**
    HTML, CSS, URL, encodings, JS parser/VM/RegExp, Wasm decoder/validator,
    images (PNG/JPEG/GIF/WebP), fonts (HarfRust/Skrifa/Wuff), HTTP/1.1, HTTP/2
    HPACK, HTTP/3 QPACK, WebSocket frames, filter lists, and storage envelopes
    (`crates/rustic-fuzz`).

Out of scope for M10: the JS/Wasm machine-code JIT (M12), mobile device
acceptance (M14), and WebGL/WebGPU (M11).

## How to build and run the checks

```sh
cargo build --release -p rustic-cli
# M10 security & privacy matrix gate, isolation, network, frames, and filtering:
cargo test --locked -p rustic-cli --test security_matrix --test isolation \
  --test network --test frames --test block --test filtering_acceptance
# Privacy, storage, and embedding contract suites:
cargo test --locked -p rustic-net --test privacy --test h3
cargo test --locked -p rustic-bindings --test privacy
cargo test --locked -p rustic-storage --test cache_and_sw
cargo test --locked -p rustic-engine --test embedding_contract
# Fuzz smoke campaign across all targets:
cargo run --release -p rustic-fuzz -- list
cargo run --release -p rustic-fuzz -- run --all --seed 1 --iterations 20000 \
  --timeout-ms 10000 --artifacts fuzz-artifacts
# Dependency advisory, license, and source audit:
cargo deny --locked check advisories licenses bans sources
```

Hostile-peer test hooks (`RUSTIC_TEST_COMPROMISED_RENDERER`,
`RUSTIC_TEST_NETWORK_PROCESS`, etc.) remain documented in `SANDBOX_ENV` in
`crates/rustic-cli/src/broker.rs` for driving misbehaving child processes.

## Known limitations reviewers need not report

Recorded in [TECH_DEBT.md](../TECH_DEBT.md) or [2026-12-01-brave-security-comparison.md](2026-12-01-brave-security-comparison.md):

- Windows loopback fixture grants launch the network process unconfined
  (AppContainers cannot reach loopback; `ADR 0066`).
- `getaddrinfo` has no timeout of its own; DNS is not cached.
- Downloads are buffered and do not yet write OS quarantine metadata (`TD-173`).
- Phishing/malware navigation lists are planned for M11–M13.
- Fingerprinting farbling covers Canvas 2D and Navigator bucketing at M10;
  WebGL, WebAudio, and font enumeration farbling land with those APIs in M11.
- Mobile device hosts (Android/iOS) are scheduled for M14 (`ADR 0067`).

## What we ask the reviewers to return

- Findings with severity (Critical / High / Medium / Low / Informational),
  minimal reproduction, and affected platforms.
- Coverage status for each of the 11 scope items: reviewed, partially reviewed,
  or not reviewed.
- Explicit assessment of whether the desktop beta release gates in
  [SECURITY.md](../SECURITY.md#general-remote-browsing-release-gates) are met.

## Status

Packet refreshed 2026-12-01 for M10 beta. Reviewers: not yet engaged (external
dependency; maintainer selects independent reviewers).
