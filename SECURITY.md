# Security Policy

Rustic treats browser security, memory safety, process isolation, and
authenticated software updates as first-class release requirements. This
document defines how to report vulnerabilities, how Rustic triages and responds
to incidents, and how update signing keys are rotated or revoked.

## Supported Versions

| Channel / Version | Security Support | Notes |
| --- | --- | --- |
| `main` / latest `beta` release | Supported | Receives security fixes and signed update manifests |
| Older `beta` / `nightly` builds | Best effort | Upgrade to the latest monotonic update sequence |

Once `1.0` ships, the current `stable` and `beta` channels receive full security
support with signed out-of-band hotfixes when required.

## Reporting a Vulnerability

**Do not open a public GitHub issue for an undisclosed security vulnerability.**

Report vulnerabilities privately through one of the following channels:

1. **GitHub Private Security Advisories**: use the repository's *Security ->
   Advisories -> Report a vulnerability* workflow.
2. **Direct maintainer contact**: if private advisories are unavailable, send an
   encrypted report to the security contact listed in the repository profile.

Please include:

- Affected component or crate (for example `rustic-html`, `rustic-js`,
  `rustic-net`, `rustic-sandbox`, `rustic-cli`).
- Minimal reproduction input (HTML/CSS/JS/Wasm/network trace) and exact command
  or build flags.
- Target OS, architecture, and commit SHA or release version.
- Assessment of impact (sandbox escape, memory corruption, origin bypass,
  update verification bypass, denial of service).

## Severity Classification and Triage SLAs

| Severity | Examples | Initial Acknowledgement | Triage & Reproduction | Target Fix / Hotfix |
| --- | --- | --- | --- | --- |
| **Critical** | Sandbox escape, remote code execution, update signature/rollback bypass, cross-origin credential theft | <= 24 hours | <= 48 hours | <= 7 days (out-of-band release) |
| **High** | Same-origin policy bypass, CSP/CORS bypass, privilege escalation in broker/IPC, TLS validation bypass | <= 48 hours | <= 5 business days | <= 14 days |
| **Medium** | Deterministic crash/panic in renderer on untrusted input, resource-budget bypass causing OOM, spoofing in browser chrome | <= 3 business days | <= 10 business days | Next scheduled release (<= 30 days) |
| **Low** | Hardening gaps without exploit path, non-security-boundary info leaks, minor DoS | <= 5 business days | <= 15 business days | Standard release cycle |

## Coordinated Disclosure

- Rustic follows a **90-day coordinated disclosure window** from initial report
  receipt (or shorter when a fix is released earlier and users have had time to
  update).
- For actively exploited vulnerabilities, Rustic expedites a signed emergency
  update and publishes a security advisory once the patched build is available
  on the update channel.
- Reporters are credited in the advisory and release notes unless they prefer
  anonymity.

## Incident Response Runbook

When a Critical or High security incident is confirmed:

1. **Contain**: Confirm scope, affected platforms, and whether a signing key or
   build infrastructure is implicated. If an update signing key is suspected
   compromised, immediately execute key revocation (below).
2. **Reproduce & Minimize**: Convert the report into a deterministic regression
   test in the owning crate (never checking in live exploit payloads against
   third-party services).
3. **Fix & Verify**: Implement the fix without weakening budgets, sandboxing, or
   `unsafe_code = "forbid"`. Run the full workspace test suite, conformance gate
   ([`tools/conformance_gate.py`](tools/conformance_gate.py)), and reproducible
   artifact check ([`tools/release_bundle.py`](tools/release_bundle.py)).
4. **Cut Emergency Release**: Increment the monotonic update `sequence`, build
   reproducible artifacts with a pinned `SOURCE_DATE_EPOCH`, sign the canonical
   update manifest offline, and verify staged apply + smoke-check rollback.
5. **Publish & Disclose**: Publish the signed manifest, CycloneDX SBOM, and
   security advisory with CVE/GHSA identifiers and upgrade guidance.
6. **Post-Incident Review**: Record root cause, missing invariants, and new
   fuzz/regression coverage.

## Update Signing Key Rotation and Revocation

Rustic authenticates desktop updates using Ed25519 signatures over domain-
separated canonical manifests (`rustic-update-v1\n`) verified by
[`crates/rustic-cli/src/updates.rs`](crates/rustic-cli/src/updates.rs).

- **Dual-key staged rotation**: Before retiring an active signing key, the next
  public key is added to `TrustStore` as a staged key (`add_staged_key`) in an
  earlier signed release. Once the fleet trusts both keys, releases switch to
  the new `key_id` and promote it (`promote_staged_key`).
- **Emergency revocation**: If a signing key is compromised, ship an emergency
  release signed by the unaffected staged/backup key that adds the compromised
  `key_id` to the revocation list (`revoke_key`). Revoked keys are checked
  before active or staged keys and cannot be re-trusted.
- **Anti-rollback and expiry**: Every manifest carries a strictly increasing
  `sequence` number and an `expires_unix` timestamp so an attacker cannot replay
  older signed manifests or freeze clients on a vulnerable build.

See [`docs/RELEASING.md`](docs/RELEASING.md) for the step-by-step release
signing and verification workflow.
