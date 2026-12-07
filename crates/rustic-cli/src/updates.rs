//! Authenticated update verification, key rotation, and atomic staged apply
//! (`security.updates`, `release.artifacts`).
//!
//! An update is accepted only after its manifest and artifact satisfy every
//! security invariant:
//! - canonical manifest format and size cap,
//! - strict `https://` artifact and release-notes URLs,
//! - bounded artifact size and exact SHA-256 digest match,
//! - active or staged-rotation Ed25519 key that is not revoked,
//! - valid Ed25519 signature over domain-separated canonical unsigned bytes,
//! - non-expired timestamp,
//! - strictly increasing monotonic sequence number (anti-rollback),
//! - matching release channel and target triple.
//!
//! [`stage_and_apply_update`] writes the verified payload into a staging
//! directory, re-checks its SHA-256 on disk, backs up any existing binary,
//! atomically replaces the installed binary, runs a caller-supplied smoke
//! check, and automatically rolls back to the previous binary if the smoke
//! check fails.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use rustic_net::crypto::{
    PUBLIC_KEY_LEN, SIGNATURE_LEN, SigningKey, ed25519_verify, hex, parse_hex, sha256,
};

/// Current supported canonical update manifest format version.
pub const UPDATE_MANIFEST_FORMAT_VERSION: u32 = 1;

/// Domain-separation prefix prepended to canonical unsigned manifest bytes
/// before Ed25519 signing and verification.
pub const UPDATE_SIGNATURE_DOMAIN: &[u8] = b"rustic-update-v1\n";

/// Maximum accepted manifest size in bytes (64 KiB).
pub const MAX_UPDATE_MANIFEST_BYTES: usize = 64 * 1024;

/// Maximum accepted update artifact size in bytes (512 MiB).
pub const MAX_UPDATE_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

/// Default installed binary filename managed by [`stage_and_apply_update`].
pub const DEFAULT_BINARY_NAME: &str = if cfg!(windows) {
    "rustic.exe"
} else {
    "rustic"
};

/// Release channel for an update manifest or installation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum UpdateChannel {
    /// Production stable release channel.
    Stable,
    /// Pre-release beta channel.
    Beta,
    /// Automated nightly development channel.
    Nightly,
}

impl UpdateChannel {
    /// Canonical lowercase string representation used in manifests.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Nightly => "nightly",
        }
    }

    /// Parse a canonical channel string.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "stable" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            "nightly" => Some(Self::Nightly),
            _ => None,
        }
    }
}

