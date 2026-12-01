# Brave security and privacy comparison (2026-12-01, M10 beta)

This document is Rustic's versioned security and privacy comparison against
Brave's published baseline, as required by [PRODUCT.md](../PRODUCT.md#brave-level-security-and-privacy-target)
and [SECURITY.md](../SECURITY.md#general-remote-browsing-release-gates)
(`security.brave`).

Brave is a comparison target, not an engine dependency. A feature checklist or
a Rust implementation does not prove equal security. **Rustic does not claim
Brave parity at M10**: the independent external security review and several
M11–M14 capabilities remain open and are listed explicitly in
[Open gaps and closure criteria](#open-gaps-and-closure-criteria).

## Baselines compared

- **Rustic**: M10 beta development baseline on branch `feature` (2026-12-01),
  desktop hosts (Linux, Windows, macOS).
- **Brave**: Published Brave Desktop 1.73 (Chromium 131) security and privacy
  architecture documentation (Shields defaults, process isolation, partitioning,
  tracking-parameter stripping, bounce-tracking mitigation, Global Privacy
  Control, fingerprinting farbling, and Omaha/Sparkle signed updates), reviewed
  2026-12-01.

## Axis-by-axis comparison

| Security / privacy axis | Brave baseline (Desktop) | Rustic M10 beta | Status & evidence |
| --- | --- | --- | --- |
| **Process & site isolation** | Chromium multi-process model: site-per-process renderers, out-of-process iframes (OOPIF), network service, GPU process; OS sandboxes per platform. | Broker/renderer/network/GPU split (`ADR 0057`, `0061`, `0062`, `0068`, `0071`). OS confinement on by default: Linux bubblewrap + seccomp (`ADR 0058`), Windows LPAC AppContainer + kill-on-close job (`ADR 0060`, `0066`), macOS Seatbelt (`ADR 0063`). Broker holds all capabilities and revalidates IPC (`ADR 0056`). | **Desktop implemented; external audit pending.** Verified by `crates/rustic-cli/tests/isolation.rs`, `frames.rs`, and native CI runners. Mobile hosts deferred to M14 (`ADR 0067`). |
| **Memory safety** | C++ Chromium/Blink/V8 core mitigated by PartitionAlloc, MiraclePtr, MiracleObject, CFI, and sandbox containment. | Workspace crates enforce `#![forbid(unsafe_code)]`. All project `unsafe` is confined to 4 ADR-reviewed OS boundary modules (`rustic-sandbox` Windows/macOS launchers, `rustic-android` JNI descriptor adoption, `rustic-native` DirectWrite/Core Text font queries; `ADR 0059`, `0060`, `0063`, `0078`). Safe-Rust parsers, DOM, JS VM, Wasm runtime, and storage. | **Architectural advantage in core; native deps still audited.** Third-party crates (`ring`, `wgpu`, OS drivers) still contain native/unsafe code and remain in audit scope. |
| **Network defenses** | HTTPS-by-default / HTTPS-Only mode, BoringSSL, COOP/COEP/CORP/ORB, CSP, mixed-content blocking, Private Network Access, partitioned HTTP/Alt-Svc caches. | Strict TLS via `rustls` + `ring` + platform verifier with no silent downgrade (`ADR 0051`). COOP/COEP/CORP/ORB, CSP, mixed-content blocking, public-address pinning (`is_public` against DNS rebinding, `ADR 0066`), HTTP/2 (`ADR 0098`), HTTP/3 QUIC (`ADR 0106`), and origin/partition-pinned `Alt-Svc` with CRC32 snapshot persistence (`TD-262`). | **Implemented on desktop.** Verified by `crates/rustic-cli/tests/network.rs`, `security_matrix.rs`, and `crates/rustic-net/tests/`. |
| **Default content blocking** | Brave Shields (Rust `adblock-rust` engine) with EasyList/EasyPrivacy/Brave lists, network + cosmetic filtering, scriptlets, and per-site controls. | Rustic Block (`rustic-block`, `ADR 0102`) implementing uBO-compatible network, cosmetic, and scriptlet filtering in the broker before renderer or Service Worker dispatch (`ADR 0109`), with authenticated transactional filter lists and bounded matcher budgets. | **Implemented in broker.** Verified by `crates/rustic-cli/tests/block.rs` and `filtering_acceptance.rs`. Full uBO product acceptance continues through M13. |
| **Default tracking & bounce defenses** | Query-parameter tracking stripping (Brave debounce/query filter), ephemeral storage & bounce-tracking defenses, `Sec-GPC: 1`, cross-site referrer trimming. | `PrivacyPolicy::default()` (`rustic-net::privacy`, `ADR 0110`) enables all defenses by default: 20-parameter cross-site tracking query stripping, PrivacyCG `BounceTracker` (exempting user-interacted origins, scheduling clearance), `Sec-GPC: 1` + `navigator.globalPrivacyControl`, and `strict-origin-when-cross-origin` referrer trimming. | **Implemented.** Verified by `crates/rustic-net/tests/privacy.rs` and `crates/rustic-cli/tests/security_matrix.rs`. |
| **Storage & state partitioning** | Ephemeral third-party storage, partitioned cookies/localStorage/IndexedDB/Cache/Service Workers/network state by top-level site. | Strict `StorageKey` (origin + top-level site) partitioning across cookies (`ADR 0054`), HTTP/2 & HTTP/3 connection pools (`ADR 0098`, `0106`), localStorage, IndexedDB `RUSTICWL` v1 WAL, Cache API, Service Workers (`ADR 0107`, `0109`), and `blob:` URLs (`ADR 0108`). `Clear-Site-Data` and private profiles (`ProfileKind::Private`) enforce zero-disk/atomic clearing. | **Implemented.** Verified by `crates/rustic-storage/tests/cache_and_sw.rs` and `crates/rustic-cli/tests/security_matrix.rs`. |
| **Fingerprinting defenses** | Deterministic per-session-per-site farbling (Canvas, WebGL, Audio, Font enumeration, `hardwareConcurrency`, `deviceMemory`, plugins). | `PrivacySettings::standard_privacy` (`rustic-bindings::page::privacy`, `ADR 0110`) applies deterministic SHA-256-seeded per-session-per-site sparse ±1 LSB canvas pixel farbling (`getImageData`, `toDataURL`, `toBlob`, `convertToBlob`), buckets `navigator.hardwareConcurrency` (`4`) and `navigator.deviceMemory` (`4.0` GiB), and exposes empty `navigator.plugins` / `navigator.mimeTypes`. | **Partial (Canvas 2D + Navigator complete; WebGL/Audio/Font farbling in M11).** Verified by `crates/rustic-bindings/tests/privacy.rs`. |
| **`[SecureContext]` enforcement** | W3C Secure Contexts gating of powerful APIs (`serviceWorker`, `storage`, `caches`, crypto, etc.) with ancestor propagation and URL-Standard loopback rules. | `window.isSecureContext` / `self.isSecureContext` backed by `rustic_net::mixed_content::is_secure_context` with ancestor propagation, gating `navigator.serviceWorker`, `navigator.storage`, and `window.caches`, plus `rustic_url::Url` loopback handling (`http://127.1`, `http://[::1]`, `TD-263`). | **Implemented.** Verified by `crates/rustic-bindings/tests/privacy.rs`, `crates/rustic-storage/tests/cache_and_sw.rs`, and `crates/rustic-cli/tests/security_matrix.rs`. |
| **Extensions & updates** | Chromium extension sandbox + signed CRX3; Omaha/Sparkle signed binary updates with rollback checks. | Signed Rustic MV2 packages (`rustic-extensions`, `ADR 0102`) with isolated worlds and broker permission enforcement; Ed25519-signed canonical update manifests (`rustic-cli::updates`) with domain separation, monotonic anti-rollback sequence numbers, staged key rotation/revocation, and atomic rollback on failed smoke checks. | **Implemented.** Verified by `crates/rustic-cli/tests/security_matrix.rs` and `crates/rustic-cli/src/updates.rs` tests. |

## Open gaps and closure criteria

Per [PRODUCT.md](../PRODUCT.md#brave-level-security-and-privacy-target), every
gap below carries an owner, severity, current evidence, and closure criterion.

| Gap | Severity | Owner / Milestone | Closure criterion |
| --- | --- | --- | --- |
| **Independent external security audit not yet completed** | **High** (blocks Brave parity claim) | Maintainer / M10 external gate (`security.brave`) | External reviewer(s) who did not write the code complete the scope in [2026-12-01-m10-external-review-packet.md](2026-12-01-m10-external-review-packet.md), all High/Critical findings are fixed and re-verified, and the signed report is committed to `docs/reviews/`. |
| **Phishing/malware navigation protection & OS download quarantine** | **High** | Network & Broker / M11–M13 (`TD-173`) | Privacy-preserving local hash-prefix list verification with authenticated updates, false-positive recovery UI, and OS quarantine metadata (`Zone.Identifier` / `com.apple.quarantine`) on saved downloads. |
| **Additional fingerprinting surfaces (WebGL, WebAudio, font enumeration)** | **Medium** | Bindings & Graphics / M11 | Extend per-session-per-site deterministic farbling and surface bucketing as WebGL, WebAudio, and local font enumeration APIs ship in M11 parity. |
| **Hardware energy counters & sustained power telemetry** | **Medium** | Performance / M12 | Reproducible laptop and mobile energy measurement harness comparing Rustic against Chrome, Firefox, and Safari (`docs/PERFORMANCE.md`). |
| **Mobile device hosts & on-device sandboxes (Android & iOS)** | **High** (for mobile claims) | Mobile / M14 (`ADR 0059`, `0067`) | Verified on-device Android isolated-process renderer service and iOS BrowserEngineKit extension containment tests; until M14, security claims apply strictly to desktop hosts. |

## Verification evidence

- Automated security & privacy matrix gate:
  `cargo test --locked -p rustic-cli --test security_matrix`
- Privacy unit & binding suites:
  `cargo test --locked -p rustic-net --test privacy` and
  `cargo test --locked -p rustic-bindings --test privacy`
- Process & sandbox escape probes:
  `cargo test --locked -p rustic-cli --test isolation --test network --test frames`
- Content filtering & extension boundary suites:
  `cargo test --locked -p rustic-cli --test block --test filtering_acceptance`
