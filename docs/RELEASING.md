# Releasing Rustic

This guide documents Rustic's reproducible desktop release process, CycloneDX
1.5 SBOM generation, offline Ed25519 manifest signing, upgrade/rollback smoke
verification, and emergency security hotfix procedure.

## Release Preconditions

Before cutting any `beta` or `stable` release, every workspace and conformance
gate must pass from a clean checkout:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo test --locked --workspace --doc
RUSTDOCFLAGS=-Dwarnings cargo doc --locked --workspace --no-deps
cargo deny --locked check advisories licenses bans sources
python3 tools/check_repository.py
python3 -m unittest discover -s tools/tests -p 'test_*.py'
python3 tools/conformance_gate.py --check
```

## Reproducible Build and Packaging

Rustic desktop archives are built deterministically so independent verifiers
can reproduce the exact `.tar.gz` SHA-256 digest from the tagged commit.

1. Pin `SOURCE_DATE_EPOCH` to the release commit timestamp:

   ```sh
   export SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
   ```

2. Build the release binary with locked dependencies:

   ```sh
   cargo build --locked --release -p rustic-cli --bin rustic
   ```

3. Package the reproducible archive, CycloneDX 1.5 SBOM (`sbom.cdx.json`),
   aggregated third-party notices (`THIRD_PARTY_NOTICES.txt`), deterministic
   build metadata (`build-metadata.json`), `SHA256SUMS`, and canonical
   `update-manifest.txt`:

   ```sh
   python3 tools/release_bundle.py \
     --version 0.2.0-beta.1 \
     --target x86_64-unknown-linux-gnu \
     --channel beta \
     --sequence 2 \
     --source-date-epoch "$SOURCE_DATE_EPOCH" \
     --base-url https://releases.rustic.example/beta \
     --key-id release-2026-q4 \
     --binary target/release/rustic \
     --output-dir artifacts/release
   ```

4. Verify bit-for-bit reproducibility by running the built-in double-build
   check:

   ```sh
   python3 tools/release_bundle.py \
     --version 0.2.0-beta.1 \
     --target x86_64-unknown-linux-gnu \
     --channel beta \
     --sequence 2 \
     --source-date-epoch "$SOURCE_DATE_EPOCH" \
     --binary target/release/rustic \
     --check-reproducible
   ```

   [`tools/release_bundle.py`](../tools/release_bundle.py) normalizes tar entry
   order, `mtime = SOURCE_DATE_EPOCH`, `uid = 0`, `gid = 0`, empty `uname`/
   `gname`, file modes (`0755` for executables, `0644` for data), and gzip
   header `mtime = 0`.

## CycloneDX 1.5 SBOM and License Notices

- `sbom.cdx.json` is generated directly from [`Cargo.lock`](../Cargo.lock) and
  lists every workspace and third-party crate with `purl`
  (`pkg:cargo/<name>@<version>`), source classification, and SHA-256 checksum
  from `Cargo.lock`.
- `THIRD_PARTY_NOTICES.txt` deterministically concatenates every license notice
  under `third_party/licenses/` in sorted filename order.

## Offline Ed25519 Signing and Update Manifest Publishing

Release signing keys live offline and are never stored in CI or the repository.

1. Compute the domain-separated canonical unsigned payload (`rustic-update-v1\n`
   prefix followed by the canonical `key=value` fields defined in
   [`crates/rustic-cli/src/updates.rs`](../crates/rustic-cli/src/updates.rs)).
2. Sign those bytes offline with the active release Ed25519 signing key to
   obtain the 128-character lowercase `signature_hex`.
3. Re-emit `update-manifest.txt` with `--signature-hex <HEX>` (or insert the
   verified `signature_hex` line) and confirm it parses and verifies via
   `rustic_cli::updates::verify_update`.
4. Publish the `.tar.gz`, `sbom.cdx.json`, `THIRD_PARTY_NOTICES.txt`,
   `build-metadata.json`, `SHA256SUMS`, and signed `update-manifest.txt` over
   HTTPS only.

## Upgrade, Migration, and Rollback Smoke Verification

Every release candidate must pass staged apply and rollback checks before
promotion:

- Verify `UpdateManifest::parse` and `verify_update` accept the signed manifest
  for the target channel/triple and reject downgraded `sequence` numbers,
  expired timestamps, non-HTTPS URLs, revoked keys, and tampered bytes.
- Verify `stage_and_apply_update` stages the artifact, re-hashes it on disk,
  backs up the prior binary, atomically swaps the installed binary, runs the
  post-install smoke check, and automatically restores the previous binary if
  the smoke check fails.

## Key Rotation and Emergency Hotfix Procedure

- **Planned key rotation**: Ship a release that registers the next public key
  with `TrustStore::add_staged_key` at least one release cycle before signing
  manifests with the new `key_id`. After transition, promote the new key and
  retire or revoke the old key.
- **Incident hotfix**: Follow the incident response runbook in
  [`SECURITY.md`](../SECURITY.md). Bump the monotonic `sequence` strictly
  above the latest published sequence, build reproducibly, run
  `python3 tools/conformance_gate.py --check`, sign offline with an unrevoked
  key, and publish the hotfix manifest and advisory.