impl fmt::Display for UpdateChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors returned while parsing, verifying, staging, or applying an update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateError {
    /// Manifest text exceeded [`MAX_UPDATE_MANIFEST_BYTES`].
    ManifestTooLarge {
        /// Actual manifest length in bytes.
        len: usize,
        /// Configured limit in bytes.
        max: usize,
    },
    /// Manifest text was syntactically invalid or missing required fields.
    MalformedManifest(String),
    /// Manifest declared an unsupported `format_version`.
    UnsupportedFormatVersion(u32),
    /// Manifest `version` is not a valid SemVer string.
    InvalidVersion(String),
    /// Manifest `target` is empty or contains invalid characters.
    InvalidTarget(String),
    /// Key identifier is empty, too long, or contains invalid characters.
    InvalidKeyId(String),
    /// A URL field was not a valid `https://` URL.
    InsecureUrl {
        /// Manifest field name (`artifact_url` or `release_notes_url`).
        field: &'static str,
    },
    /// Artifact size is zero.
    EmptyArtifact,
    /// Artifact size exceeded [`MAX_UPDATE_ARTIFACT_BYTES`].
    ArtifactTooLarge {
        /// Declared or observed size in bytes.
        bytes: u64,
        /// Maximum permitted size in bytes.
        max: u64,
    },
    /// Signing key identifier is present in the revocation list.
    RevokedKey(String),
    /// Signing key identifier is not present in the trust store.
    UnknownKey(String),
    /// Ed25519 signature did not verify over the canonical unsigned payload.
    InvalidSignature,
    /// Manifest expiration timestamp is in the past.
    Expired {
        /// Manifest `expires_unix` timestamp.
        expires_unix: u64,
        /// Current verification timestamp.
        now_unix: u64,
    },
    /// Manifest sequence number is not strictly greater than the installed one.
    RollbackDetected {
        /// Sequence number in the candidate manifest.
        manifest_sequence: u64,
        /// Sequence number currently installed.
        installed_sequence: u64,
    },
    /// Manifest channel does not match the installed channel.
    ChannelMismatch {
        /// Channel configured on the installation.
        expected: UpdateChannel,
        /// Channel declared in the manifest.
        actual: UpdateChannel,
    },
    /// Manifest target triple does not match the installed target triple.
    TargetMismatch {
        /// Target triple configured on the installation.
        expected: String,
        /// Target triple declared in the manifest.
        actual: String,
    },
    /// Artifact byte length does not match `artifact_bytes` in the manifest.
    ArtifactSizeMismatch {
        /// Expected byte length from the manifest.
        expected: u64,
        /// Actual byte length received.
        actual: u64,
    },
    /// Artifact SHA-256 digest does not match `artifact_sha256` in the manifest.
    ArtifactDigestMismatch {
        /// Expected lowercase hex SHA-256 from the manifest.
        expected: String,
        /// Computed lowercase hex SHA-256 of the artifact bytes.
        actual: String,
    },
    /// Staging or atomic installation failed before the smoke check ran.
    StagingFailed(String),
    /// Post-install smoke check failed and the installation was rolled back.
    SmokeCheckFailed {
        /// Failure detail returned by the smoke-check callback.
        detail: String,
        /// Whether the previous installation state was successfully restored.
        rolled_back: bool,
    },
    /// Post-install smoke check failed and rollback could not restore the prior state.
    RollbackFailed {
        /// Failure detail returned by the smoke-check callback.
        smoke_detail: String,
        /// Filesystem error encountered while restoring the backup.
        rollback_detail: String,
    },
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManifestTooLarge { len, max } => {
                write!(f, "update manifest is {len} bytes (maximum {max})")
            }
            Self::MalformedManifest(detail) => write!(f, "malformed update manifest: {detail}"),
            Self::UnsupportedFormatVersion(v) => {
                write!(f, "unsupported update manifest format version {v}")
            }
            Self::InvalidVersion(v) => write!(f, "invalid semantic version {v:?}"),
            Self::InvalidTarget(t) => write!(f, "invalid target triple {t:?}"),
            Self::InvalidKeyId(id) => write!(f, "invalid signing key id {id:?}"),
            Self::InsecureUrl { field } => {
                write!(f, "manifest field {field} must be a valid https:// URL")
            }
            Self::EmptyArtifact => write!(f, "update artifact must not be empty"),
            Self::ArtifactTooLarge { bytes, max } => {
                write!(f, "update artifact is {bytes} bytes (maximum {max})")
            }
            Self::RevokedKey(id) => write!(f, "update signing key {id:?} has been revoked"),
            Self::UnknownKey(id) => write!(f, "update signing key {id:?} is not trusted"),
            Self::InvalidSignature => write!(f, "update manifest Ed25519 signature is invalid"),
            Self::Expired {
                expires_unix,
                now_unix,
            } => write!(
                f,
                "update manifest expired at {expires_unix} (current time {now_unix})"
            ),
            Self::RollbackDetected {
                manifest_sequence,
                installed_sequence,
            } => write!(
                f,
                "update rollback rejected: manifest sequence {manifest_sequence} <= installed {installed_sequence}"
            ),
            Self::ChannelMismatch { expected, actual } => write!(
                f,
                "update channel mismatch: expected {expected}, got {actual}"
            ),
            Self::TargetMismatch { expected, actual } => write!(
                f,
                "update target mismatch: expected {expected}, got {actual}"
            ),
            Self::ArtifactSizeMismatch { expected, actual } => write!(
                f,
                "update artifact size mismatch: manifest declares {expected} bytes, got {actual}"
            ),
            Self::ArtifactDigestMismatch { expected, actual } => write!(
                f,
                "update artifact SHA-256 mismatch: expected {expected}, got {actual}"
            ),
            Self::StagingFailed(detail) => write!(f, "update staging failed: {detail}"),
            Self::SmokeCheckFailed {
                detail,
                rolled_back,
            } => write!(
                f,
                "update smoke check failed ({detail}); rolled_back={rolled_back}"
            ),
            Self::RollbackFailed {
                smoke_detail,
                rollback_detail,
            } => write!(
                f,
                "update smoke check failed ({smoke_detail}) and rollback failed ({rollback_detail})"
            ),
        }
    }
}

impl std::error::Error for UpdateError {}

