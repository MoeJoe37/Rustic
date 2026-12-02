# ADR 0112 — Encrypted Media Extensions (Clear Key) and proprietary CDM decision

Date: 2026-12-02
Status: Accepted for M11

## Context

M11 requires Encrypted Media Extensions (`media.eme`) with Clear Key support and
a documented Content Decryption Module (CDM) decision
([ROADMAP.md](../ROADMAP.md#14-m11--web-platform-parity)). Proprietary CDMs
(Widevine, PlayReady, FairPlay) are closed-source binaries subject to vendor
eligibility, commercial licensing agreements, and host-verified binary
attestation (VMP/DRM sandboxing). Rustic's repository rules prohibit bundling
unreviewed or proprietary closed-source runtimes, and `PRODUCT.md` forbids
silently omitting or faking unsupported capabilities.

## Decision

1. **In-tree W3C Clear Key (`org.w3.clearkey`) in safe Rust:**
   - `rustic-codecs::media::ClearKeySession` implements bounded JWK Set parsing
     (RFC 7517 base64url symmetric `oct` keys with atomic failure rollback),
     16-byte Key ID (`kid`) lookup, and FIPS 197 AES-128-CTR CENC (`cenc`)
     subsample decryption verified against NIST SP 800-38A F.5.1 test vectors.
   - `rustic-bindings::page::media` exposes `navigator.requestMediaKeySystemAccess`,
     `MediaKeySystemAccess`, `MediaKeys`, `MediaKeySession`, and
     `MediaKeyStatusMap` for `"org.w3.clearkey"`.

2. **Proprietary CDMs (`com.widevine.alpha`, `com.microsoft.playready`, `com.apple.fps`) are explicitly vendor-gated:**
   - `rustic-codecs::media::evaluate_key_system` returns
     `KeySystemDecision::VendorGated` citing this ADR for proprietary key
     systems, and `navigator.requestMediaKeySystemAccess` rejects them cleanly
     with `NotSupportedError`.
   - No proprietary CDM binary, loader, or stub is shipped in Rustic. Any future
     vendor CDM integration must run in a dedicated isolated CDM process under a
     separate ADR covering licensing, sandbox confinement, update signing, and
     verified media path attestation.

## Alternatives considered

- **Stubbing Widevine/PlayReady key-system negotiation**: rejected because
  reporting `supported` without an actual licensed CDM breaks player fallback
  logic and violates Rustic's evidence honesty rules.
- **Bundling third-party CDM wrappers**: rejected due to vendor license
  restrictions, closed-source binary trust boundaries, and `AGENTS.md`
  dependency policy.

## Consequences

- W3C Clear Key EME flows work deterministically in safe Rust on all target
  platforms with zero external crypto dependencies beyond the repository's
  existing toolchain.
- Sites requiring Widevine, PlayReady, or FairPlay receive a standards-compliant
  `NotSupportedError` and can fall back to unencrypted or Clear Key streams.

## Validation

- `crates/rustic-codecs/tests/m11_media.rs`: FIPS 197 + NIST SP 800-38A F.5.1
  AES-128-CTR vectors, Clear Key JWK parse + CENC subsample decrypt round-trip,
  unknown KID / bad IV rejection, and `VendorGated` policy assertions.
- `crates/rustic-bindings/tests/m11_media_audio.rs`: JS Clear Key session
  lifecycle and proprietary CDM `NotSupportedError` checks.

## Revisit trigger

Revisit if Rustic signs an official vendor CDM licensing agreement (e.g.,
Widevine or FairPlay) and designs a dedicated sandboxed CDM host process for
release distributions.
