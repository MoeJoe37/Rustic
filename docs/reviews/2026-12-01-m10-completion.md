# M10 reference desktop beta completion review — 2026-12-01

## Starting revision and scope

Reviewed `feature` from `4071bf6` (M9 independent review) through M10 beta
completion. All **6 / 6** engineering M10 capabilities in `progress/catalog.json`
are **100.00% complete** (whole-engine progress **73.34% / 178 of 246**
capabilities), plus `security.brave` step 1 (versioned Brave security
comparison, automated `security_matrix` gate, and refreshed M10 external
review packet).

## External dependencies rescheduled at closing

Following the M7 and M8 completion review precedent
([2026-11-23-m8-completion.md](2026-11-23-m8-completion.md)), three capabilities
whose remaining step requires outside humans or physical non-VM hardware move
from M10 to M13 (`Desktop engine 1.0`) with all completed steps and `external`
descriptions intact (zero capabilities dropped; 246-capability denominator
unchanged; recorded in [PROGRESS.md](../PROGRESS.md)):

- `security.brave`: step 1 (Brave security comparison, automated
  `security_matrix` gate, and refreshed M10 external review packet) is complete;
  step 2 requires outside security reviewers.
- `compositor.parity`: byte-exact GPU/CPU parity and lavapipe frame-time gate
  run in CI; step 3 requires physical GPUs and hardware power counters.
- `a11y.acceptance`: automated AT-SPI, UI Automation, and NSAccessibility
  probes run on every desktop CI target; step 2 requires human screen-reader
  acceptance sessions (NVDA, Narrator, VoiceOver, Orca).

## Delivered M10 behavior

| Capability | Result | Records |
| --- | --- | --- |
| `security.privacy` | Default tracking-parameter stripping (20 trackers), `BounceTracker` redirect-chain clearance, `Sec-GPC: 1`, `strict-origin-when-cross-origin` referrer trimming, deterministic Canvas 2D pixel farbling (`farble_rgba`), bucketed `hardwareConcurrency`/`deviceMemory`, empty `plugins`/`mimeTypes`, `window`/`self.isSecureContext` + `[SecureContext]` gating (`TD-263`), `rustic-url` loopback parsing in `rustic-storage/src/sw.rs`, and `RALTSVC1` v1 `Alt-Svc` persistence (`TD-262`) | [ADR 0110](../adr/0110-default-privacy-and-antifingerprinting.md), `crates/rustic-net/tests/privacy.rs`, `crates/rustic-bindings/tests/privacy.rs`, `crates/rustic-cli/tests/security_matrix.rs` |
| `security.updates` | Ed25519-signed `UpdateManifest` verification (key rotation, revocation, anti-rollback sequence numbers, expiry, channel/target/HTTPS/size/SHA-256 checks), atomic staged apply + automatic rollback on failed smoke check, and incident response / disclosure runbook | [SECURITY.md](../../SECURITY.md), `crates/rustic-cli/src/updates.rs`, `crates/rustic-cli/tests/updates.rs` |
| `release.embedding` | Versioned `EMBEDDING_API_VERSION = 1` contract (`Embedder`, `EmbeddedDocument`, `EmbedderConfig`, `EmbeddingCapabilities`, `EmbedderError`, `!Send`/`!Sync` ownership, `Send + Sync` `CancellationToken`, deterministic event ordering, clean `shutdown()`), exercised by `rustic-cli` and standalone Host #2 `examples/embed_host.rs`; HTML/URL diagnostics via `rustic-base::DiagnosticLog` (`TD-15`); safe-Rust stale profile `LOCK` dead-owner PID reclamation (`TD-166`) | [ADR 0111](../adr/0111-embedding-api-contract.md), [EMBEDDING.md](../EMBEDDING.md), `crates/rustic-engine/tests/embedding_contract.rs`, `crates/rustic-storage/tests/profile.rs` |
| `release.compatibility` | Expanded versioned site corpus (`tests/corpus/`, 15 representative pages including `article_reader.html`, `ecommerce_form.html`, `spa_dashboard.html`; 12/12 headless passing) and unified 7-suite conformance gate (`tools/conformance_gate.py --check`) | [M10 conformance report](2026-12-01-m10-conformance-report.md), `tools/conformance_gate.py`, `tools/tests/test_conformance_gate.py` |
| `release.performance` | Deterministic M10 beta page pipeline latency/RSS, 24-cycle navigation soak & 0-byte post-GC plateau, and JS/Wasm throughput gates (`crates/rustic-cli/tests/beta_budgets.rs`) | [M10 performance report](2026-12-01-m10-performance-report.md), [PERFORMANCE.md](../PERFORMANCE.md#m10-beta-budgets) |
| `release.artifacts` | Bit-for-bit reproducible desktop `.tar.gz` packager (`SOURCE_DATE_EPOCH`, sorted normalized entries), CycloneDX 1.5 SBOM from `Cargo.lock`, `THIRD_PARTY_NOTICES.txt`, `SHA256SUMS`, and canonical update manifests | [RELEASING.md](../RELEASING.md), `tools/release_bundle.py`, `tools/tests/test_release_bundle.py` |
| `security.brave` (step 1) | Versioned Brave security & privacy comparison, 4-test `security_matrix` gate, and refreshed M10 external security review packet | [Brave comparison](2026-12-01-brave-security-comparison.md), [M10 external packet](2026-12-01-m10-external-review-packet.md) |

## Debt paid & schedule hygiene

Paid in M10:
- `TD-15` (HTML & URL parse diagnostics routed through `rustic-base::DiagnosticLog`)
- `TD-166` (safe-Rust stale profile `LOCK` dead-owner PID check & atomic reclamation)
- `TD-262` (`Alt-Svc` HTTP/3 snapshot persistence with CRC32 & corruption rejection)
- `TD-263` (`isSecureContext`, `[SecureContext]` gating, and `rustic-url` loopback parsing in `rustic-storage/src/sw.rs`)

Closed M9 and remaining M10 payoff schedule rows in [TECH_DEBT.md](../TECH_DEBT.md#payoff-schedule)
were cleanly rescheduled onto M11 (standards parity), M12 (performance
leadership), and M13 (desktop 1.0), resolving the open finding from
[2026-12-01-m9-review.md](2026-12-01-m9-review.md).

## Verification gate

All local and hosted CI checks pass on `feature` prior to merging to `main`:
- `cargo fmt --all -- --check`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `cargo test --locked --workspace --doc`
- `RUSTDOCFLAGS=-Dwarnings cargo doc --locked --workspace --no-deps`
- `python3 tools/check_repository.py`
- `python3 -m unittest discover -s tools/tests -p 'test_*.py'`
- `python3 tools/progress.py --check`
- `python3 tools/conformance_gate.py --check`
- `python3 tools/release_bundle.py --check-reproducible`
- `python3 tools/site_corpus.py --rustic target/debug/rustic`
- `python3 tools/run_wpt_web_tests.py --rustic target/debug/rustic`
- `cargo deny --locked check advisories licenses bans sources`
- `cargo +1.85.0 check --locked --workspace --all-targets`
- Hosted GitHub Actions `CI` aggregate green on `feature`