/// Canonical signed update manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateManifest {
    /// Manifest schema version (must be [`UPDATE_MANIFEST_FORMAT_VERSION`]).
    pub format_version: u32,
    /// Release semantic version (`MAJOR.MINOR.PATCH[-pre][+build]`).
    pub version: String,
    /// Strictly monotonic anti-rollback sequence number.
    pub sequence: u64,
    /// Release channel (`stable`, `beta`, or `nightly`).
    pub channel: UpdateChannel,
    /// Target platform triple (e.g. `x86_64-unknown-linux-gnu`).
    pub target: String,
    /// HTTPS download URL for the update artifact.
    pub artifact_url: String,
    /// Expected SHA-256 digest of the update artifact.
    pub artifact_sha256: [u8; 32],
    /// Expected size of the update artifact in bytes.
    pub artifact_bytes: u64,
    /// Unix timestamp (seconds) after which the manifest must be rejected.
    pub expires_unix: u64,
    /// HTTPS URL for human-readable release notes.
    pub release_notes_url: String,
    /// Identifier of the Ed25519 key used for key rotation and revocation.
    pub key_id: String,
    /// Ed25519 signature over [`Self::unsigned_payload`].
    pub signature: [u8; SIGNATURE_LEN],
}

impl UpdateManifest {
    /// Serialize the domain-separated canonical unsigned bytes covered by the
    /// Ed25519 signature.
    pub fn unsigned_payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(512);
        out.extend_from_slice(UPDATE_SIGNATURE_DOMAIN);
        let body = format!(
            "format_version={}\n\
             version={}\n\
             sequence={}\n\
             channel={}\n\
             target={}\n\
             artifact_url={}\n\
             artifact_sha256={}\n\
             artifact_bytes={}\n\
             expires_unix={}\n\
             release_notes_url={}\n\
             key_id={}\n",
            self.format_version,
            self.version,
            self.sequence,
            self.channel.as_str(),
            self.target,
            self.artifact_url,
            hex(&self.artifact_sha256),
            self.artifact_bytes,
            self.expires_unix,
            self.release_notes_url,
            self.key_id,
        );
        out.extend_from_slice(body.as_bytes());
        out
    }

    /// Sign this manifest in place with `signing_key`.
    pub fn sign_with(&mut self, signing_key: &SigningKey) {
        let payload = self.unsigned_payload();
        self.signature = signing_key.sign(&payload);
    }

    /// Serialize the complete manifest (including `signature_hex`) in canonical
    /// `key=value` format.
    pub fn to_canonical_string(&self) -> String {
        format!(
            "format_version={}\n\
             version={}\n\
             sequence={}\n\
             channel={}\n\
             target={}\n\
             artifact_url={}\n\
             artifact_sha256={}\n\
             artifact_bytes={}\n\
             expires_unix={}\n\
             release_notes_url={}\n\
             key_id={}\n\
             signature_hex={}\n",
            self.format_version,
            self.version,
            self.sequence,
            self.channel.as_str(),
            self.target,
            self.artifact_url,
            hex(&self.artifact_sha256),
            self.artifact_bytes,
            self.expires_unix,
            self.release_notes_url,
            self.key_id,
            hex(&self.signature),
        )
    }

    /// Parse a canonical `key=value` update manifest.
    pub fn parse(text: &str) -> Result<Self, UpdateError> {
        if text.len() > MAX_UPDATE_MANIFEST_BYTES {
            return Err(UpdateError::ManifestTooLarge {
                len: text.len(),
                max: MAX_UPDATE_MANIFEST_BYTES,
            });
        }

        let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
        for (idx, raw_line) in text.lines().enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(UpdateError::MalformedManifest(format!(
                    "line {} missing '='",
                    idx + 1
                )));
            };
            if !is_known_manifest_key(key) {
                return Err(UpdateError::MalformedManifest(format!(
                    "unknown key {key:?} on line {}",
                    idx + 1
                )));
            }
            if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(UpdateError::MalformedManifest(format!(
                    "control character in field {key:?}"
                )));
            }
            if fields.insert(key, value).is_some() {
                return Err(UpdateError::MalformedManifest(format!(
                    "duplicate key {key:?}"
                )));
            }
        }

        let get = |key: &str| -> Result<&str, UpdateError> {
            fields
                .get(key)
                .copied()
                .ok_or_else(|| UpdateError::MalformedManifest(format!("missing key {key:?}")))
        };

        let format_version = get("format_version")?
            .parse::<u32>()
            .map_err(|_| UpdateError::MalformedManifest("invalid format_version".into()))?;
        if format_version != UPDATE_MANIFEST_FORMAT_VERSION {
            return Err(UpdateError::UnsupportedFormatVersion(format_version));
        }

        let version = get("version")?.to_owned();
        validate_semver(&version)?;

        let sequence = get("sequence")?
            .parse::<u64>()
            .map_err(|_| UpdateError::MalformedManifest("invalid sequence".into()))?;

        let channel_raw = get("channel")?;
        let channel = UpdateChannel::parse(channel_raw).ok_or_else(|| {
            UpdateError::MalformedManifest(format!("unknown channel {channel_raw:?}"))
        })?;

        let target = get("target")?.to_owned();
        validate_identifier(&target).map_err(|_| UpdateError::InvalidTarget(target.clone()))?;

        let artifact_url = get("artifact_url")?.to_owned();
        validate_https_url(&artifact_url, "artifact_url")?;

        let artifact_sha256 = parse_hex::<32>(get("artifact_sha256")?)
            .ok_or_else(|| UpdateError::MalformedManifest("invalid artifact_sha256 hex".into()))?;

        let artifact_bytes = get("artifact_bytes")?
            .parse::<u64>()
            .map_err(|_| UpdateError::MalformedManifest("invalid artifact_bytes".into()))?;
        validate_artifact_size(artifact_bytes)?;

        let expires_unix = get("expires_unix")?
            .parse::<u64>()
            .map_err(|_| UpdateError::MalformedManifest("invalid expires_unix".into()))?;

        let release_notes_url = get("release_notes_url")?.to_owned();
        validate_https_url(&release_notes_url, "release_notes_url")?;

        let key_id = get("key_id")?.to_owned();
        validate_identifier(&key_id).map_err(|_| UpdateError::InvalidKeyId(key_id.clone()))?;

        let signature = parse_hex::<SIGNATURE_LEN>(get("signature_hex")?)
            .ok_or_else(|| UpdateError::MalformedManifest("invalid signature_hex".into()))?;

        Ok(Self {
            format_version,
            version,
            sequence,
            channel,
            target,
            artifact_url,
            artifact_sha256,
            artifact_bytes,
            expires_unix,
            release_notes_url,
            key_id,
            signature,
        })
    }
}

