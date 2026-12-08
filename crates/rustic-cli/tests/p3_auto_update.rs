//! Integration tests for `ship.auto_update`: scheduled check, Ed25519 manifest
//! verification, artifact download + SHA-256 verification, atomic replace,
//! up-to-date short-circuit, downgrade rejection, and automatic rollback.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use rustic_cli::updates::{
    AutoUpdateConfig, AutoUpdateOutcome, AutoUpdater, DEFAULT_BINARY_NAME, TrustStore,
    UPDATE_MANIFEST_FORMAT_VERSION, UpdateChannel, UpdateError, UpdateManifest, UpdateState,
    UpdateTransport,
};
use rustic_net::crypto::{SigningKey, sha256};

struct MockTransport {
    manifest_text: String,
    artifact: Vec<u8>,
    artifact_downloads: usize,
}

impl UpdateTransport for MockTransport {
    fn fetch_manifest(&mut self, _url: &str) -> Result<String, UpdateError> {
        Ok(self.manifest_text.clone())
    }

    fn fetch_artifact(&mut self, _url: &str, _expected_bytes: u64) -> Result<Vec<u8>, UpdateError> {
        self.artifact_downloads += 1;
        Ok(self.artifact.clone())
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rustic-p3-update-{label}-{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn signed_manifest(
    key: &SigningKey,
    version: &str,
    sequence: u64,
    artifact: &[u8],
    expires_unix: u64,
) -> String {
    let mut manifest = UpdateManifest {
        format_version: UPDATE_MANIFEST_FORMAT_VERSION,
        version: version.to_owned(),
        sequence,
        channel: UpdateChannel::Stable,
        target: "x86_64-unknown-linux-gnu".to_owned(),
        artifact_url: format!("https://updates.rusticbrowser.org/stable/{version}/rustic"),
        artifact_sha256: sha256(artifact),
        artifact_bytes: artifact.len() as u64,
        expires_unix,
        release_notes_url: format!("https://updates.rusticbrowser.org/notes/{version}"),
        key_id: "release-2026".to_owned(),
        signature: [0u8; 64],
    };
    manifest.sign_with(key);
    manifest.to_canonical_string()
}

#[test]
fn auto_updater_checks_downloads_verifies_applies_and_rolls_back_safely() {
    let root = temp_dir("flow");
    let install_dir = root.join("install");
    let staging_dir = root.join("staging");
    fs::create_dir_all(&install_dir).expect("install dir");
    fs::create_dir_all(&staging_dir).expect("staging dir");

    let binary_path = install_dir.join(DEFAULT_BINARY_NAME);
    fs::write(&binary_path, b"rustic-v0.1.0-binary").expect("seed v0.1.0");

    let key = SigningKey::from_seed(&[0x42; 32]).expect("signing key");
    let mut trust = TrustStore::new();
    trust
        .add_active_key("release-2026", key.public_key())
        .expect("trust key");

    let config = AutoUpdateConfig {
        manifest_url: "https://updates.rusticbrowser.org/stable/manifest.txt".to_owned(),
        check_interval_secs: 3600,
        install_dir: install_dir.clone(),
        staging_dir: staging_dir.clone(),
    };
    let state = UpdateState {
        installed_version: "0.1.0".to_owned(),
        installed_sequence: 1,
        channel: UpdateChannel::Stable,
        target: "x86_64-unknown-linux-gnu".to_owned(),
    };
    let mut updater = AutoUpdater::new(config, trust, state);

    // 1. Download, verify, and atomically apply signed v0.2.0 (sequence 2).
    let v2_bytes = b"rustic-v0.2.0-verified-binary".to_vec();
    let mut transport = MockTransport {
        manifest_text: signed_manifest(&key, "0.2.0", 2, &v2_bytes, 2_000_000_000),
        artifact: v2_bytes.clone(),
        artifact_downloads: 0,
    };
    let outcome = updater
        .check_and_apply(&mut transport, 1_800_000_000, false, |path| {
            let content = fs::read(path).map_err(|e| e.to_string())?;
            if content == b"rustic-v0.2.0-verified-binary" {
                Ok(())
            } else {
                Err("unexpected binary".into())
            }
        })
        .expect("apply v0.2.0");
    assert!(matches!(outcome, AutoUpdateOutcome::Applied(_)));
    assert_eq!(updater.state().installed_version, "0.2.0");
    assert_eq!(updater.state().installed_sequence, 2);
    assert_eq!(fs::read(&binary_path).unwrap(), v2_bytes);

    // 2. Before check_interval_secs elapses, scheduled check returns NotDue.
    let not_due = updater
        .check_and_apply(&mut transport, 1_800_000_100, false, |_| Ok(()))
        .expect("not due");
    assert!(matches!(not_due, AutoUpdateOutcome::NotDue { .. }));

    // 3. Forced check when already at sequence 2 returns UpToDate without downloading artifact.
    let before_downloads = transport.artifact_downloads;
    let up_to_date = updater
        .check_and_apply(&mut transport, 1_800_000_200, true, |_| Ok(()))
        .expect("up to date");
    assert_eq!(
        up_to_date,
        AutoUpdateOutcome::UpToDate {
            version: "0.2.0".to_owned(),
            sequence: 2,
        }
    );
    assert_eq!(transport.artifact_downloads, before_downloads);

    // 4. Downgrade to sequence 1 is rejected with RollbackDetected.
    let v1_bytes = b"rustic-v0.1.0-binary".to_vec();
    let mut downgrade_transport = MockTransport {
        manifest_text: signed_manifest(&key, "0.1.0", 1, &v1_bytes, 2_000_000_000),
        artifact: v1_bytes,
        artifact_downloads: 0,
    };
    assert_eq!(
        updater.check_and_apply(&mut downgrade_transport, 1_800_010_000, true, |_| Ok(())),
        Err(UpdateError::RollbackDetected {
            manifest_sequence: 1,
            installed_sequence: 2,
        })
    );

    // 5. Smoke-check failure on v0.3.0 automatically rolls back to v0.2.0.
    let v3_bytes = b"rustic-v0.3.0-broken-binary".to_vec();
    let mut v3_transport = MockTransport {
        manifest_text: signed_manifest(&key, "0.3.0", 3, &v3_bytes, 2_000_000_000),
        artifact: v3_bytes,
        artifact_downloads: 0,
    };
    let smoke_err = updater.check_and_apply(&mut v3_transport, 1_800_020_000, true, |_| {
        Err("smoke test failed".into())
    });
    assert!(matches!(
        smoke_err,
        Err(UpdateError::SmokeCheckFailed {
            rolled_back: true,
            ..
        })
    ));
    assert_eq!(updater.state().installed_version, "0.2.0");
    assert_eq!(fs::read(&binary_path).unwrap(), v2_bytes);

    let _ = fs::remove_dir_all(&root);
}
