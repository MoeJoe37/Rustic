//! The Rustic extension package format and extension identity (EXT-02).
//!
//! A package (`.rpkg`) is an uncompressed, signed archive:
//!
//! ```text
//! "RPKG" u8 format-version(1)
//! u32 entry-count
//! entry-count × { u16 path-length, path (UTF-8), u32 size, bytes }
//! "SIG1" 32-byte Ed25519 public key, 64-byte signature
//! ```
//!
//! All integers are little-endian. The signature covers the domain string
//! `rustic-package-v1\0` followed by every byte before `SIG1`. The
//! extension ID is derived from the public key (the first 16 bytes of its
//! SHA-256, each nibble written as `a`–`p`), so an ID can only be published
//! by the holder of its key, and an update signed by another key is
//! refused. There is no compression, so a package's in-memory size is its
//! file size; every declared size is checked against the bytes that remain
//! before anything is allocated.

use std::collections::BTreeMap;
use std::fmt;

use rustic_net::crypto::{self, PUBLIC_KEY_LEN, SIGNATURE_LEN, SigningKey};

use crate::manifest::{Manifest, ManifestError};

/// The file magic.
pub const MAGIC: &[u8; 4] = b"RPKG";
/// The only format version.
pub const FORMAT_VERSION: u8 = 1;
const SIGNATURE_MAGIC: &[u8; 4] = b"SIG1";
const SIGNING_DOMAIN: &[u8] = b"rustic-package-v1\0";

/// Package limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PackageLimits {
    /// Largest package file.
    pub max_bytes: usize,
    /// Most files.
    pub max_entries: usize,
    /// Largest file.
    pub max_entry_bytes: usize,
    /// Longest path in bytes.
    pub max_path_bytes: usize,
    /// Most path segments.
    pub max_depth: usize,
}

impl Default for PackageLimits {
    fn default() -> Self {
        Self {
            max_bytes: 64 << 20,
            max_entries: 4096,
            max_entry_bytes: 16 << 20,
            max_path_bytes: 512,
            max_depth: 16,
        }
    }
}

/// An extension ID: 32 characters `a`–`p` derived from the signing key.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ExtensionId(String);

impl ExtensionId {
    /// The ID of the key `public_key`.
    pub fn from_public_key(public_key: &[u8; PUBLIC_KEY_LEN]) -> Self {
        let digest = crypto::sha256(public_key);
        let mut id = String::with_capacity(32);
        for byte in &digest[..16] {
            id.push(char::from(b'a' + (byte >> 4)));
            id.push(char::from(b'a' + (byte & 15)));
        }
        Self(id)
    }

    /// Parse a written ID.
    pub fn parse(text: &str) -> Option<Self> {
        (text.len() == 32 && text.bytes().all(|byte| (b'a'..=b'p').contains(&byte)))
            .then(|| Self(text.to_owned()))
    }

    /// The ID text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The extension's origin, `rustic-extension://<id>`.
    pub fn origin(&self) -> String {
        format!("rustic-extension://{}", self.0)
    }
}

impl fmt::Display for ExtensionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Why a package is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PackageError {
    /// Not a Rustic package, or an unknown format version.
    Format,
    /// The file ends inside a field, or has bytes after the signature.
    Truncated,
    /// A limit was exceeded.
    Limit(&'static str),
    /// A path is absolute, has `..`, `.`, empty segments, backslashes,
    /// control characters, a drive prefix, or is not UTF-8.
    UnsafePath(String),
    /// Two entries have paths equal ignoring ASCII case.
    DuplicatePath(String),
    /// The signature does not verify.
    BadSignature,
    /// The manifest names an ID other than the key's.
    IdMismatch,
    /// No `manifest.json`, or it is invalid.
    Manifest(ManifestError),
    /// The manifest refers to a file the package lacks.
    MissingFile(String),
}

impl fmt::Display for PackageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format => formatter.write_str("not a Rustic extension package"),
            Self::Truncated => formatter.write_str("package is truncated or has trailing bytes"),
            Self::Limit(limit) => write!(formatter, "package exceeds the {limit} limit"),
            Self::UnsafePath(path) => write!(formatter, "unsafe package path {path:?}"),
            Self::DuplicatePath(path) => write!(formatter, "duplicate package path {path:?}"),
            Self::BadSignature => formatter.write_str("package signature does not verify"),
            Self::IdMismatch => formatter.write_str("manifest ID does not match the signing key"),
            Self::Manifest(error) => error.fmt(formatter),
            Self::MissingFile(path) => write!(formatter, "manifest refers to missing {path:?}"),
        }
    }
}

impl std::error::Error for PackageError {}

/// A verified package.
#[derive(Clone, Debug)]
pub struct Package {
    id: ExtensionId,
    public_key: [u8; PUBLIC_KEY_LEN],
    manifest: Manifest,
    files: BTreeMap<String, Vec<u8>>,
    digest: [u8; 32],
}