/// Trust store for update manifest Ed25519 public keys with rotation and
/// revocation support.
#[derive(Clone, Debug, Default)]
pub struct TrustStore {
    active: BTreeMap<String, [u8; PUBLIC_KEY_LEN]>,
    staged_next: BTreeMap<String, [u8; PUBLIC_KEY_LEN]>,
    revoked: BTreeSet<String>,
}

impl TrustStore {
    /// Create an empty trust store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an active signing public key.
    pub fn add_active_key(
        &mut self,
        key_id: impl Into<String>,
        public_key: [u8; PUBLIC_KEY_LEN],
    ) -> Result<(), UpdateError> {
        let key_id = key_id.into();
        validate_identifier(&key_id).map_err(|_| UpdateError::InvalidKeyId(key_id.clone()))?;
        if self.revoked.contains(&key_id) {
            return Err(UpdateError::RevokedKey(key_id));
        }
        self.active.insert(key_id, public_key);
        Ok(())
    }

    /// Register a staged next-generation public key for seamless key rotation.
    pub fn add_staged_key(
        &mut self,
        key_id: impl Into<String>,
        public_key: [u8; PUBLIC_KEY_LEN],
    ) -> Result<(), UpdateError> {
        let key_id = key_id.into();
        validate_identifier(&key_id).map_err(|_| UpdateError::InvalidKeyId(key_id.clone()))?;
        if self.revoked.contains(&key_id) {
            return Err(UpdateError::RevokedKey(key_id));
        }
        self.staged_next.insert(key_id, public_key);
        Ok(())
    }

    /// Promote a staged key to active. Returns `Err(UpdateError::UnknownKey)` if
    /// the key is not currently staged.
    pub fn promote_staged_key(&mut self, key_id: &str) -> Result<(), UpdateError> {
        if self.revoked.contains(key_id) {
            return Err(UpdateError::RevokedKey(key_id.to_owned()));
        }
        let Some(public_key) = self.staged_next.remove(key_id) else {
            return Err(UpdateError::UnknownKey(key_id.to_owned()));
        };
        self.active.insert(key_id.to_owned(), public_key);
        Ok(())
    }

    /// Permanently revoke `key_id`, removing it from both active and staged
    /// key sets.
    pub fn revoke_key(&mut self, key_id: impl Into<String>) {
        let key_id = key_id.into();
        self.active.remove(&key_id);
        self.staged_next.remove(&key_id);
        self.revoked.insert(key_id);
    }

