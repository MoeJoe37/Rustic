# ADR 0123: Post-Quantum TLS 1.3 Key Exchange (FIPS 203 ML-KEM / `X25519MLKEM768`)

- **Status:** Accepted for P2 (`web.pq_tls`)
- **Date:** 2026-12-07
- **Decides:** How Rustic implements standardized post-quantum hybrid TLS 1.3 key exchange across all target platforms (Windows, macOS, Linux, Android, iOS, 32-bit, ARM64, RISC-V, big-endian) without adding unreviewed native C/assembly dependencies.

## Context

`docs/SECURITY.md` and `docs/ROADMAP.md` §16 require Rustic to negotiate standardized NIST **FIPS 203 ML-KEM** hybrid key exchange (`X25519MLKEM768`, IANA named group `0x11EC`, `draft-ietf-tls-ecdhe-mlkem`) on TLS 1.3 connections by default, with automatic classical fallback (`X25519`, `secp256r1`, `secp384r1`) for peers that do not support hybrid post-quantum key shares.

Rustic's TLS adapter ([`rustic_net::tls`](../../crates/rustic-net/src/tls.rs), ADR 0051) uses `rustls` 0.23 with the `ring` crypto provider. `ring` 0.17 does not ship ML-KEM, while switching to `aws-lc-rs` would pull a large C/CMake/assembly toolchain across every CI architecture and mobile target. `rustls` 0.23 exposes the [`SupportedKxGroup`](https://docs.rs/rustls/0.23/rustls/crypto/trait.SupportedKxGroup.html) and [`ActiveKeyExchange`](https://docs.rs/rustls/0.23/rustls/crypto/trait.ActiveKeyExchange.html) traits, including `NamedGroup::X25519MLKEM768` (`0x11EC`) and `ActiveKeyExchange::hybrid_component()` for zero-HRR fallback to classical `X25519`.

## Decision

1. **Pure, safe-Rust FIPS 203 ML-KEM-768 in `rustic-net`:** Implement Keccak-f[1600] (`SHA3-256`, `SHA3-512`, `SHAKE-128`, `SHAKE-256`) and NIST FIPS 203 ML-KEM-768 (`KeyGen`, `Encaps`, `Decaps` with input validation and implicit rejection) in safe Rust (`unsafe_code = "forbid"`) in `crates/rustic-net/src/pq_tls.rs`. Use `ring`'s `SystemRandom` for all ephemeral randomness and `rustls::crypto::ring::kx_group::X25519` for the classical ECDHE component.
2. **Standardized wire format (`draft-ietf-tls-ecdhe-mlkem`):**
   - Named group: `NamedGroup::X25519MLKEM768` (`0x11EC`), TLS 1.3 only (`usable_for_version(TLSv1_3)`).
   - Client key share (`1216` bytes): `mlkem768_ek (1184) || x25519_pk (32)`.
   - Server key share (`1120` bytes): `mlkem768_ct (1088) || x25519_pk (32)`.
   - Combined shared secret (`64` bytes): `mlkem768_ss (32) || x25519_ss (32)`.
3. **Default-on with zero-HRR classical fallback:** `TlsConfig` uses `pq_tls::crypto_provider(true)` by default, offering `[X25519MLKEM768, X25519, SECP256R1, SECP384R1]`. Implementing `hybrid_component()` sends the classical `X25519` share alongside `X25519MLKEM768` so classical-only servers complete in 1 RTT without a HelloRetryRequest, while `secp256r1`-only servers negotiate cleanly via HRR. A policy switch (`TlsConfig::with_post_quantum(false)`) allows enterprise/compatibility fallback to classical-only groups.
4. **Zero new external crates:** Keeps the dependency graph, license surface, and cross-platform builds unchanged (including mobile and big-endian CI targets).

## Consequences

- Every `https://` and HTTP/3 QUIC connection in Rustic offers standardized `X25519MLKEM768` by default while remaining interoperable with classical TLS 1.3 and TLS 1.2 servers.
- Constant-time arithmetic (`ct_eq`, branchless conditional select for implicit rejection, fixed-iteration NTT/CBD loops) is enforced in safe Rust; hardware-accelerated ML-KEM remains an optional future optimization if profiling shows handshake overhead.
- Verified by NIST FIPS 203 / SHA3 KAT unit tests and end-to-end TLS 1.3 loopback handshakes (PQ-to-PQ, PQ-client-to-classical-server, classical-client-to-PQ-server, and HRR `secp256r1` fallback) in `crates/rustic-net/tests/pq_tls.rs`.
