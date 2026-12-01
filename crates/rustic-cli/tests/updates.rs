//! Integration and negative security tests for authenticated updates
//! (`security.updates`, `release.artifacts`).

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use rustic_cli::updates::{
    DEFAULT_BINARY_NAME, MAX_UPDATE_ARTIFACT_BYTES, MAX_UPDATE_MANIFEST_BYTES, TrustStore,
    UPDATE_MANIFEST_FORMAT_VERSION, UpdateChannel, UpdateError, UpdateManifest, UpdateState,
    stage_and_apply_update, verify_update,
};
use rustic_net::crypto::{SIGNATURE_LEN, SigningKey, sha256};

fn test_key(seed_byte: u8) -> SigningKey {
    SigningKey::from_seed(&[seed_byte; 32]).expect("deterministic test Ed25519 key")
}

fn default_state() -> UpdateState {
    UpdateState {
        installed_version: "0.1.0".to_owned(),
        installed_sequence: 10,
        channel: UpdateChannel::Beta,
        target: "x86_64-unknown-linux-gnu".to_owned(),
    }
}

fn signed_manifest(
    artifact: &[u8],
    key_id: &str,
    key: &SigningKey,
    sequence: u64,
    expires_unix: u64,
) -> UpdateManifest {
    let mut manifest = UpdateManifest {
        format_version: UPDATE_MANIFEST_FORMAT_VERSION,
        version: "0.2.0-beta.1".to_owned(),
        sequence,
        channel: UpdateChannel::Beta,
        target: "x86_64-unknown-linux-gnu".to_owned(),
        artifact_url: "https://releases.rustic.example/beta/rustic-0.2.0-beta.1.tar.gz".to_owned(),
        artifact_sha256: sha256(artifact),
        artifact_bytes: u64::try_from(artifact.len()).expect("artifact length fits u64"),
        expires_unix,
        release_notes_url: "https://releases.rustic.example/notes/0.2.0-beta.1".to_owned(),
        key_id: key_id.to_owned(),
        signature: [0u8; SIGNATURE_LEN],
    };
    manifest.sign_with(key);
    manifest
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "rustic-updates-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn valid_signed_update_and_canonical_round_trip_succeed() {
    let artifact = b"ELF-mock-rustic-binary-v0.2.0";
    let key = test_key(1);
    let manifest = signed_manifest(artifact, "release-2026-q4", &key, 11, 2_000_000_000);

    let canonical = manifest.to_canonical_string();
    let parsed = UpdateManifest::parse(&canonical).expect("canonical manifest parses");
    assert_eq!(parsed, manifest);

    let mut store = TrustStore::new();
    store
        .add_active_key("release-2026-q4", key.public_key())
        .expect("add active key");

    let verified = verify_update(&parsed, artifact, &store, &default_state(), 1_900_000_000)
        .expect("valid update verifies");
    assert_eq!(verified.manifest().version, "0.2.0-beta.1");
    assert_eq!(verified.manifest().sequence, 11);
    assert_eq!(verified.artifact_bytes(), artifact);
    assert_eq!(verified.artifact_sha256(), &sha256(artifact));
}

#[test]
fn key_rotation_accepts_staged_key_and_revocation_rejects_old_key() {
    let artifact = b"rustic-rotated-release-binary";
    let old_key = test_key(2);
    let next_key = test_key(3);

    let mut store = TrustStore::new();
    store
        .add_active_key("key-2026-a", old_key.public_key())
        .expect("add active key");
    store
        .add_staged_key("key-2026-b", next_key.public_key())
        .expect("add staged next key");

    // A manifest signed by the staged next key verifies before promotion.
    let next_manifest = signed_manifest(artifact, "key-2026-b", &next_key, 12, 2_000_000_000);
    verify_update(
        &next_manifest,
        artifact,
        &store,
        &default_state(),
        1_900_000_000,
    )
    .expect("staged rotation key verifies");

    // Promote next key and revoke old key.
    store
        .promote_staged_key("key-2026-b")
        .expect("promote staged key");
    store.revoke_key("key-2026-a");
    assert!(store.is_revoked("key-2026-a"));

    // Old key is now rejected as RevokedKey even with a valid signature.
    let old_manifest = signed_manifest(artifact, "key-2026-a", &old_key, 13, 2_000_000_000);
    let err = verify_update(
        &old_manifest,
        artifact,
        &store,
        &default_state(),
        1_900_000_000,
    )
    .expect_err("revoked key must be rejected");
    assert_eq!(err, UpdateError::RevokedKey("key-2026-a".to_owned()));

    // Attempting to re-add a revoked key also fails.
    assert_eq!(
        store.add_active_key("key-2026-a", old_key.public_key()),
        Err(UpdateError::RevokedKey("key-2026-a".to_owned()))
    );

    // Unknown key is rejected.
    let unknown_manifest = signed_manifest(artifact, "key-unknown", &next_key, 14, 2_000_000_000);
    let err = verify_update(
        &unknown_manifest,
        artifact,
        &store,
        &default_state(),
        1_900_000_000,
    )
    .expect_err("unknown key must be rejected");
    assert_eq!(err, UpdateError::UnknownKey("key-unknown".to_owned()));
}