    /// Whether `key_id` is in the revocation list.
    pub fn is_revoked(&self, key_id: &str) -> bool {
        self.revoked.contains(key_id)
    }

    /// Look up a trusted public key by `key_id`, checking revocations first.
    pub fn lookup_key(&self, key_id: &str) -> Result<[u8; PUBLIC_KEY_LEN], UpdateError> {
        if self.revoked.contains(key_id) {
            return Err(UpdateError::RevokedKey(key_id.to_owned()));
        }
        if let Some(key) = self.active.get(key_id) {
            return Ok(*key);
        }
        if let Some(key) = self.staged_next.get(key_id) {
            return Ok(*key);
        }
        Err(UpdateError::UnknownKey(key_id.to_owned()))
    }
}

/// Currently installed binary metadata used to enforce channel, target, and
/// anti-rollback policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateState {
    /// Currently installed semantic version.
    pub installed_version: String,
    /// Currently installed monotonic sequence number.
    pub installed_sequence: u64,
    /// Release channel subscribed to by this installation.
    pub channel: UpdateChannel,
    /// Target triple of this installation.
    pub target: String,
}

/// Cryptographically verified update ready to be staged and applied.
///
/// Can only be constructed by [`verify_update`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedUpdate {
    manifest: UpdateManifest,
    artifact_bytes: Vec<u8>,
}

impl VerifiedUpdate {
    /// The verified manifest.
    pub fn manifest(&self) -> &UpdateManifest {
        &self.manifest
    }

    /// The verified artifact payload bytes.
    pub fn artifact_bytes(&self) -> &[u8] {
        &self.artifact_bytes
    }

    /// The verified SHA-256 digest of the artifact.
    pub fn artifact_sha256(&self) -> &[u8; 32] {
        &self.manifest.artifact_sha256
    }
}

/// Verify an update manifest and artifact against `trust_store`, `state`, and
/// `now_unix`.
///
/// All structural, policy, cryptographic, and digest checks are evaluated
/// before returning [`VerifiedUpdate`].
pub fn verify_update(
    manifest: &UpdateManifest,
    artifact_bytes: &[u8],
    trust_store: &TrustStore,
    state: &UpdateState,
    now_unix: u64,
) -> Result<VerifiedUpdate, UpdateError> {
    if manifest.format_version != UPDATE_MANIFEST_FORMAT_VERSION {
        return Err(UpdateError::UnsupportedFormatVersion(
            manifest.format_version,
        ));
    }
    validate_semver(&manifest.version)?;
    validate_identifier(&manifest.target)
        .map_err(|_| UpdateError::InvalidTarget(manifest.target.clone()))?;
    validate_identifier(&manifest.key_id)
        .map_err(|_| UpdateError::InvalidKeyId(manifest.key_id.clone()))?;
    validate_https_url(&manifest.artifact_url, "artifact_url")?;
    validate_https_url(&manifest.release_notes_url, "release_notes_url")?;
    validate_artifact_size(manifest.artifact_bytes)?;

    if manifest.channel != state.channel {
        return Err(UpdateError::ChannelMismatch {
            expected: state.channel,
            actual: manifest.channel,
        });
    }
    if manifest.target != state.target {
        return Err(UpdateError::TargetMismatch {
            expected: state.target.clone(),
            actual: manifest.target.clone(),
        });
    }
    if manifest.sequence <= state.installed_sequence {
        return Err(UpdateError::RollbackDetected {
            manifest_sequence: manifest.sequence,
            installed_sequence: state.installed_sequence,
        });
    }
    if now_unix > manifest.expires_unix {
        return Err(UpdateError::Expired {
            expires_unix: manifest.expires_unix,
            now_unix,
        });
    }

    let public_key = trust_store.lookup_key(&manifest.key_id)?;
    let unsigned = manifest.unsigned_payload();
    if !ed25519_verify(&public_key, &unsigned, &manifest.signature) {
        return Err(UpdateError::InvalidSignature);
    }

    let actual_len = u64::try_from(artifact_bytes.len()).unwrap_or(u64::MAX);
    if actual_len > MAX_UPDATE_ARTIFACT_BYTES {
        return Err(UpdateError::ArtifactTooLarge {
            bytes: actual_len,
            max: MAX_UPDATE_ARTIFACT_BYTES,
        });
    }
    if actual_len != manifest.artifact_bytes {
        return Err(UpdateError::ArtifactSizeMismatch {
            expected: manifest.artifact_bytes,
            actual: actual_len,
        });
    }

    let computed_sha256 = sha256(artifact_bytes);
    if computed_sha256 != manifest.artifact_sha256 {
        return Err(UpdateError::ArtifactDigestMismatch {
            expected: hex(&manifest.artifact_sha256),
            actual: hex(&computed_sha256),
        });
    }

    Ok(VerifiedUpdate {
        manifest: manifest.clone(),
        artifact_bytes: artifact_bytes.to_vec(),
    })
}

