# Security architecture and browsing gates

This document describes the threat model and enforced boundaries. The desktop
alpha executes scripts, loads granted origins, and confines renderer, network
and GPU processes on supported hosts. An independent assessment and the other
M10 beta gates remain open. The
[platform verification record](PLATFORMS.md#verification-status) links to
hosted evidence. Follow the root [security policy](../SECURITY.md) for private
reporting.

## Assets, adversaries, and authority

Protect user files, credentials, profile data, other origins' content, browser
chrome, OS resources, and availability. Assume documents, scripts, CSS, fonts,
images, network responses, redirects, persisted site data, and IPC peers can be
malicious. A compromised renderer is an explicit threat. A fully compromised OS
or user-approved replacement of the browser binary is outside this model.

| Boundary | Trusted authority | Required defense |
| --- | --- | --- |
| Content → parser/decoder | Bounded input processor | Checked sizes, depth/token limits, cancellation and fuzzing |
| Script → web APIs | Document agent and host bindings | Origin/capability checks, rooted values, reentry-safe conversions |
| Renderer → network/storage | Broker/service | Caller identity and document epoch; verified request context |
| Origin → other origin | Navigation and response policy | Same-origin rules, CORS/response filtering, opaque-origin identity |
| Site/profile → persistence | Storage service | Partition keys, quotas, validated schemas, private-mode separation |
| Page → native OS | Browser broker and sandbox | No ambient renderer filesystem/network/process access |
| GPU/codec/native library → host | Restricted service where appropriate | Validated buffers, narrow FFI, crash isolation and updates |
| Page → user decision | Trusted chrome | Unspoofable origin display and prompts; activation-gated privileges |
| Extension → page/broker | Distinct extension principal and permission broker | Isolated worlds, scoped host access, sender/epoch checks and live revocation |
| Filter data → matcher/injection | Bounded parser and reviewed packaged resources | Transactional snapshots, selector/regex budgets and no downloaded executable code |
| Wasm → host/memory | Validator, runtime and explicit import adapter | Bounds/traps, rooted JS edges, cancellation and capability-safe imports |
| Repository contribution → CI | GitHub workflow | Read-only tokens, untrusted PR event, no privileged code execution |

## Policy rules

Construct origin records using the URL/navigation rules: tuple origins where
applicable and unique opaque identities otherwise. Never compare displayed URL
strings as an origin check. `file:`, `data:`, `blob:`, `about:blank`, inherited
origins and sandboxed frames require explicit tested rules before exposure.
Do not grant all local files the same trusted origin. Determine a schemeful site
using reviewed public-suffix data for site grouping; a site is not an origin.

The browser assigns document authority at navigation commit. Redirects and
subresource requests are revalidated. A renderer cannot self-assert another
origin, profile, top-level site, permission grant, or policy container. Check
message sender plus object ownership and epoch on the receiving side. Network
DNS/connection handling must avoid turning broker requests into an unrestricted
local-network or privileged-port access mechanism; define relevant web-compatible
restrictions and test address changes/redirects in M6.

Implement CORS and response filtering rather than treating a successful HTTP
request as permission to expose its body. Cookies need domain/path/secure/HTTP-only
and SameSite rules plus the selected partition policy. Key cache and persistence
with the same documented context. Apply CSP, secure-context, referrer, mixed-content
and MIME rules to every implemented execution/loading path, including redirects,
dynamic scripts and workers as those are added. Enforce security features needed
by supported flows; gate flows whose required policy semantics remain absent.

Clipboard, file chooser, downloads, notifications and device APIs require explicit
broker grants and trusted user-facing decisions. Scripts cannot create user
activation through synthetic events. An embedder may remove capabilities; it must
not expose an unrestricted native escape hatch to page script accidentally.

## Memory, resource exhaustion, and native code

Project crates forbid unsafe Rust. The exceptions are `rustic-sandbox`, and
inside it only two modules: the Windows launcher
([ADR 0060](adr/0060-windows-renderer-sandbox.md)), which only calls Win32, and
the macOS `enter` module ([ADR 0063](adr/0063-macos-renderer-sandbox.md)),
which only calls `sandbox_init`; and the `jni` module of `rustic-android`
([ADR 0059](adr/0059-mobile-renderer-isolation.md)), which only exports the
JNI symbols and adopts descriptors Java detached (integers only, no JNI
environment calls); and the `direct_write` and `core_text` modules of
`rustic-native` ([ADR 0078](adr/0078-platform-font-services.md)), which run
in the browser process and only ask the OS font service for file paths; and
`rustic-jit-mem` ([ADR 0117](adr/0117-jit-code-memory-boundary.md)), the
JIT's code-memory boundary, which maps pages read-write, copies finished
code in, switches them to read-execute (never both at once), and enters them
through one typed signature. The code generator itself is safe Rust.
Every unsafe block is documented (enforced by
Clippy). Any further exception requires its own ADR and the same
treatment. Dependencies
may contain unsafe code; Rust is not a guarantee against their vulnerabilities.
Audit FFI ownership, lengths, alignment, threading, callbacks, panic boundaries,
and native allocations. Never unwind across a foreign boundary.

Before allocation validate byte counts, image dimensions, stride, arithmetic,
compressed/decompressed ratios and queue lengths. Budget DOM nodes, parser depth,
script instructions/heap, timers, decoded fonts/images, requests and profile use.
Watchdogs can terminate a renderer that fails to cooperate. Limits must produce
documented errors without panics or partially authorized operations. Sandboxing
does not prevent memory exhaustion on its own; broker resource accounting is
needed too. Do not log cookies, authorization, entered form values or private-page
content by default.

## Isolation rollout

M1–M5 allow trusted local fixture mode. M6 allows an explicit development origin
allowlist with a disposable profile; it remains unsuitable for arbitrary browsing.
M7 introduces mandatory process boundaries, sandbox launch verification, brokered
services and cross-origin frame/site-assignment policy. The reference browser
must refuse remote mode if the selected platform's required isolation is absent.
An explicitly separate test harness is never advertised as protected browsing. Status
2026-11-22: renderers are separate processes with brokered authority on
every platform the CLI runs on. They are confined by default on Linux
(bubblewrap and a seccomp filter, [ADR 0058](adr/0058-linux-renderer-sandbox.md))
and Windows (an LPAC AppContainer in a job, [ADR 0060](adr/0060-windows-renderer-sandbox.md)),
and macOS (a Seatbelt profile the renderer applies to itself,
[ADR 0063](adr/0063-macos-renderer-sandbox.md)), verified on native x64
and ARM64 runners of all three (2026-11-22). Sockets, TLS and HTTP framing
run in a separate network process that the broker revalidates
([ADR 0061](adr/0061-network-process.md)), confined on all three desktop
systems for normal remote browsing. Windows loopback fixture grants have a
separate development path.
Remote origins can be granted on the command line and reach only public
addresses ([ADR 0066](adr/0066-remote-addresses-and-windows-network-container.md)).
The desktop compositor uses a confined GPU process with CPU fallback and
separate hardware backend and recovery tests
([ADR 0068](adr/0068-gpu-process.md), [ADR 0071](adr/0071-gpu-backend.md)).
On Android the renderer prototype runs in an isolated-process service
([ADR 0059](adr/0059-mobile-renderer-isolation.md), Proposed); its emulator
test passes in CI. iOS isolation is a design only; device and iOS work is the
last milestone, M14 ([ADR 0067](adr/0067-mobile-devices-last.md)). See the
[M7 security review](reviews/2026-11-20-m7-security-review.md) and the
[M7 completion review](reviews/2026-11-22-m7-completion.md); an independent
external review is an external dependency of the M10 beta.

The OS implementation is platform-specific. Linux namespace/seccomp policy,
Windows token/AppContainer/job policy and macOS Seatbelt each have a prototype
with escape-probe tests (ADR 0058, 0060, 0063); each still needs the external
adversarial review of the release gates below. Android needs application/service isolation and broker tests;
iOS needs the applicable engine extension/process/entitlement design and tests.
Do not assume desktop process/JIT/sandbox mechanisms exist on mobile. See the
[mobile gates](MOBILE.md). A compile pass does not prove
that its runtime sandbox exists. Process mapping must respect same-origin access,
agent relationships and cross-origin frames; “one process per tab” is insufficient
as a security specification.

## Post-quantum TLS (standardized ML-KEM)

Rustic plans default-on post-quantum hybrid key exchange for TLS 1.3 (`web.pq_tls`
in `progress/polish.json`, required for M13 Desktop 1.0):

- **Standardized primitive**: NIST **FIPS 203 ML-KEM** (specifically the
  hybrid named group **`X25519MLKEM768`**, IANA `0x11EC`, `draft-ietf-tls-ecdhe-mlkem`),
  advertised and sent as the preferred TLS 1.3 ClientHello key share across
  HTTP/1.1, HTTP/2, HTTP/3 (QUIC), WebSockets, and WebTransport.
- **Interoperability and fallback**: Servers that do not yet support
  `X25519MLKEM768` negotiate cleanly to classical `X25519` or `secp256r1`
  (including TLS 1.3 `HelloRetryRequest`) without failing the connection or
  downgrading below TLS 1.2 / reviewed cipher suites.
- **Cryptographic provider boundary**: Because `ring` 0.17 does not yet ship
  FIPS 203 ML-KEM, implementation begins with a dedicated ADR (`docs/adr/README.md`)
  reviewing the ML-KEM provider choice (a reviewed pure-Rust FIPS 203 ML-KEM
  `rustls::crypto::SupportedKxGroup` hybrid paired with `ring`'s X25519, or a
  reviewed `rustls` crypto provider supporting `X25519MLKEM768` across every CI
  architecture including 32-bit, RISC-V, big-endian `s390x`, Android, and iOS).
- **Verification**: Loopback TLS 1.3 and HTTP/3 tests must verify negotiated
  `X25519MLKEM768` handshakes, classical-only server fallback, HelloRetryRequest
  handling, and FIPS 203 known-answer vectors without relaxing certificate
  verification or sandbox confinement.

## General remote browsing release gates

Brave-level security and privacy is a required product target. Maintain the dated
comparison matrix in [PRODUCT.md](PRODUCT.md) for containment, browser policies,
partitioning, default anti-tracking/fingerprinting, downloads and update/incident
handling. Privacy safeguards include minimized background connections, documented
telemetry consent and trusted per-site controls. A filter-block count or feature
checklist is not proof of equal security; unresolved high-risk gaps and missing
independent review block a parity claim. Required extension/Wasm/GPU functionality
must satisfy these same boundaries. See [EXTENSIONS.md](EXTENSIONS.md).

- [ ] URL/origin, redirects, inherited/opaque origins and response visibility have negative tests.
- [ ] CSP and loading/execution policy cover all exposed script and resource paths.
- [ ] Cookies, storage, cache, permissions and private profiles cannot cross their isolation keys.
- [ ] Renderer sandbox launches with verified restrictions on each supported remote-browsing OS.
- [ ] Hostile renderer IPC cannot mint capabilities, escape budgets or access other documents.
- [ ] Infinite scripts, decompression bombs and deep parser inputs terminate within budgets.
- [ ] Renderer/service crashes cancel work and invalidate handles without killing chrome.
- [ ] GC/host tracing, native codecs, FFI and shared memory have focused stress/fuzz coverage.
- [ ] Certificate verification is enabled and errors have no silent fallback.
- [ ] Debugging/inspection has no unintended remote listener or private-data exposure.
- [ ] A documented review has no unresolved release-blocking security defects.
- [ ] Brave comparison gaps, privacy defaults and independent-review findings have recorded closure evidence.
- [ ] Extension packages/worlds/updates, hostile filter lists, Wasm imports and GPU IPC pass their boundary tests.
- [ ] Engine/extension/filter updates and a vulnerability response/recovery exercise are verified per platform.

Record evidence per platform and committed SHA. Re-run affected gates after
changes to authority, process assignment, serialization, native dependencies or
exposed APIs. External review is desirable; absence of known bugs does not prove
the browser safe.

## M10 privacy matrix and Brave comparison

M10 adds default-on privacy and anti-fingerprinting defenses
([ADR 0110](adr/0110-default-privacy-and-antifingerprinting.md)), authenticated
Ed25519 updates with monotonic anti-rollback and atomic smoke-check rollback
(`crates/rustic-cli/src/updates.rs`), and an automated cross-crate security and
privacy matrix gate (`crates/rustic-cli/tests/security_matrix.rs`).

- **Versioned Brave comparison**:
  [2026-12-01-brave-security-comparison.md](reviews/2026-12-01-brave-security-comparison.md)
  compares Rustic M10 beta against Brave's published desktop baseline across
  process/site isolation, memory safety, network defenses, Rustic Block content
  filtering, default tracking/bounce/GPC/referrer defenses, `StorageKey`
  partitioning, canvas farbling and navigator bucketing, `[SecureContext]`
  enforcement (`TD-263`), signed extensions/updates, and open gaps.
- **Refreshed external security review packet**:
  [2026-12-01-m10-external-review-packet.md](reviews/2026-12-01-m10-external-review-packet.md)
  extends the M7 scope to cover M8–M10 attack surfaces (confined GPU process,
  HTTP/2 and HTTP/3 QUIC, `Alt-Svc` persistence `TD-262`, WebAssembly 3.0,
  IndexedDB WAL, Workers/Service Workers, Rustic MV2 extensions, Rustic Block,
  default privacy, and authenticated updates).
- **Embedding boundary and vulnerability reporting**:
  [ADR 0111](adr/0111-embedding-api-contract.md) records the versioned Rust
  embedding contract; follow the root [security policy](../SECURITY.md) for
  private vulnerability reporting and triage.