#[test]
fn tampered_manifest_or_artifact_is_rejected() {
    let artifact = b"authentic-binary-payload";
    let key = test_key(4);
    let mut store = TrustStore::new();
    store
        .add_active_key("k1", key.public_key())
        .expect("add key");

    // Tamper manifest field after signing.
    let mut tampered_manifest = signed_manifest(artifact, "k1", &key, 11, 2_000_000_000);
    tampered_manifest.version = "0.2.1".to_owned();
    let err = verify_update(
        &tampered_manifest,
        artifact,
        &store,
        &default_state(),
        1_900_000_000,
    )
    .expect_err("tampered manifest must fail signature check");
    assert_eq!(err, UpdateError::InvalidSignature);

    // Tamper artifact bytes (same length, different content).
    let valid_manifest = signed_manifest(artifact, "k1", &key, 11, 2_000_000_000);
    let mut altered = artifact.to_vec();
    altered[0] ^= 0xff;
    let err = verify_update(
        &valid_manifest,
        &altered,
        &store,
        &default_state(),
        1_900_000_000,
    )
    .expect_err("tampered artifact must fail SHA-256 check");
    assert!(matches!(err, UpdateError::ArtifactDigestMismatch { .. }));

    // Truncated artifact fails size check.
    let err = verify_update(
        &valid_manifest,
        &artifact[..artifact.len() - 1],
        &store,
        &default_state(),
        1_900_000_000,
    )
    .expect_err("truncated artifact must fail size check");
    assert!(matches!(err, UpdateError::ArtifactSizeMismatch { .. }));
}

#[test]
fn rollback_expiry_channel_target_url_and_size_invariants_are_enforced() {
    let artifact = b"policy-check-binary";
    let key = test_key(5);
    let mut store = TrustStore::new();
    store
        .add_active_key("k1", key.public_key())
        .expect("add key");
    let state = default_state();

    // Anti-rollback: equal sequence rejected.
    let same_seq = signed_manifest(
        artifact,
        "k1",
        &key,
        state.installed_sequence,
        2_000_000_000,
    );
    assert_eq!(
        verify_update(&same_seq, artifact, &store, &state, 1_900_000_000),
        Err(UpdateError::RollbackDetected {
            manifest_sequence: 10,
            installed_sequence: 10,
        })
    );

    // Anti-rollback: older sequence rejected.
    let older_seq = signed_manifest(artifact, "k1", &key, 9, 2_000_000_000);
    assert_eq!(
        verify_update(&older_seq, artifact, &store, &state, 1_900_000_000),
        Err(UpdateError::RollbackDetected {
            manifest_sequence: 9,
            installed_sequence: 10,
        })
    );

    // Expiry: now_unix > expires_unix rejected; exact boundary allowed.
    let m = signed_manifest(artifact, "k1", &key, 11, 1_900_000_000);
    assert!(verify_update(&m, artifact, &store, &state, 1_900_000_000).is_ok());
    assert_eq!(
        verify_update(&m, artifact, &store, &state, 1_900_000_001),
        Err(UpdateError::Expired {
            expires_unix: 1_900_000_000,
            now_unix: 1_900_000_001,
        })
    );

    // Channel mismatch rejected.
    let mut wrong_channel = signed_manifest(artifact, "k1", &key, 11, 2_000_000_000);
    wrong_channel.channel = UpdateChannel::Nightly;
    wrong_channel.sign_with(&key);
    assert_eq!(
        verify_update(&wrong_channel, artifact, &store, &state, 1_900_000_000),
        Err(UpdateError::ChannelMismatch {
            expected: UpdateChannel::Beta,
            actual: UpdateChannel::Nightly,
        })
    );

    // Target triple mismatch rejected.
    let mut wrong_target = signed_manifest(artifact, "k1", &key, 11, 2_000_000_000);
    wrong_target.target = "aarch64-apple-darwin".to_owned();
    wrong_target.sign_with(&key);
    assert_eq!(
        verify_update(&wrong_target, artifact, &store, &state, 1_900_000_000),
        Err(UpdateError::TargetMismatch {
            expected: "x86_64-unknown-linux-gnu".to_owned(),
            actual: "aarch64-apple-darwin".to_owned(),
        })
    );

    // Non-HTTPS artifact_url rejected.
    let mut insecure_artifact = signed_manifest(artifact, "k1", &key, 11, 2_000_000_000);
    insecure_artifact.artifact_url = "http://releases.rustic.example/rustic.tar.gz".to_owned();
    insecure_artifact.sign_with(&key);
    assert_eq!(
        verify_update(&insecure_artifact, artifact, &store, &state, 1_900_000_000),
        Err(UpdateError::InsecureUrl {
            field: "artifact_url",
        })
    );

    // Non-HTTPS release_notes_url rejected.
    let mut insecure_notes = signed_manifest(artifact, "k1", &key, 11, 2_000_000_000);
    insecure_notes.release_notes_url = "file:///etc/passwd".to_owned();
    insecure_notes.sign_with(&key);
    assert_eq!(
        verify_update(&insecure_notes, artifact, &store, &state, 1_900_000_000),
        Err(UpdateError::InsecureUrl {
            field: "release_notes_url",
        })
    );

    // Oversized artifact rejected before signature verification.
    let mut oversized = signed_manifest(artifact, "k1", &key, 11, 2_000_000_000);
    oversized.artifact_bytes = MAX_UPDATE_ARTIFACT_BYTES + 1;
    oversized.sign_with(&key);
    assert_eq!(
        verify_update(&oversized, artifact, &store, &state, 1_900_000_000),
        Err(UpdateError::ArtifactTooLarge {
            bytes: MAX_UPDATE_ARTIFACT_BYTES + 1,
            max: MAX_UPDATE_ARTIFACT_BYTES,
        })
    );

    // Oversized manifest text rejected by parser.
    let huge_text = "a".repeat(MAX_UPDATE_MANIFEST_BYTES + 1);
    assert_eq!(
        UpdateManifest::parse(&huge_text),
        Err(UpdateError::ManifestTooLarge {
            len: MAX_UPDATE_MANIFEST_BYTES + 1,
            max: MAX_UPDATE_MANIFEST_BYTES,
        })
    );
}