/// Result of a successful [`stage_and_apply_update`] transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplyReport {
    /// Final installed binary path.
    pub installed_path: PathBuf,
    /// Path where the previous binary was backed up, if one existed.
    pub backup_path: Option<PathBuf>,
    /// Newly installed semantic version.
    pub version: String,
    /// Newly installed monotonic sequence number.
    pub sequence: u64,
}

/// Atomically stage `verified`, back up any existing binary in `install_dir`,
/// replace it, run `smoke_check`, and automatically roll back if `smoke_check`
/// fails.
pub fn stage_and_apply_update<F>(
    staging_dir: &Path,
    install_dir: &Path,
    verified: &VerifiedUpdate,
    smoke_check: F,
) -> Result<ApplyReport, UpdateError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    stage_and_apply_named_update(
        staging_dir,
        install_dir,
        DEFAULT_BINARY_NAME,
        verified,
        smoke_check,
    )
}

/// Same as [`stage_and_apply_update`], with an explicit binary filename.
pub fn stage_and_apply_named_update<F>(
    staging_dir: &Path,
    install_dir: &Path,
    binary_name: &str,
    verified: &VerifiedUpdate,
    smoke_check: F,
) -> Result<ApplyReport, UpdateError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    if binary_name.is_empty()
        || binary_name.contains('/')
        || binary_name.contains('\\')
        || binary_name == "."
        || binary_name == ".."
    {
        return Err(UpdateError::StagingFailed(format!(
            "invalid binary filename {binary_name:?}"
        )));
    }

    fs::create_dir_all(staging_dir)
        .map_err(|e| UpdateError::StagingFailed(format!("create staging dir: {e}")))?;
    fs::create_dir_all(install_dir)
        .map_err(|e| UpdateError::StagingFailed(format!("create install dir: {e}")))?;

    let staged_path = staging_dir.join(format!(
        "{binary_name}.staged.{}",
        verified.manifest().sequence
    ));
    write_synced_file(&staged_path, verified.artifact_bytes())
        .map_err(|e| UpdateError::StagingFailed(format!("write staged file: {e}")))?;

    // Re-verify the staged file on disk before mutating install_dir.
    let staged_on_disk = fs::read(&staged_path)
        .map_err(|e| UpdateError::StagingFailed(format!("read back staged file: {e}")))?;
    let staged_digest = sha256(&staged_on_disk);
    if staged_digest != *verified.artifact_sha256() {
        let _ = fs::remove_file(&staged_path);
        return Err(UpdateError::ArtifactDigestMismatch {
            expected: hex(verified.artifact_sha256()),
            actual: hex(&staged_digest),
        });
    }

    let installed_path = install_dir.join(binary_name);
    let backup_path = staging_dir.join(format!("{binary_name}.backup"));
    let had_previous = installed_path.exists();

    if had_previous {
        let previous_bytes = fs::read(&installed_path)
            .map_err(|e| UpdateError::StagingFailed(format!("read existing binary: {e}")))?;
        write_synced_file(&backup_path, &previous_bytes)
            .map_err(|e| UpdateError::StagingFailed(format!("write backup binary: {e}")))?;
    }

    // Install atomically within install_dir via a same-directory temp file + rename.
    let install_tmp = install_dir.join(format!(".{binary_name}.new.tmp"));
    if let Err(err) = write_synced_file(&install_tmp, &staged_on_disk)
        .and_then(|()| fs::rename(&install_tmp, &installed_path))
    {
        let _ = fs::remove_file(&install_tmp);
        let _ = fs::remove_file(&staged_path);
        return Err(UpdateError::StagingFailed(format!(
            "atomic replace failed: {err}"
        )));
    }

    let _ = fs::remove_file(&staged_path);

    match smoke_check(&installed_path) {
        Ok(()) => Ok(ApplyReport {
            installed_path,
            backup_path: if had_previous {
                Some(backup_path)
            } else {
                None
            },
            version: verified.manifest().version.clone(),
            sequence: verified.manifest().sequence,
        }),
        Err(smoke_detail) => {
            let rollback_result = if had_previous {
                let rollback_tmp = install_dir.join(format!(".{binary_name}.rollback.tmp"));
                fs::read(&backup_path)
                    .and_then(|bytes| write_synced_file(&rollback_tmp, &bytes))
                    .and_then(|()| fs::rename(&rollback_tmp, &installed_path))
            } else {
                fs::remove_file(&installed_path)
            };

            match rollback_result {
                Ok(()) => Err(UpdateError::SmokeCheckFailed {
                    detail: smoke_detail,
                    rolled_back: true,
                }),
                Err(rollback_err) => Err(UpdateError::RollbackFailed {
                    smoke_detail,
                    rollback_detail: rollback_err.to_string(),
                }),
            }
        }
    }
}