impl Package {
    /// Verify and open package bytes.
    pub fn open(bytes: &[u8], limits: &PackageLimits) -> Result<Self, PackageError> {
        if bytes.len() > limits.max_bytes {
            return Err(PackageError::Limit("package size"));
        }
        let mut reader = Reader { bytes, at: 0 };
        if reader.take(4)? != MAGIC || reader.u8()? != FORMAT_VERSION {
            return Err(PackageError::Format);
        }
        let count = reader.u32()? as usize;
        if count > limits.max_entries {
            return Err(PackageError::Limit("entry count"));
        }
        let mut files = BTreeMap::new();
        let mut folded = std::collections::BTreeSet::new();
        for _ in 0..count {
            let path_len = usize::from(reader.u16()?);
            if path_len > limits.max_path_bytes {
                return Err(PackageError::Limit("path length"));
            }
            let path = std::str::from_utf8(reader.take(path_len)?)
                .map_err(|_| PackageError::UnsafePath(String::from("<not UTF-8>")))?;
            check_path(path, limits)?;
            let size = reader.u32()? as usize;
            if size > limits.max_entry_bytes {
                return Err(PackageError::Limit("file size"));
            }
            let data = reader.take(size)?;
            if !folded.insert(path.to_ascii_lowercase()) {
                return Err(PackageError::DuplicatePath(path.to_owned()));
            }
            files.insert(path.to_owned(), data.to_vec());
        }
        let signed_len = reader.at;
        if reader.take(4)? != SIGNATURE_MAGIC {
            return Err(PackageError::Format);
        }
        let mut public_key = [0; PUBLIC_KEY_LEN];
        public_key.copy_from_slice(reader.take(PUBLIC_KEY_LEN)?);
        let signature = reader.take(SIGNATURE_LEN)?;
        if reader.at != bytes.len() {
            return Err(PackageError::Truncated);
        }
        let mut message = Vec::with_capacity(SIGNING_DOMAIN.len() + signed_len);
        message.extend_from_slice(SIGNING_DOMAIN);
        message.extend_from_slice(&bytes[..signed_len]);
        if !crypto::ed25519_verify(&public_key, &message, signature) {
            return Err(PackageError::BadSignature);
        }
        let id = ExtensionId::from_public_key(&public_key);
        let manifest_bytes =
            files
                .get("manifest.json")
                .ok_or(PackageError::Manifest(ManifestError::Missing(
                    "manifest.json",
                )))?;
        let manifest = Manifest::parse(manifest_bytes).map_err(PackageError::Manifest)?;
        if manifest
            .declared_id
            .as_deref()
            .is_some_and(|declared| declared != id.as_str())
        {
            return Err(PackageError::IdMismatch);
        }
        for path in manifest.referenced_paths() {
            if !files.contains_key(path) {
                return Err(PackageError::MissingFile(path.to_owned()));
            }
        }
        Ok(Self {
            id,
            public_key,
            manifest,
            files,
            digest: crypto::sha256(bytes),
        })
    }

    /// The extension ID.
    pub fn id(&self) -> &ExtensionId {
        &self.id
    }

    /// The signing key.
    pub fn public_key(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.public_key
    }

    /// The validated manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// A file's bytes.
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.files
            .get(path.trim_start_matches('/'))
            .map(Vec::as_slice)
    }

    /// A file's text, if it is UTF-8.
    pub fn text(&self, path: &str) -> Option<&str> {
        self.file(path)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
    }

    /// Every path in the package.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// SHA-256 of the whole package file, for update manifests.
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
}

/// Build and sign a package from `files` (package path, bytes).
pub fn pack(files: &[(&str, &[u8])], key: &SigningKey) -> Result<Vec<u8>, PackageError> {
    let limits = PackageLimits::default();
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    let count = u32::try_from(files.len()).map_err(|_| PackageError::Limit("entry count"))?;
    out.extend_from_slice(&count.to_le_bytes());
    for (path, data) in files {
        check_path(path, &limits)?;
        let path_len = u16::try_from(path.len()).map_err(|_| PackageError::Limit("path length"))?;
        let size = u32::try_from(data.len()).map_err(|_| PackageError::Limit("file size"))?;
        out.extend_from_slice(&path_len.to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(data);
    }
    let mut message = Vec::with_capacity(SIGNING_DOMAIN.len() + out.len());
    message.extend_from_slice(SIGNING_DOMAIN);
    message.extend_from_slice(&out);
    let signature = key.sign(&message);
    out.extend_from_slice(SIGNATURE_MAGIC);
    out.extend_from_slice(&key.public_key());
    out.extend_from_slice(&signature);
    Ok(out)
}

fn check_path(path: &str, limits: &PackageLimits) -> Result<(), PackageError> {
    let unsafe_path = || PackageError::UnsafePath(path.to_owned());
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(|c| c.is_control() || c == ':')
    {
        return Err(unsafe_path());
    }
    let mut depth = 0;
    for segment in path.split('/') {
        depth += 1;
        if segment.is_empty() || segment == "." || segment == ".." || segment.ends_with('.') {
            return Err(unsafe_path());
        }
    }
    if depth > limits.max_depth {
        return Err(PackageError::Limit("path depth"));
    }
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], PackageError> {
        let end = self.at.checked_add(len).ok_or(PackageError::Truncated)?;
        let slice = self
            .bytes
            .get(self.at..end)
            .ok_or(PackageError::Truncated)?;
        self.at = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, PackageError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, PackageError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, PackageError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}