#[test]
fn staged_apply_installs_atomically_and_rolls_back_on_failed_smoke_check() {
    let root = temp_dir("staged-apply");
    let staging = root.join("staging");
    let install = root.join("install");
    fs::create_dir_all(&install).expect("create install dir");

    let binary_path = install.join(DEFAULT_BINARY_NAME);
    let old_binary = b"rustic-v0.1.0-known-good";
    fs::write(&binary_path, old_binary).expect("seed previous binary");

    let new_binary = b"rustic-v0.2.0-candidate";
    let key = test_key(6);
    let mut store = TrustStore::new();
    store
        .add_active_key("release-key", key.public_key())
        .expect("add key");
    let manifest = signed_manifest(new_binary, "release-key", &key, 11, 2_000_000_000);
    let verified = verify_update(
        &manifest,
        new_binary,
        &store,
        &default_state(),
        1_900_000_000,
    )
    .expect("verify update");

    // 1. Failed smoke check must automatically restore the previous binary.
    let err = stage_and_apply_update(&staging, &install, &verified, |installed| {
        assert_eq!(fs::read(installed).expect("read candidate"), new_binary);
        Err("smoke test exited with status 1".to_owned())
    })
    .expect_err("failed smoke check must fail update");
    assert_eq!(
        err,
        UpdateError::SmokeCheckFailed {
            detail: "smoke test exited with status 1".to_owned(),
            rolled_back: true,
        }
    );
    assert_eq!(
        fs::read(&binary_path).expect("read restored binary"),
        old_binary,
        "previous binary must be restored bit-for-bit after smoke failure"
    );

    // 2. Passing smoke check commits the new binary and records the backup.
    let report = stage_and_apply_update(&staging, &install, &verified, |installed| {
        if fs::read(installed).map_err(|e| e.to_string())? == new_binary {
            Ok(())
        } else {
            Err("unexpected binary contents".to_owned())
        }
    })
    .expect("passing smoke check commits update");

    assert_eq!(report.installed_path, binary_path);
    assert_eq!(report.version, "0.2.0-beta.1");
    assert_eq!(report.sequence, 11);
    let backup = report.backup_path.expect("backup path recorded");
    assert_eq!(fs::read(&backup).expect("read backup"), old_binary);
    assert_eq!(fs::read(&binary_path).expect("read new binary"), new_binary);

    let _ = fs::remove_dir_all(&root);
}
