//! Signed updates, rollback protection and revocation (EXT-07).
//!
//! An update is a new package signed by the same key as the installed one
//! (the extension ID is the key's), with a strictly higher version, whose
//! digest matches the signed update record that announced it. An update
//! that asks for permissions the user has not granted is staged and waits
//! for approval in the trusted permission UI; the installed version keeps
//! running with its existing grant. A browser revocation list can disable
//! an extension (every version, or versions below a fixed one) at once.

use rustic_devtools::json::Value;
use rustic_net::crypto::{self, PUBLIC_KEY_LEN};

use crate::manifest::Version;
use crate::package::{ExtensionId, Package};
use crate::permissions::PermissionSet;

const RECORD_DOMAIN: &[u8] = b"rustic-update-v1\0";

/// A signed update record: `{"id", "version", "sha256"}` and its signature.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateRecord {
    /// The extension.
    pub id: ExtensionId,
    /// The offered version.
    pub version: Version,
    /// SHA-256 of the offered package file.
    pub sha256: [u8; 32],
}

/// Why an update is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateError {
    /// The record is malformed.
    InvalidRecord,
    /// The record's signature does not verify with the installed key.
    BadRecordSignature,
    /// The record or package names another extension or key.
    WrongExtension,
    /// The version is not newer than the installed one (rollback).
    NotNewer,
    /// The package is not the one the record announced.
    DigestMismatch,
    /// The extension or this version is revoked.
    Revoked,
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidRecord => "invalid update record",
            Self::BadRecordSignature => "update record signature does not verify",
            Self::WrongExtension => "update is for another extension or key",
            Self::NotNewer => "update is not newer than the installed version",
            Self::DigestMismatch => "update package does not match its record",
            Self::Revoked => "this extension version is revoked",
        })
    }
}

impl std::error::Error for UpdateError {}

impl UpdateRecord {
    /// The record's canonical JSON text.
    pub fn to_json(&self) -> String {
        Value::object([
            ("id", Value::string(self.id.as_str())),
            ("version", Value::string(self.version.to_string())),
            ("sha256", Value::string(crypto::hex(&self.sha256))),
        ])
        .to_json()
    }

    /// Sign the record (packaging tools).
    pub fn sign(&self, key: &crypto::SigningKey) -> [u8; crypto::SIGNATURE_LEN] {
        key.sign(&Self::message(&self.to_json()))
    }

    fn message(json: &str) -> Vec<u8> {
        let mut message = RECORD_DOMAIN.to_vec();
        message.extend_from_slice(json.as_bytes());
        message
    }

    /// Parse and verify a record against the installed key.
    pub fn verify(
        json: &str,
        signature: &[u8],
        installed_key: &[u8; PUBLIC_KEY_LEN],
    ) -> Result<Self, UpdateError> {
        if !crypto::ed25519_verify(installed_key, &Self::message(json), signature) {
            return Err(UpdateError::BadRecordSignature);
        }
        let value = Value::parse(json).map_err(|_| UpdateError::InvalidRecord)?;
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .and_then(ExtensionId::parse)
            .ok_or(UpdateError::InvalidRecord)?;
        let version = value
            .get("version")
            .and_then(Value::as_str)
            .and_then(Version::parse)
            .ok_or(UpdateError::InvalidRecord)?;
        let sha256 = value
            .get("sha256")
            .and_then(Value::as_str)
            .and_then(crypto::parse_hex::<32>)
            .ok_or(UpdateError::InvalidRecord)?;
        if id != ExtensionId::from_public_key(installed_key) {
            return Err(UpdateError::WrongExtension);
        }
        Ok(Self {
            id,
            version,
            sha256,
        })
    }
}

/// The browser's revocation list.
#[derive(Clone, Debug, Default)]
pub struct RevocationList {
    entries: Vec<(ExtensionId, Option<Version>)>,
}

impl RevocationList {
    /// Revoke every version of `id`.
    pub fn revoke_all(&mut self, id: ExtensionId) {
        self.entries.push((id, None));
    }

    /// Revoke versions of `id` below `fixed`.
    pub fn revoke_below(&mut self, id: ExtensionId, fixed: Version) {
        self.entries.push((id, Some(fixed)));
    }

    /// Whether `id` at `version` is revoked.
    pub fn is_revoked(&self, id: &ExtensionId, version: Version) -> bool {
        self.entries
            .iter()
            .any(|(revoked, below)| revoked == id && below.is_none_or(|fixed| version < fixed))
    }
}

/// What applying an update decided.
#[derive(Clone, Debug)]
pub enum UpdateOutcome {
    /// The update is applied; it asks for nothing new.
    Apply(Box<Package>),
    /// The update asks for more permissions: it waits for the user.
    NeedsApproval {
        /// The staged package.
        package: Box<Package>,
        /// What it adds.
        added: PermissionSet,
    },
}

/// Check an offered package against the installed one and its record.
pub fn check_update(
    installed: &Package,
    granted: &PermissionSet,
    record: &UpdateRecord,
    offered: Package,
    revocations: &RevocationList,
) -> Result<UpdateOutcome, UpdateError> {
    if offered.id() != installed.id()
        || offered.public_key() != installed.public_key()
        || record.id != *installed.id()
    {
        return Err(UpdateError::WrongExtension);
    }
    if offered.digest() != record.sha256 || offered.manifest().version != record.version {
        return Err(UpdateError::DigestMismatch);
    }
    if offered.manifest().version <= installed.manifest().version {
        return Err(UpdateError::NotNewer);
    }
    if revocations.is_revoked(offered.id(), offered.manifest().version) {
        return Err(UpdateError::Revoked);
    }
    let added = offered.manifest().permissions.added_since(granted);
    if added.is_empty() {
        Ok(UpdateOutcome::Apply(Box::new(offered)))
    } else {
        Ok(UpdateOutcome::NeedsApproval {
            package: Box::new(offered),
            added,
        })
    }
}