fn write_synced_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn is_known_manifest_key(key: &str) -> bool {
    matches!(
        key,
        "format_version"
            | "version"
            | "sequence"
            | "channel"
            | "target"
            | "artifact_url"
            | "artifact_sha256"
            | "artifact_bytes"
            | "expires_unix"
            | "release_notes_url"
            | "key_id"
            | "signature_hex"
    )
}

fn validate_artifact_size(bytes: u64) -> Result<(), UpdateError> {
    if bytes == 0 {
        return Err(UpdateError::EmptyArtifact);
    }
    if bytes > MAX_UPDATE_ARTIFACT_BYTES {
        return Err(UpdateError::ArtifactTooLarge {
            bytes,
            max: MAX_UPDATE_ARTIFACT_BYTES,
        });
    }
    Ok(())
}

fn validate_identifier(value: &str) -> Result<(), ()> {
    if value.is_empty() || value.len() > 128 {
        return Err(());
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(());
    }
    Ok(())
}

fn validate_https_url(url: &str, field: &'static str) -> Result<(), UpdateError> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(UpdateError::InsecureUrl { field });
    };
    if rest.is_empty() || url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(UpdateError::InsecureUrl { field });
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('.') || authority.starts_with(':') {
        return Err(UpdateError::InsecureUrl { field });
    }
    Ok(())
}

fn validate_semver(version: &str) -> Result<(), UpdateError> {
    if version.is_empty() || version.len() > 128 {
        return Err(UpdateError::InvalidVersion(version.to_owned()));
    }
    let without_build = version.split('+').next().unwrap_or("");
    let core = without_build.split('-').next().unwrap_or("");
    let mut parts = core.split('.');
    let Some(major) = parts.next() else {
        return Err(UpdateError::InvalidVersion(version.to_owned()));
    };
    let Some(minor) = parts.next() else {
        return Err(UpdateError::InvalidVersion(version.to_owned()));
    };
    let Some(patch) = parts.next() else {
        return Err(UpdateError::InvalidVersion(version.to_owned()));
    };
    if parts.next().is_some() {
        return Err(UpdateError::InvalidVersion(version.to_owned()));
    }
    for part in [major, minor, patch] {
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return Err(UpdateError::InvalidVersion(version.to_owned()));
        }
    }
    if !version
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
    {
        return Err(UpdateError::InvalidVersion(version.to_owned()));
    }
    Ok(())
}

/// Configuration for automatic background update checks (`ship.auto_update`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutoUpdateConfig {
    /// Strict `https://` URL serving the canonical signed [`UpdateManifest`].
    pub manifest_url: String,
    /// Minimum seconds between scheduled background checks.
    pub check_interval_secs: u64,
    /// Installation directory containing the Rustic binary.
    pub install_dir: PathBuf,
    /// Staging directory for downloading and backing up updates.
    pub staging_dir: PathBuf,
}

/// Result of an automatic update check/apply cycle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AutoUpdateOutcome {
    /// Check skipped because the scheduled interval has not elapsed yet.
    NotDue {
        /// Seconds remaining until the next scheduled check.
        next_check_in_secs: u64,
    },
    /// The installed build already matches the latest signed release sequence.
    UpToDate {
        /// Currently installed version.
        version: String,
        /// Currently installed sequence number.
        sequence: u64,
    },
    /// A signed update was downloaded, verified, staged, smoke-checked and
    /// applied atomically.
    Applied(ApplyReport),
}

/// Network transport abstraction used by [`AutoUpdater`] to fetch signed
/// manifests and update artifacts over HTTPS.
pub trait UpdateTransport {
    /// Fetch the canonical manifest text from `url` (bounded to
    /// [`MAX_UPDATE_MANIFEST_BYTES`]).
    fn fetch_manifest(&mut self, url: &str) -> Result<String, UpdateError>;

    /// Fetch the binary artifact payload from `url` (bounded to
    /// `expected_bytes`).
    fn fetch_artifact(&mut self, url: &str, expected_bytes: u64) -> Result<Vec<u8>, UpdateError>;
}

/// Self-updating browser coordinator: checks for signed updates on schedule,
/// downloads verified artifacts, and atomically applies them with rollback on
/// smoke-check failure.
#[derive(Clone, Debug)]
pub struct AutoUpdater {
    config: AutoUpdateConfig,
    trust_store: TrustStore,
    state: UpdateState,
    last_checked_unix: Option<u64>,
}

impl AutoUpdater {
    /// Construct a new [`AutoUpdater`].
    #[must_use]
    pub const fn new(
        config: AutoUpdateConfig,
        trust_store: TrustStore,
        state: UpdateState,
    ) -> Self {
        Self {
            config,
            trust_store,
            state,
            last_checked_unix: None,
        }
    }

    /// Current installed version and sequence state.
    #[must_use]
    pub fn state(&self) -> &UpdateState {
        &self.state
    }

    /// Whether a scheduled check is due at `now_unix`.
    #[must_use]
    pub fn is_due(&self, now_unix: u64) -> bool {
        match self.last_checked_unix {
            None => true,
            Some(prev) => now_unix.saturating_sub(prev) >= self.config.check_interval_secs,
        }
    }

    /// Run a check-download-verify-apply cycle. When `force` is false and the
    /// check interval has not elapsed, returns [`AutoUpdateOutcome::NotDue`].
    pub fn check_and_apply<T, F>(
        &mut self,
        transport: &mut T,
        now_unix: u64,
        force: bool,
        smoke_check: F,
    ) -> Result<AutoUpdateOutcome, UpdateError>
    where
        T: UpdateTransport,
        F: FnOnce(&Path) -> Result<(), String>,
    {
        if !force {
            if let Some(prev) = self.last_checked_unix {
                let elapsed = now_unix.saturating_sub(prev);
                if elapsed < self.config.check_interval_secs {
                    return Ok(AutoUpdateOutcome::NotDue {
                        next_check_in_secs: self.config.check_interval_secs - elapsed,
                    });
                }
            }
        }

        validate_https_url(&self.config.manifest_url, "manifest_url")?;
        let manifest_text = transport.fetch_manifest(&self.config.manifest_url)?;
        let manifest = UpdateManifest::parse(&manifest_text)?;

        // Check if already up to date before downloading the full binary.
        if manifest.sequence == self.state.installed_sequence
            && manifest.channel == self.state.channel
            && manifest.target == self.state.target
        {
            // Still verify the manifest signature and expiry so a forged
            // "up-to-date" response cannot freeze the updater.
            let key = self.trust_store.lookup_key(&manifest.key_id)?;
            if now_unix > manifest.expires_unix {
                return Err(UpdateError::Expired {
                    expires_unix: manifest.expires_unix,
                    now_unix,
                });
            }
            if !ed25519_verify(&key, &manifest.unsigned_payload(), &manifest.signature) {
                return Err(UpdateError::InvalidSignature);
            }
            self.last_checked_unix = Some(now_unix);
            return Ok(AutoUpdateOutcome::UpToDate {
                version: self.state.installed_version.clone(),
                sequence: self.state.installed_sequence,
            });
        }

        if manifest.sequence < self.state.installed_sequence {
            return Err(UpdateError::RollbackDetected {
                manifest_sequence: manifest.sequence,
                installed_sequence: self.state.installed_sequence,
            });
        }

        validate_https_url(&manifest.artifact_url, "artifact_url")?;
        validate_artifact_size(manifest.artifact_bytes)?;
        let artifact = transport.fetch_artifact(&manifest.artifact_url, manifest.artifact_bytes)?;
        let verified = verify_update(
            &manifest,
            &artifact,
            &self.trust_store,
            &self.state,
            now_unix,
        )?;
        let report = stage_and_apply_update(
            &self.config.staging_dir,
            &self.config.install_dir,
            &verified,
            smoke_check,
        )?;
        self.state.installed_version = report.version.clone();
        self.state.installed_sequence = report.sequence;
        self.last_checked_unix = Some(now_unix);
        Ok(AutoUpdateOutcome::Applied(report))
    }
}
