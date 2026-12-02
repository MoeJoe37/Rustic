//! WebAuthn / Passkeys Level 3 cryptographic core (`devices.credentials`),
//! Payment Request validation (`devices.payments`), and Notifications / Push /
//! VAPID / Badging validation (`devices.notifications`).
//!
//! All cryptographic operations (SHA-256, P-256 ES256, Ed25519 EdDSA, CSPRNG)
//! are backed by the workspace's reviewed `ring` dependency. CBOR encoding and
//! decoding are implemented in bounded, iterative safe Rust under explicit
//! [`WebAuthnLimits`].

use std::collections::HashMap;
use std::fmt;

use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, ED25519, EcdsaKeyPair, Ed25519KeyPair,
    KeyPair, UnparsedPublicKey,
};
use rustic_url::Url;

use crate::crypto::sha256;
use crate::site::PublicSuffixList;

// ---------------------------------------------------------------------------
// Constants & Limits
// ---------------------------------------------------------------------------

/// Default maximum challenge length in bytes.
pub const DEFAULT_MAX_CHALLENGE_BYTES: usize = 1024;
/// Default maximum credential ID length in bytes (WebAuthn Level 3 §5.1).
pub const DEFAULT_MAX_CREDENTIAL_ID_BYTES: usize = 1023;
/// Default maximum CBOR payload size in bytes.
pub const DEFAULT_MAX_CBOR_BYTES: usize = 16 * 1024;
/// Default maximum CBOR nesting depth.
pub const DEFAULT_MAX_CBOR_DEPTH: usize = 16;
/// Default maximum number of CBOR items in a single document.
pub const DEFAULT_MAX_CBOR_ITEMS: usize = 256;
/// Default maximum credentials stored per relying party.
pub const DEFAULT_MAX_CREDENTIALS_PER_RP: usize = 64;
/// Maximum DNS domain / RP ID length in bytes (RFC 1035).
pub const MAX_RP_ID_BYTES: usize = 253;
/// Maximum `clientDataJSON` payload size in bytes.
pub const MAX_CLIENT_DATA_JSON_BYTES: usize = 8 * 1024;
/// Maximum number of display items in a [`PaymentDetails`] object.
pub const MAX_PAYMENT_DISPLAY_ITEMS: usize = 256;
/// Maximum number of registered handlers in a [`PaymentHandlerRegistry`].
pub const MAX_PAYMENT_HANDLERS: usize = 64;
/// Length of an uncompressed P-256 public key (`0x04 || x || y`).
pub const P256_UNCOMPRESSED_KEY_LEN: usize = 65;
/// Length of a Web Push `auth` secret in bytes (RFC 8291 §3.2).
pub const PUSH_AUTH_SECRET_LEN: usize = 16;

/// Authenticator data flag: User Present (UP, bit 0).
pub const AUTH_FLAG_UP: u8 = 0x01;
/// Authenticator data flag: User Verified (UV, bit 2).
pub const AUTH_FLAG_UV: u8 = 0x04;
/// Authenticator data flag: Backup Eligibility (BE, bit 3).
pub const AUTH_FLAG_BE: u8 = 0x08;
/// Authenticator data flag: Backup State (BS, bit 4).
pub const AUTH_FLAG_BS: u8 = 0x10;
/// Authenticator data flag: Attested Credential Data included (AT, bit 6).
pub const AUTH_FLAG_AT: u8 = 0x40;
/// Authenticator data flag: Extension Data included (ED, bit 7).
pub const AUTH_FLAG_ED: u8 = 0x80;

/// Explicit resource bounds for WebAuthn and CBOR operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WebAuthnLimits {
    /// Maximum challenge byte length.
    pub max_challenge_bytes: usize,
    /// Maximum credential ID byte length.
    pub max_credential_id_bytes: usize,
    /// Maximum CBOR encoded byte length.
    pub max_cbor_bytes: usize,
    /// Maximum CBOR container nesting depth.
    pub max_cbor_depth: usize,
    /// Maximum total CBOR items in a document.
    pub max_cbor_items: usize,
    /// Maximum credentials stored per relying party in a virtual authenticator.
    pub max_credentials_per_rp: usize,
}

impl Default for WebAuthnLimits {
    fn default() -> Self {
        Self {
            max_challenge_bytes: DEFAULT_MAX_CHALLENGE_BYTES,
            max_credential_id_bytes: DEFAULT_MAX_CREDENTIAL_ID_BYTES,
            max_cbor_bytes: DEFAULT_MAX_CBOR_BYTES,
            max_cbor_depth: DEFAULT_MAX_CBOR_DEPTH,
            max_cbor_items: DEFAULT_MAX_CBOR_ITEMS,
            max_credentials_per_rp: DEFAULT_MAX_CREDENTIALS_PER_RP,
        }
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors produced by bounded CBOR encoding or decoding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CborError {
    /// Input ended before a complete CBOR item was read.
    UnexpectedEof,
    /// Unconsumed trailing bytes remained after the top-level CBOR item.
    TrailingBytes,
    /// Container nesting exceeded `max_cbor_depth`.
    DepthLimitExceeded,
    /// Encoded or decoded payload exceeded `max_cbor_bytes`.
    SizeLimitExceeded,
    /// Total decoded or encoded items exceeded `max_cbor_items`.
    ItemLimitExceeded,
    /// An unsupported CBOR major type or simple value was encountered.
    UnsupportedType(u8),
    /// An unsupported or indefinite additional info value was encountered.
    UnsupportedAdditionalInfo(u8),
    /// A CBOR text string was not valid UTF-8.
    InvalidUtf8,
    /// A CBOR integer could not be represented in the target Rust integer type.
    IntegerOverflow,
    /// A `CborValue::Negative` contained a non-negative value.
    InvalidNegativeValue,
}

impl fmt::Display for CborError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of CBOR input"),
            Self::TrailingBytes => f.write_str("trailing bytes after CBOR value"),
            Self::DepthLimitExceeded => f.write_str("CBOR nesting depth limit exceeded"),
            Self::SizeLimitExceeded => f.write_str("CBOR byte size limit exceeded"),
            Self::ItemLimitExceeded => f.write_str("CBOR item count limit exceeded"),
            Self::UnsupportedType(t) => write!(f, "unsupported CBOR type {t}"),
            Self::UnsupportedAdditionalInfo(ai) => {
                write!(f, "unsupported CBOR additional info {ai}")
            }
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 in CBOR text string"),
            Self::IntegerOverflow => f.write_str("CBOR integer overflow"),
            Self::InvalidNegativeValue => {
                f.write_str("CBOR Negative value must be strictly less than zero")
            }
        }
    }
}

impl std::error::Error for CborError {}

/// Errors produced by WebAuthn / passkey operations and verification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebAuthnError {
    /// Origin URL could not be parsed or has no domain host.
    InvalidOrigin(String),
    /// Origin is not a secure context (`https://` or `http://localhost`).
    InsecureOrigin,
    /// Relying Party ID is syntactically invalid.
    InvalidRpId(String),
    /// Relying Party ID does not match the origin's registrable domain scope.
    RpIdMismatch,
    /// Challenge is empty or exceeds the configured byte limit.
    InvalidChallenge,
    /// `clientDataJSON.challenge` did not match the expected challenge.
    ChallengeMismatch,
    /// `clientDataJSON.origin` did not match the expected origin.
    OriginMismatch,
    /// `clientDataJSON.type` did not match the expected ceremony type.
    ClientDataTypeMismatch,
    /// `clientDataJSON` was malformed or exceeded size limits.
    InvalidClientDataJson(String),
    /// None of the requested COSE algorithms are supported.
    UnsupportedAlgorithm,
    /// No matching credential was found for the relying party.
    CredentialNotFound,
    /// A credential in `exclude_credentials` already exists on this authenticator.
    CredentialAlreadyExists,
    /// Maximum credentials per RP limit was reached.
    CredentialLimitExceeded,
    /// User presence (`UP`) flag was not set.
    UserPresenceRequired,
    /// User verification (`UV`) was required but not performed.
    UserVerificationRequired,
    /// Authenticator data binary encoding was malformed or truncated.
    InvalidAuthenticatorData(String),
    /// Attestation object was malformed.
    InvalidAttestationObject(String),
    /// COSE public key was malformed or used unsupported parameters.
    InvalidPublicKey(String),
    /// Cryptographic signature verification failed.
    InvalidSignature,
    /// Signature counter did not strictly increase when non-zero, indicating a possible clone.
    ClonedAuthenticator {
        /// Previously recorded signature counter.
        stored: u32,
        /// Counter received in the assertion.
        received: u32,
    },
    /// CBOR encoding or decoding failed.
    Cbor(CborError),
    /// Cryptographic primitive failure.
    CryptoError(String),
    /// A configured resource limit was exceeded.
    LimitExceeded(&'static str),
}

impl From<CborError> for WebAuthnError {
    fn from(err: CborError) -> Self {
        Self::Cbor(err)
    }
}

impl fmt::Display for WebAuthnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOrigin(msg) => write!(f, "invalid origin: {msg}"),
            Self::InsecureOrigin => f.write_str("WebAuthn requires a secure origin"),
            Self::InvalidRpId(msg) => write!(f, "invalid RP ID: {msg}"),
            Self::RpIdMismatch => f.write_str("RP ID does not match origin"),
            Self::InvalidChallenge => f.write_str("invalid WebAuthn challenge"),
            Self::ChallengeMismatch => f.write_str("clientDataJSON challenge mismatch"),
            Self::OriginMismatch => f.write_str("clientDataJSON origin mismatch"),
            Self::ClientDataTypeMismatch => f.write_str("clientDataJSON type mismatch"),
            Self::InvalidClientDataJson(msg) => write!(f, "invalid clientDataJSON: {msg}"),
            Self::UnsupportedAlgorithm => f.write_str("unsupported COSE algorithm"),
            Self::CredentialNotFound => f.write_str("matching credential not found"),
            Self::CredentialAlreadyExists => f.write_str("excluded credential already exists"),
            Self::CredentialLimitExceeded => f.write_str("credential limit per RP exceeded"),
            Self::UserPresenceRequired => f.write_str("user presence (UP) flag required"),
            Self::UserVerificationRequired => f.write_str("user verification (UV) required"),
            Self::InvalidAuthenticatorData(msg) => write!(f, "invalid authenticator data: {msg}"),
            Self::InvalidAttestationObject(msg) => write!(f, "invalid attestation object: {msg}"),
            Self::InvalidPublicKey(msg) => write!(f, "invalid COSE public key: {msg}"),
            Self::InvalidSignature => f.write_str("WebAuthn signature verification failed"),
            Self::ClonedAuthenticator { stored, received } => write!(
                f,
                "possible cloned authenticator: stored signCount {stored}, received {received}"
            ),
            Self::Cbor(err) => write!(f, "CBOR error: {err}"),
            Self::CryptoError(msg) => write!(f, "cryptographic error: {msg}"),
            Self::LimitExceeded(what) => write!(f, "WebAuthn limit exceeded: {what}"),
        }
    }
}

impl std::error::Error for WebAuthnError {}

// ---------------------------------------------------------------------------
// COSE & WebAuthn Enums
// ---------------------------------------------------------------------------

/// Supported COSE cryptographic algorithms (IANA COSE Algorithms registry).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[repr(i64)]
pub enum CoseAlgorithm {
    /// ECDSA with SHA-256 on NIST P-256 (COSE algorithm identifier `-7`).
    Es256 = -7,
    /// EdDSA using Ed25519 (COSE algorithm identifier `-8`).
    EdDsa = -8,
}

impl CoseAlgorithm {
    /// Return the IANA COSE integer identifier.
    pub fn as_i64(self) -> i64 {
        self as i64
    }

    /// Parse a supported COSE algorithm from its IANA integer identifier.
    pub fn from_i64(value: i64) -> Option<Self> {
        match value {
            -7 => Some(Self::Es256),
            -8 => Some(Self::EdDsa),
            _ => None,
        }
    }
}

/// User verification requirement for a WebAuthn ceremony.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserVerificationRequirement {
    /// Relying party requires user verification (`UV` flag must be set).
    Required,
    /// Relying party prefers user verification if available.
    Preferred,
    /// Relying party discourages user verification.
    Discouraged,
}

// ---------------------------------------------------------------------------
// Bounded Iterative CBOR (RFC 8949)
// ---------------------------------------------------------------------------

/// A CBOR data item supporting the subset required by WebAuthn / CTAP2.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CborValue {
    /// Major type 0: unsigned integer (`0..=u64::MAX`).
    Unsigned(u64),
    /// Major type 1: negative integer (`i64::MIN..=-1`).
    Negative(i64),
    /// Major type 2: byte string.
    Bytes(Vec<u8>),
    /// Major type 3: UTF-8 text string.
    Text(String),
    /// Major type 4: definite-length array.
    Array(Vec<CborValue>),
    /// Major type 5: definite-length map preserving key/value order.
    Map(Vec<(CborValue, CborValue)>),
    /// Major type 7 simple values 20 (`false`) and 21 (`true`).
    Bool(bool),
}

impl CborValue {
    /// Return the integer value if this is `Unsigned` or `Negative` and fits in `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Unsigned(v) => i64::try_from(*v).ok(),
            Self::Negative(v) => Some(*v),
            _ => None,
        }
    }

    /// Return the byte slice if this is `Bytes`.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    /// Return the string slice if this is `Text`.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Return the map entries if this is `Map`.
    pub fn as_map(&self) -> Option<&[(CborValue, CborValue)]> {
        match self {
            Self::Map(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// Look up an integer key in a CBOR map.
    pub fn map_get_int(&self, key: i64) -> Option<&CborValue> {
        let entries = self.as_map()?;
        for (k, v) in entries {
            if k.as_i64() == Some(key) {
                return Some(v);
            }
        }
        None
    }

    /// Look up a text key in a CBOR map.
    pub fn map_get_text(&self, key: &str) -> Option<&CborValue> {
        let entries = self.as_map()?;
        for (k, v) in entries {
            if k.as_text() == Some(key) {
                return Some(v);
            }
        }
        None
    }
}

/// Write a CBOR head (major type `0..=7` and unsigned argument) into `out`,
/// enforcing `max_bytes`.
fn write_cbor_head(
    out: &mut Vec<u8>,
    major: u8,
    arg: u64,
    max_bytes: usize,
) -> Result<(), CborError> {
    let prefix = major << 5;
    let needed = if arg <= 23 {
        1
    } else if arg <= u64::from(u8::MAX) {
        2
    } else if arg <= u64::from(u16::MAX) {
        3
    } else if arg <= u64::from(u32::MAX) {
        5
    } else {
        9
    };
    if out.len().saturating_add(needed) > max_bytes {
        return Err(CborError::SizeLimitExceeded);
    }
    if arg <= 23 {
        out.push(prefix | (arg as u8));
    } else if arg <= u64::from(u8::MAX) {
        out.push(prefix | 24);
        out.push(arg as u8);
    } else if arg <= u64::from(u16::MAX) {
        out.push(prefix | 25);
        out.extend_from_slice(&(arg as u16).to_be_bytes());
    } else if arg <= u64::from(u32::MAX) {
        out.push(prefix | 26);
        out.extend_from_slice(&(arg as u32).to_be_bytes());
    } else {
        out.push(prefix | 27);
        out.extend_from_slice(&arg.to_be_bytes());
    }
    Ok(())
}

/// Encode a [`CborValue`] into definite-length CBOR bytes under `limits`.
///
/// Uses an explicit iterative stack so untrusted or deeply nested values
/// cannot cause call-stack overflow.
pub fn encode_cbor(value: &CborValue, limits: &WebAuthnLimits) -> Result<Vec<u8>, CborError> {
    let mut out = Vec::new();
    let mut stack: Vec<(&CborValue, usize)> = vec![(value, 0)];
    let mut item_count: usize = 0;

    while let Some((current, depth)) = stack.pop() {
        item_count = item_count
            .checked_add(1)
            .ok_or(CborError::ItemLimitExceeded)?;
        if item_count > limits.max_cbor_items {
            return Err(CborError::ItemLimitExceeded);
        }
        if depth > limits.max_cbor_depth {
            return Err(CborError::DepthLimitExceeded);
        }

        match current {
            CborValue::Unsigned(v) => {
                write_cbor_head(&mut out, 0, *v, limits.max_cbor_bytes)?;
            }
            CborValue::Negative(v) => {
                if *v >= 0 {
                    return Err(CborError::InvalidNegativeValue);
                }
                let encoded = (-1i128 - i128::from(*v)) as u64;
                write_cbor_head(&mut out, 1, encoded, limits.max_cbor_bytes)?;
            }
            CborValue::Bytes(bytes) => {
                write_cbor_head(&mut out, 2, bytes.len() as u64, limits.max_cbor_bytes)?;
                if out.len().saturating_add(bytes.len()) > limits.max_cbor_bytes {
                    return Err(CborError::SizeLimitExceeded);
                }
                out.extend_from_slice(bytes);
            }
            CborValue::Text(text) => {
                let bytes = text.as_bytes();
                write_cbor_head(&mut out, 3, bytes.len() as u64, limits.max_cbor_bytes)?;
                if out.len().saturating_add(bytes.len()) > limits.max_cbor_bytes {
                    return Err(CborError::SizeLimitExceeded);
                }
                out.extend_from_slice(bytes);
            }
            CborValue::Array(items) => {
                let next_depth = depth.checked_add(1).ok_or(CborError::DepthLimitExceeded)?;
                if !items.is_empty() && next_depth > limits.max_cbor_depth {
                    return Err(CborError::DepthLimitExceeded);
                }
                write_cbor_head(&mut out, 4, items.len() as u64, limits.max_cbor_bytes)?;
                for item in items.iter().rev() {
                    stack.push((item, next_depth));
                }
            }
            CborValue::Map(entries) => {
                let next_depth = depth.checked_add(1).ok_or(CborError::DepthLimitExceeded)?;
                if !entries.is_empty() && next_depth > limits.max_cbor_depth {
                    return Err(CborError::DepthLimitExceeded);
                }
                write_cbor_head(&mut out, 5, entries.len() as u64, limits.max_cbor_bytes)?;
                for (k, v) in entries.iter().rev() {
                    stack.push((v, next_depth));
                    stack.push((k, next_depth));
                }
            }
            CborValue::Bool(b) => {
                if out.len().saturating_add(1) > limits.max_cbor_bytes {
                    return Err(CborError::SizeLimitExceeded);
                }
                out.push(if *b { 0xf5 } else { 0xf4 });
            }
        }
    }

    Ok(out)
}

/// Read a CBOR head `(major, argument)` from `bytes` starting at `*pos`.
fn read_cbor_head(bytes: &[u8], pos: &mut usize) -> Result<(u8, u64), CborError> {
    let first = *bytes.get(*pos).ok_or(CborError::UnexpectedEof)?;
    *pos += 1;
    let major = first >> 5;
    let ai = first & 0x1f;
    let arg = match ai {
        0..=23 => u64::from(ai),
        24 => {
            let b = *bytes.get(*pos).ok_or(CborError::UnexpectedEof)?;
            *pos += 1;
            u64::from(b)
        }
        25 => {
            let slice = bytes.get(*pos..*pos + 2).ok_or(CborError::UnexpectedEof)?;
            *pos += 2;
            u64::from(u16::from_be_bytes([slice[0], slice[1]]))
        }
        26 => {
            let slice = bytes.get(*pos..*pos + 4).ok_or(CborError::UnexpectedEof)?;
            *pos += 4;
            u64::from(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
        }
        27 => {
            let slice = bytes.get(*pos..*pos + 8).ok_or(CborError::UnexpectedEof)?;
            *pos += 8;
            u64::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ])
        }
        _ => return Err(CborError::UnsupportedAdditionalInfo(ai)),
    };
    Ok((major, arg))
}

/// Decode a single CBOR item from `bytes`, returning `(value, bytes_consumed)`.
fn decode_cbor_prefix(
    bytes: &[u8],
    limits: &WebAuthnLimits,
) -> Result<(CborValue, usize), CborError> {
    if bytes.len() > limits.max_cbor_bytes {
        return Err(CborError::SizeLimitExceeded);
    }

    enum Frame {
        Array {
            remaining: usize,
            items: Vec<CborValue>,
        },
        Map {
            remaining_pairs: usize,
            pending_key: Option<CborValue>,
            entries: Vec<(CborValue, CborValue)>,
        },
    }

    let mut pos: usize = 0;
    let mut item_count: usize = 0;
    let mut frames: Vec<Frame> = Vec::new();

    loop {
        item_count = item_count
            .checked_add(1)
            .ok_or(CborError::ItemLimitExceeded)?;
        if item_count > limits.max_cbor_items {
            return Err(CborError::ItemLimitExceeded);
        }

        let (major, arg) = read_cbor_head(bytes, &mut pos)?;
        let produced: Option<CborValue> = match major {
            0 => Some(CborValue::Unsigned(arg)),
            1 => {
                let signed = -1i128 - i128::from(arg);
                let val = i64::try_from(signed).map_err(|_| CborError::IntegerOverflow)?;
                Some(CborValue::Negative(val))
            }
            2 => {
                let len = usize::try_from(arg).map_err(|_| CborError::SizeLimitExceeded)?;
                if len > limits.max_cbor_bytes {
                    return Err(CborError::SizeLimitExceeded);
                }
                let end = pos.checked_add(len).ok_or(CborError::UnexpectedEof)?;
                let slice = bytes.get(pos..end).ok_or(CborError::UnexpectedEof)?;
                pos = end;
                Some(CborValue::Bytes(slice.to_vec()))
            }
            3 => {
                let len = usize::try_from(arg).map_err(|_| CborError::SizeLimitExceeded)?;
                if len > limits.max_cbor_bytes {
                    return Err(CborError::SizeLimitExceeded);
                }
                let end = pos.checked_add(len).ok_or(CborError::UnexpectedEof)?;
                let slice = bytes.get(pos..end).ok_or(CborError::UnexpectedEof)?;
                pos = end;
                let text = std::str::from_utf8(slice)
                    .map_err(|_| CborError::InvalidUtf8)?
                    .to_owned();
                Some(CborValue::Text(text))
            }
            4 => {
                let count = usize::try_from(arg).map_err(|_| CborError::ItemLimitExceeded)?;
                if count > limits.max_cbor_items {
                    return Err(CborError::ItemLimitExceeded);
                }
                if count == 0 {
                    Some(CborValue::Array(Vec::new()))
                } else {
                    if frames.len() >= limits.max_cbor_depth {
                        return Err(CborError::DepthLimitExceeded);
                    }
                    frames.push(Frame::Array {
                        remaining: count,
                        items: Vec::with_capacity(count.min(64)),
                    });
                    None
                }
            }
            5 => {
                let count = usize::try_from(arg).map_err(|_| CborError::ItemLimitExceeded)?;
                if count.saturating_mul(2) > limits.max_cbor_items {
                    return Err(CborError::ItemLimitExceeded);
                }
                if count == 0 {
                    Some(CborValue::Map(Vec::new()))
                } else {
                    if frames.len() >= limits.max_cbor_depth {
                        return Err(CborError::DepthLimitExceeded);
                    }
                    frames.push(Frame::Map {
                        remaining_pairs: count,
                        pending_key: None,
                        entries: Vec::with_capacity(count.min(64)),
                    });
                    None
                }
            }
            7 => match arg {
                20 => Some(CborValue::Bool(false)),
                21 => Some(CborValue::Bool(true)),
                _ => return Err(CborError::UnsupportedType(major)),
            },
            _ => return Err(CborError::UnsupportedType(major)),
        };

        let mut value = match produced {
            Some(v) => v,
            None => continue,
        };

        loop {
            match frames.last_mut() {
                None => return Ok((value, pos)),
                Some(Frame::Array { remaining, items }) => {
                    items.push(value);
                    *remaining -= 1;
                    if *remaining == 0 {
                        let Some(Frame::Array { items, .. }) = frames.pop() else {
                            unreachable!("last_mut matched Frame::Array");
                        };
                        value = CborValue::Array(items);
                    } else {
                        break;
                    }
                }
                Some(Frame::Map {
                    remaining_pairs,
                    pending_key,
                    entries,
                }) => {
                    if let Some(key) = pending_key.take() {
                        entries.push((key, value));
                        *remaining_pairs -= 1;
                        if *remaining_pairs == 0 {
                            let Some(Frame::Map { entries, .. }) = frames.pop() else {
                                unreachable!("last_mut matched Frame::Map");
                            };
                            value = CborValue::Map(entries);
                        } else {
                            break;
                        }
                    } else {
                        *pending_key = Some(value);
                        break;
                    }
                }
            }
        }
    }
}

/// Decode a complete CBOR document from `bytes` under `limits`.
///
/// Rejects trailing bytes, indefinite-length encodings, excessive nesting
/// depth, excessive item counts, and payloads larger than `max_cbor_bytes`.
pub fn decode_cbor(bytes: &[u8], limits: &WebAuthnLimits) -> Result<CborValue, CborError> {
    let (value, consumed) = decode_cbor_prefix(bytes, limits)?;
    if consumed != bytes.len() {
        return Err(CborError::TrailingBytes);
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// Origin & RP ID Validation
// ---------------------------------------------------------------------------

/// Validate whether `origin_url` is a secure context origin (`https://` or
/// `http://localhost` / `http://*.localhost`) with a domain host.
///
/// Returns `(normalized_origin, lowercase_host)`.
fn parse_secure_domain_origin(origin_url: &str) -> Result<(String, String), WebAuthnError> {
    let url = Url::parse(origin_url, None)
        .map_err(|_| WebAuthnError::InvalidOrigin(origin_url.into()))?;
    let host = url
        .host()
        .ok_or_else(|| WebAuthnError::InvalidOrigin("origin has no host".into()))?;
    let Some(domain) = host.domain() else {
        return Err(WebAuthnError::InvalidOrigin(
            "IP literals are not valid WebAuthn origins".into(),
        ));
    };
    let domain_lower = domain.to_ascii_lowercase();
    let scheme = url.scheme();
    let is_localhost = domain_lower == "localhost" || domain_lower.ends_with(".localhost");
    match scheme {
        "https" => {}
        "http" if is_localhost => {}
        _ => return Err(WebAuthnError::InsecureOrigin),
    }
    Ok((url.origin().serialize(), domain_lower))
}

/// Validate a Relying Party ID string (RFC 1035 / WebAuthn §5.1).
///
/// Rejects empty strings, lengths > 253, ports, paths, leading/trailing dots,
/// IP literals, and invalid DNS labels. Returns the normalized lowercase RP ID.
fn validate_rp_id_syntax(rp_id: &str) -> Result<String, WebAuthnError> {
    if rp_id.is_empty() || rp_id.len() > MAX_RP_ID_BYTES {
        return Err(WebAuthnError::InvalidRpId(
            "empty or exceeds 253 bytes".into(),
        ));
    }
    if rp_id.starts_with('.') || rp_id.ends_with('.') {
        return Err(WebAuthnError::InvalidRpId(
            "leading or trailing dot is not permitted".into(),
        ));
    }
    if rp_id.contains(':') || rp_id.contains('/') || rp_id.contains('[') || rp_id.contains(']') {
        return Err(WebAuthnError::InvalidRpId(
            "ports, paths, and IPv6 literals are not permitted".into(),
        ));
    }
    let mut all_labels_numeric = true;
    for label in rp_id.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(WebAuthnError::InvalidRpId(
                "domain label must be 1..=63 bytes".into(),
            ));
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return Err(WebAuthnError::InvalidRpId(
                "domain label cannot start or end with '-'".into(),
            ));
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err(WebAuthnError::InvalidRpId(
                "domain label contains invalid characters".into(),
            ));
        }
        if !bytes.iter().all(u8::is_ascii_digit) {
            all_labels_numeric = false;
        }
    }
    // Reject IPv4 literals (e.g. `127.0.0.1`) and all-numeric labels.
    if all_labels_numeric {
        return Err(WebAuthnError::InvalidRpId(
            "IP literals are not valid RP IDs".into(),
        ));
    }
    Ok(rp_id.to_ascii_lowercase())
}

/// Verify that `rp_id` is a valid Relying Party ID for `origin_url`
/// (WebAuthn Level 3 §5.1).
///
/// Enforces:
/// - `origin_url` is a secure context (`https://`, or `http://localhost` /
///   `http://*.localhost`) with a domain host (no IP literals).
/// - `rp_id` is a syntactically valid domain (no ports, paths, trailing dots,
///   IP literals, or invalid labels).
/// - `rp_id` is equal to the origin host or a registrable domain suffix of it
///   (never a bare public suffix such as `com` or `co.uk`).
pub fn rp_id_matches_origin(rp_id: &str, origin_url: &str) -> Result<(), WebAuthnError> {
    let (_normalized_origin, origin_host) = parse_secure_domain_origin(origin_url)?;
    let rp_id_lower = validate_rp_id_syntax(rp_id)?;

    if origin_host == rp_id_lower {
        if rp_id_lower == "localhost" {
            return Ok(());
        }
        // Reject bare public suffixes even on exact match.
        let psl = PublicSuffixList::bundled();
        if psl.registrable_domain(&rp_id_lower).is_none() {
            return Err(WebAuthnError::InvalidRpId(
                "RP ID cannot be a bare public suffix".into(),
            ));
        }
        return Ok(());
    }

    // Check dot-bounded suffix match: `origin_host` ends with `.{rp_id_lower}`.
    if let Some(prefix) = origin_host.strip_suffix(rp_id_lower.as_str()) {
        if prefix.ends_with('.') && prefix.len() > 1 {
            let psl = PublicSuffixList::bundled();
            if psl.registrable_domain(&rp_id_lower).is_some() {
                return Ok(());
            }
            return Err(WebAuthnError::RpIdMismatch);
        }
    }

    Err(WebAuthnError::RpIdMismatch)
}

// ---------------------------------------------------------------------------
// Base64url (RFC 4648 §5, no padding)
// ---------------------------------------------------------------------------

/// Encode bytes using URL-safe Base64 without padding (`=`).
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[((n >> 18) & 0x3f) as usize]));
        out.push(char::from(TABLE[((n >> 12) & 0x3f) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(TABLE[((n >> 6) & 0x3f) as usize]));
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[(n & 0x3f) as usize]));
        }
    }
    out
}

/// Decode URL-safe Base64 (without padding).
pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let decode_byte = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a' + 26)),
            b'0'..=b'9' => Some(u32::from(b - b'0' + 52)),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    };

    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    for chunk in bytes.chunks(4) {
        let v0 = decode_byte(chunk[0])?;
        let v1 = decode_byte(chunk[1])?;
        match chunk.len() {
            2 => {
                if (v1 & 0x0f) != 0 {
                    return None;
                }
                out.push(((v0 << 2) | (v1 >> 4)) as u8);
            }
            3 => {
                let v2 = decode_byte(chunk[2])?;
                if (v2 & 0x03) != 0 {
                    return None;
                }
                let n = (v0 << 12) | (v1 << 6) | v2;
                out.push(((n >> 10) & 0xff) as u8);
                out.push(((n >> 2) & 0xff) as u8);
            }
            4 => {
                let v2 = decode_byte(chunk[2])?;
                let v3 = decode_byte(chunk[3])?;
                let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
                out.push(((n >> 16) & 0xff) as u8);
                out.push(((n >> 8) & 0xff) as u8);
                out.push((n & 0xff) as u8);
            }
            _ => return None,
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// COSE Public Key
// ---------------------------------------------------------------------------

/// A decoded COSE public key for ES256 (P-256) or EdDSA (Ed25519).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CosePublicKey {
    /// EC2 P-256 public key (`kty = 2`, `alg = -7`, `crv = 1`).
    Es256 {
        /// 32-byte big-endian X coordinate.
        x: [u8; 32],
        /// 32-byte big-endian Y coordinate.
        y: [u8; 32],
    },
    /// OKP Ed25519 public key (`kty = 1`, `alg = -8`, `crv = 6`).
    Ed25519 {
        /// 32-byte Ed25519 public key.
        x: [u8; 32],
    },
}

impl CosePublicKey {
    /// Return the COSE algorithm of this key.
    pub fn algorithm(&self) -> CoseAlgorithm {
        match self {
            Self::Es256 { .. } => CoseAlgorithm::Es256,
            Self::Ed25519 { .. } => CoseAlgorithm::EdDsa,
        }
    }

    /// Encode this public key as a canonical COSE_Key CBOR map.
    pub fn to_cbor(&self) -> CborValue {
        match self {
            Self::Es256 { x, y } => CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Unsigned(2)), // kty: EC2
                (CborValue::Unsigned(3), CborValue::Negative(-7)), // alg: ES256
                (CborValue::Negative(-1), CborValue::Unsigned(1)), // crv: P-256
                (CborValue::Negative(-2), CborValue::Bytes(x.to_vec())),
                (CborValue::Negative(-3), CborValue::Bytes(y.to_vec())),
            ]),
            Self::Ed25519 { x } => CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Unsigned(1)), // kty: OKP
                (CborValue::Unsigned(3), CborValue::Negative(-8)), // alg: EdDSA
                (CborValue::Negative(-1), CborValue::Unsigned(6)), // crv: Ed25519
                (CborValue::Negative(-2), CborValue::Bytes(x.to_vec())),
            ]),
        }
    }

    /// Decode a COSE_Key CBOR map into a [`CosePublicKey`].
    pub fn from_cbor(value: &CborValue) -> Result<Self, WebAuthnError> {
        let kty = value
            .map_get_int(1)
            .and_then(CborValue::as_i64)
            .ok_or_else(|| WebAuthnError::InvalidPublicKey("missing kty".into()))?;
        let alg = value
            .map_get_int(3)
            .and_then(CborValue::as_i64)
            .ok_or_else(|| WebAuthnError::InvalidPublicKey("missing alg".into()))?;
        let crv = value
            .map_get_int(-1)
            .and_then(CborValue::as_i64)
            .ok_or_else(|| WebAuthnError::InvalidPublicKey("missing crv".into()))?;

        match (kty, alg, crv) {
            (2, -7, 1) => {
                let x_bytes = value
                    .map_get_int(-2)
                    .and_then(CborValue::as_bytes)
                    .ok_or_else(|| {
                        WebAuthnError::InvalidPublicKey("missing x coordinate".into())
                    })?;
                let y_bytes = value
                    .map_get_int(-3)
                    .and_then(CborValue::as_bytes)
                    .ok_or_else(|| {
                        WebAuthnError::InvalidPublicKey("missing y coordinate".into())
                    })?;
                let x: [u8; 32] = x_bytes.try_into().map_err(|_| {
                    WebAuthnError::InvalidPublicKey("P-256 x must be 32 bytes".into())
                })?;
                let y: [u8; 32] = y_bytes.try_into().map_err(|_| {
                    WebAuthnError::InvalidPublicKey("P-256 y must be 32 bytes".into())
                })?;
                Ok(Self::Es256 { x, y })
            }
            (1, -8, 6) => {
                let x_bytes = value
                    .map_get_int(-2)
                    .and_then(CborValue::as_bytes)
                    .ok_or_else(|| WebAuthnError::InvalidPublicKey("missing Ed25519 key".into()))?;
                let x: [u8; 32] = x_bytes.try_into().map_err(|_| {
                    WebAuthnError::InvalidPublicKey("Ed25519 key must be 32 bytes".into())
                })?;
                Ok(Self::Ed25519 { x })
            }
            _ => Err(WebAuthnError::InvalidPublicKey(format!(
                "unsupported COSE key parameters kty={kty} alg={alg} crv={crv}"
            ))),
        }
    }

    /// Verify `signature` over `message` using `ring::signature::UnparsedPublicKey`.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> Result<(), WebAuthnError> {
        match self {
            Self::Es256 { x, y } => {
                let mut uncompressed = [0u8; P256_UNCOMPRESSED_KEY_LEN];
                uncompressed[0] = 0x04;
                uncompressed[1..33].copy_from_slice(x);
                uncompressed[33..65].copy_from_slice(y);
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &uncompressed)
                    .verify(message, signature)
                    .map_err(|_| WebAuthnError::InvalidSignature)
            }
            Self::Ed25519 { x } => UnparsedPublicKey::new(&ED25519, x)
                .verify(message, signature)
                .map_err(|_| WebAuthnError::InvalidSignature),
        }
    }
}

// ---------------------------------------------------------------------------
// AuthenticatorData
// ---------------------------------------------------------------------------

/// Attested credential data embedded inside [`AuthenticatorData`] when `AT` is set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttestedCredentialData {
    /// 16-byte Authenticator Attestation GUID.
    pub aaguid: [u8; 16],
    /// Credential identifier bytes.
    pub credential_id: Vec<u8>,
    /// Credential public key in COSE representation.
    pub public_key: CosePublicKey,
}

/// Binary WebAuthn authenticator data structure (WebAuthn Level 3 §6.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatorData {
    /// `SHA-256(rpId)`.
    pub rp_id_hash: [u8; 32],
    /// Bit flags (`UP`, `UV`, `BE`, `BS`, `AT`, `ED`).
    pub flags: u8,
    /// 32-bit big-endian signature counter.
    pub sign_count: u32,
    /// Present when `AUTH_FLAG_AT` is set.
    pub attested_credential_data: Option<AttestedCredentialData>,
    /// Present when `AUTH_FLAG_ED` is set.
    pub extensions: Option<CborValue>,
}

impl AuthenticatorData {
    /// Whether the User Present (`UP`) flag is set.
    pub fn user_present(&self) -> bool {
        (self.flags & AUTH_FLAG_UP) != 0
    }

    /// Whether the User Verified (`UV`) flag is set.
    pub fn user_verified(&self) -> bool {
        (self.flags & AUTH_FLAG_UV) != 0
    }

    /// Whether the Backup Eligibility (`BE`) flag is set.
    pub fn backup_eligible(&self) -> bool {
        (self.flags & AUTH_FLAG_BE) != 0
    }

    /// Whether the Backup State (`BS`) flag is set.
    pub fn backup_state(&self) -> bool {
        (self.flags & AUTH_FLAG_BS) != 0
    }

    /// Whether the Attested Credential Data (`AT`) flag is set.
    pub fn has_attested_credential_data(&self) -> bool {
        (self.flags & AUTH_FLAG_AT) != 0
    }

    /// Whether the Extension Data (`ED`) flag is set.
    pub fn has_extensions(&self) -> bool {
        (self.flags & AUTH_FLAG_ED) != 0
    }

    /// Serialize into WebAuthn binary `authData` bytes.
    pub fn encode(&self, limits: &WebAuthnLimits) -> Result<Vec<u8>, WebAuthnError> {
        let mut flags = self.flags;
        if self.attested_credential_data.is_some() {
            flags |= AUTH_FLAG_AT;
        } else {
            flags &= !AUTH_FLAG_AT;
        }
        if self.extensions.is_some() {
            flags |= AUTH_FLAG_ED;
        } else {
            flags &= !AUTH_FLAG_ED;
        }

        let mut out = Vec::with_capacity(37);
        out.extend_from_slice(&self.rp_id_hash);
        out.push(flags);
        out.extend_from_slice(&self.sign_count.to_be_bytes());

        if let Some(acd) = &self.attested_credential_data {
            if acd.credential_id.is_empty()
                || acd.credential_id.len() > limits.max_credential_id_bytes
            {
                return Err(WebAuthnError::LimitExceeded("credential_id"));
            }
            let id_len = u16::try_from(acd.credential_id.len())
                .map_err(|_| WebAuthnError::LimitExceeded("credential_id"))?;
            let pk_cbor = encode_cbor(&acd.public_key.to_cbor(), limits)?;
            out.extend_from_slice(&acd.aaguid);
            out.extend_from_slice(&id_len.to_be_bytes());
            out.extend_from_slice(&acd.credential_id);
            out.extend_from_slice(&pk_cbor);
        }

        if let Some(ext) = &self.extensions {
            let ext_cbor = encode_cbor(ext, limits)?;
            out.extend_from_slice(&ext_cbor);
        }

        Ok(out)
    }

    /// Parse WebAuthn binary `authData` bytes under `limits`.
    pub fn decode(bytes: &[u8], limits: &WebAuthnLimits) -> Result<Self, WebAuthnError> {
        if bytes.len() < 37 {
            return Err(WebAuthnError::InvalidAuthenticatorData(
                "authenticator data shorter than 37 bytes".into(),
            ));
        }
        let mut rp_id_hash = [0u8; 32];
        rp_id_hash.copy_from_slice(&bytes[0..32]);
        let flags = bytes[32];
        let sign_count = u32::from_be_bytes([bytes[33], bytes[34], bytes[35], bytes[36]]);
        let mut pos = 37;

        let attested_credential_data = if (flags & AUTH_FLAG_AT) != 0 {
            if bytes.len().saturating_sub(pos) < 18 {
                return Err(WebAuthnError::InvalidAuthenticatorData(
                    "truncated attested credential data header".into(),
                ));
            }
            let mut aaguid = [0u8; 16];
            aaguid.copy_from_slice(&bytes[pos..pos + 16]);
            pos += 16;
            let cred_id_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
            pos += 2;
            if cred_id_len == 0 || cred_id_len > limits.max_credential_id_bytes {
                return Err(WebAuthnError::LimitExceeded("credential_id"));
            }
            let id_end = pos.checked_add(cred_id_len).ok_or_else(|| {
                WebAuthnError::InvalidAuthenticatorData("credential ID length overflow".into())
            })?;
            let cred_id = bytes
                .get(pos..id_end)
                .ok_or_else(|| {
                    WebAuthnError::InvalidAuthenticatorData("truncated credential ID".into())
                })?
                .to_vec();
            pos = id_end;

            let (cose_val, consumed) = decode_cbor_prefix(&bytes[pos..], limits)?;
            pos += consumed;
            let public_key = CosePublicKey::from_cbor(&cose_val)?;
            Some(AttestedCredentialData {
                aaguid,
                credential_id: cred_id,
                public_key,
            })
        } else {
            None
        };

        let extensions = if (flags & AUTH_FLAG_ED) != 0 {
            let (ext_val, consumed) = decode_cbor_prefix(&bytes[pos..], limits)?;
            pos += consumed;
            Some(ext_val)
        } else {
            None
        };

        if pos != bytes.len() {
            return Err(WebAuthnError::InvalidAuthenticatorData(
                "trailing bytes in authenticator data".into(),
            ));
        }

        Ok(Self {
            rp_id_hash,
            flags,
            sign_count,
            attested_credential_data,
            extensions,
        })
    }
}

// ---------------------------------------------------------------------------
// ClientDataJson
// ---------------------------------------------------------------------------

/// Parsed `CollectedClientData` fields (WebAuthn Level 3 §5.8.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollectedClientData {
    /// `"webauthn.create"` or `"webauthn.get"`.
    pub ceremony_type: String,
    /// Base64url-encoded challenge (without padding).
    pub challenge: String,
    /// Serialized caller origin.
    pub origin: String,
    /// Whether the ceremony was invoked from a cross-origin iframe.
    pub cross_origin: bool,
}

/// Builder, parser, and verifier for WebAuthn `clientDataJSON`.
pub struct ClientDataJson;

impl ClientDataJson {
    /// Build a UTF-8 `clientDataJSON` byte payload.
    pub fn build(
        ceremony_type: &str,
        challenge: &[u8],
        origin: &str,
        cross_origin: bool,
        limits: &WebAuthnLimits,
    ) -> Result<Vec<u8>, WebAuthnError> {
        if challenge.is_empty() || challenge.len() > limits.max_challenge_bytes {
            return Err(WebAuthnError::InvalidChallenge);
        }
        let challenge_b64 = base64url_encode(challenge);
        let mut json = String::with_capacity(128 + challenge_b64.len() + origin.len());
        json.push_str("{\"type\":\"");
        push_json_escaped(&mut json, ceremony_type);
        json.push_str("\",\"challenge\":\"");
        json.push_str(&challenge_b64);
        json.push_str("\",\"origin\":\"");
        push_json_escaped(&mut json, origin);
        json.push_str("\",\"crossOrigin\":");
        json.push_str(if cross_origin { "true" } else { "false" });
        json.push('}');
        if json.len() > MAX_CLIENT_DATA_JSON_BYTES {
            return Err(WebAuthnError::LimitExceeded("clientDataJSON"));
        }
        Ok(json.into_bytes())
    }

    /// Compute `SHA-256(clientDataJSON)`.
    pub fn hash(bytes: &[u8]) -> [u8; 32] {
        sha256(bytes)
    }

    /// Parse a UTF-8 `clientDataJSON` object.
    pub fn parse(bytes: &[u8]) -> Result<CollectedClientData, WebAuthnError> {
        if bytes.len() > MAX_CLIENT_DATA_JSON_BYTES {
            return Err(WebAuthnError::LimitExceeded("clientDataJSON"));
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| WebAuthnError::InvalidClientDataJson("not valid UTF-8".into()))?;
        parse_client_data_json(text)
    }

    /// Parse and verify `clientDataJSON` against expected ceremony parameters.
    pub fn verify(
        bytes: &[u8],
        expected_type: &str,
        expected_challenge: &[u8],
        expected_origin: &str,
        limits: &WebAuthnLimits,
    ) -> Result<CollectedClientData, WebAuthnError> {
        if expected_challenge.is_empty() || expected_challenge.len() > limits.max_challenge_bytes {
            return Err(WebAuthnError::InvalidChallenge);
        }
        let parsed = Self::parse(bytes)?;
        if parsed.ceremony_type != expected_type {
            return Err(WebAuthnError::ClientDataTypeMismatch);
        }
        let expected_b64 = base64url_encode(expected_challenge);
        if parsed.challenge != expected_b64 {
            return Err(WebAuthnError::ChallengeMismatch);
        }
        let expected_origin_norm = Url::parse(expected_origin, None)
            .map(|u| u.origin().serialize())
            .unwrap_or_else(|_| expected_origin.to_owned());
        let parsed_origin_norm = Url::parse(&parsed.origin, None)
            .map(|u| u.origin().serialize())
            .unwrap_or_else(|_| parsed.origin.clone());
        if parsed_origin_norm != expected_origin_norm {
            return Err(WebAuthnError::OriginMismatch);
        }
        Ok(parsed)
    }
}

fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// Minimal bounded flat-object JSON parser for `CollectedClientData`.
fn parse_client_data_json(text: &str) -> Result<CollectedClientData, WebAuthnError> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;

    let skip_ws = |pos: &mut usize| {
        while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t' | b'\r' | b'\n') {
            *pos += 1;
        }
    };

    skip_ws(&mut pos);
    if bytes.get(pos) != Some(&b'{') {
        return Err(WebAuthnError::InvalidClientDataJson(
            "expected JSON object".into(),
        ));
    }
    pos += 1;

    let mut ceremony_type: Option<String> = None;
    let mut challenge: Option<String> = None;
    let mut origin: Option<String> = None;
    let mut cross_origin = false;
    let mut field_count = 0usize;

    loop {
        skip_ws(&mut pos);
        if bytes.get(pos) == Some(&b'}') {
            pos += 1;
            break;
        }
        if field_count > 0 {
            if bytes.get(pos) != Some(&b',') {
                return Err(WebAuthnError::InvalidClientDataJson(
                    "expected ',' between JSON fields".into(),
                ));
            }
            pos += 1;
            skip_ws(&mut pos);
        }
        field_count += 1;
        if field_count > 32 {
            return Err(WebAuthnError::InvalidClientDataJson(
                "too many fields in clientDataJSON".into(),
            ));
        }

        let key = parse_json_string(bytes, &mut pos)?;
        skip_ws(&mut pos);
        if bytes.get(pos) != Some(&b':') {
            return Err(WebAuthnError::InvalidClientDataJson(
                "expected ':' after key".into(),
            ));
        }
        pos += 1;
        skip_ws(&mut pos);

        match key.as_str() {
            "type" => ceremony_type = Some(parse_json_string(bytes, &mut pos)?),
            "challenge" => challenge = Some(parse_json_string(bytes, &mut pos)?),
            "origin" => origin = Some(parse_json_string(bytes, &mut pos)?),
            "crossOrigin" => cross_origin = parse_json_bool(bytes, &mut pos)?,
            _ => skip_json_scalar(bytes, &mut pos)?,
        }
    }

    skip_ws(&mut pos);
    if pos != bytes.len() {
        return Err(WebAuthnError::InvalidClientDataJson(
            "trailing characters after JSON object".into(),
        ));
    }

    Ok(CollectedClientData {
        ceremony_type: ceremony_type
            .ok_or_else(|| WebAuthnError::InvalidClientDataJson("missing 'type'".into()))?,
        challenge: challenge
            .ok_or_else(|| WebAuthnError::InvalidClientDataJson("missing 'challenge'".into()))?,
        origin: origin
            .ok_or_else(|| WebAuthnError::InvalidClientDataJson("missing 'origin'".into()))?,
        cross_origin,
    })
}

fn parse_json_string(bytes: &[u8], pos: &mut usize) -> Result<String, WebAuthnError> {
    if bytes.get(*pos) != Some(&b'"') {
        return Err(WebAuthnError::InvalidClientDataJson(
            "expected JSON string".into(),
        ));
    }
    *pos += 1;
    let mut out = String::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b == b'"' {
            *pos += 1;
            return Ok(out);
        }
        if b == b'\\' {
            *pos += 1;
            let esc = *bytes
                .get(*pos)
                .ok_or_else(|| WebAuthnError::InvalidClientDataJson("truncated escape".into()))?;
            *pos += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000c}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let hex_slice = bytes.get(*pos..*pos + 4).ok_or_else(|| {
                        WebAuthnError::InvalidClientDataJson("truncated \\u escape".into())
                    })?;
                    *pos += 4;
                    let hex_str = std::str::from_utf8(hex_slice).map_err(|_| {
                        WebAuthnError::InvalidClientDataJson("invalid \\u escape".into())
                    })?;
                    let code = u32::from_str_radix(hex_str, 16).map_err(|_| {
                        WebAuthnError::InvalidClientDataJson("invalid \\u hex".into())
                    })?;
                    let ch = char::from_u32(code).ok_or_else(|| {
                        WebAuthnError::InvalidClientDataJson("invalid Unicode scalar".into())
                    })?;
                    out.push(ch);
                }
                _ => {
                    return Err(WebAuthnError::InvalidClientDataJson(
                        "invalid JSON escape".into(),
                    ));
                }
            }
        } else if b < 0x20 {
            return Err(WebAuthnError::InvalidClientDataJson(
                "unescaped control character in JSON string".into(),
            ));
        } else {
            // Decode UTF-8 char starting at *pos.
            let rest = std::str::from_utf8(&bytes[*pos..])
                .map_err(|_| WebAuthnError::InvalidClientDataJson("invalid UTF-8".into()))?;
            let ch = rest.chars().next().ok_or_else(|| {
                WebAuthnError::InvalidClientDataJson("unexpected end of string".into())
            })?;
            out.push(ch);
            *pos += ch.len_utf8();
        }
    }
    Err(WebAuthnError::InvalidClientDataJson(
        "unterminated JSON string".into(),
    ))
}

fn parse_json_bool(bytes: &[u8], pos: &mut usize) -> Result<bool, WebAuthnError> {
    if bytes[*pos..].starts_with(b"true") {
        *pos += 4;
        Ok(true)
    } else if bytes[*pos..].starts_with(b"false") {
        *pos += 5;
        Ok(false)
    } else {
        Err(WebAuthnError::InvalidClientDataJson(
            "expected JSON boolean".into(),
        ))
    }
}

fn skip_json_scalar(bytes: &[u8], pos: &mut usize) -> Result<(), WebAuthnError> {
    match bytes.get(*pos) {
        Some(b'"') => {
            let _ = parse_json_string(bytes, pos)?;
            Ok(())
        }
        Some(b't') if bytes[*pos..].starts_with(b"true") => {
            *pos += 4;
            Ok(())
        }
        Some(b'f') if bytes[*pos..].starts_with(b"false") => {
            *pos += 5;
            Ok(())
        }
        Some(b'n') if bytes[*pos..].starts_with(b"null") => {
            *pos += 4;
            Ok(())
        }
        Some(b) if b.is_ascii_digit() || *b == b'-' => {
            while *pos < bytes.len()
                && (bytes[*pos].is_ascii_digit()
                    || matches!(bytes[*pos], b'-' | b'+' | b'.' | b'e' | b'E'))
            {
                *pos += 1;
            }
            Ok(())
        }
        _ => Err(WebAuthnError::InvalidClientDataJson(
            "unsupported JSON value in clientDataJSON".into(),
        )),
    }
}

// ---------------------------------------------------------------------------
// Ceremony Options, Responses & Stored Credentials
// ---------------------------------------------------------------------------

/// Options for `navigator.credentials.create({ publicKey })`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicKeyCredentialCreationOptions {
    /// Relying Party identifier (domain).
    pub rp_id: String,
    /// Human-readable Relying Party name.
    pub rp_name: String,
    /// Opaque user handle bytes.
    pub user_id: Vec<u8>,
    /// Human-readable user account name.
    pub user_name: String,
    /// Server-generated challenge bytes.
    pub challenge: Vec<u8>,
    /// Ordered list of acceptable COSE algorithms.
    pub pub_key_cred_params: Vec<CoseAlgorithm>,
    /// User verification requirement.
    pub user_verification: UserVerificationRequirement,
    /// Credential IDs that must not already exist on the authenticator.
    pub exclude_credentials: Vec<Vec<u8>>,
}

/// Options for `navigator.credentials.get({ publicKey })`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicKeyCredentialRequestOptions {
    /// Relying Party identifier (domain).
    pub rp_id: String,
    /// Server-generated challenge bytes.
    pub challenge: Vec<u8>,
    /// Allowed credential IDs (empty allows discoverable credentials for `rp_id`).
    pub allow_credentials: Vec<Vec<u8>>,
    /// User verification requirement.
    pub user_verification: UserVerificationRequirement,
}

/// Output of a WebAuthn registration (`make_credential`) ceremony.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegistrationResponse {
    /// Newly generated credential ID.
    pub credential_id: Vec<u8>,
    /// UTF-8 `clientDataJSON` bytes.
    pub client_data_json: Vec<u8>,
    /// Raw `authData` bytes.
    pub authenticator_data: Vec<u8>,
    /// CBOR-encoded attestation object (`fmt = "none"`).
    pub attestation_object: Vec<u8>,
    /// Newly generated credential public key.
    pub public_key: CosePublicKey,
}

/// Output of a WebAuthn authentication (`get_assertion`) ceremony.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssertionResponse {
    /// Matched credential ID.
    pub credential_id: Vec<u8>,
    /// UTF-8 `clientDataJSON` bytes.
    pub client_data_json: Vec<u8>,
    /// Raw `authData` bytes.
    pub authenticator_data: Vec<u8>,
    /// Cryptographic signature over `authData || SHA-256(clientDataJSON)`.
    pub signature: Vec<u8>,
    /// User handle associated with the credential.
    pub user_handle: Vec<u8>,
}

/// Relying-party persisted credential state used to verify future assertions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredCredential {
    /// Credential identifier.
    pub credential_id: Vec<u8>,
    /// Normalized Relying Party ID.
    pub rp_id: String,
    /// User handle bytes.
    pub user_handle: Vec<u8>,
    /// Verified COSE public key.
    pub public_key: CosePublicKey,
    /// Last verified signature counter.
    pub sign_count: u32,
    /// Whether the credential is backup-eligible (`BE`).
    pub backup_eligible: bool,
    /// Whether the credential is currently backed up (`BS`).
    pub backup_state: bool,
}

/// Result of verifying a [`RegistrationResponse`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedRegistration {
    /// Credential record ready to be stored by the Relying Party.
    pub credential: StoredCredential,
    /// Authenticator flags observed during registration.
    pub flags: u8,
}

/// Result of verifying an [`AssertionResponse`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedAssertion {
    /// Updated signature counter to persist on the [`StoredCredential`].
    pub new_sign_count: u32,
    /// Authenticator flags observed during assertion.
    pub flags: u8,
}

// ---------------------------------------------------------------------------
// AuthenticatorProvider & VirtualAuthenticator
// ---------------------------------------------------------------------------

/// Abstraction over a platform or roaming WebAuthn authenticator.
pub trait AuthenticatorProvider {
    /// Create a new public-key credential for `origin` and `options`.
    fn make_credential(
        &mut self,
        origin: &str,
        options: &PublicKeyCredentialCreationOptions,
    ) -> Result<RegistrationResponse, WebAuthnError>;

    /// Produce a signed assertion for `origin` and `options`.
    fn get_assertion(
        &mut self,
        origin: &str,
        options: &PublicKeyCredentialRequestOptions,
    ) -> Result<AssertionResponse, WebAuthnError>;
}

enum VirtualKeyPair {
    Es256 {
        key_pair: EcdsaKeyPair,
        public_key: CosePublicKey,
    },
    Ed25519 {
        key_pair: Ed25519KeyPair,
        public_key: CosePublicKey,
    },
}

impl VirtualKeyPair {
    fn generate(alg: CoseAlgorithm, rng: &SystemRandom) -> Result<Self, WebAuthnError> {
        match alg {
            CoseAlgorithm::Es256 => {
                let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, rng)
                    .map_err(|_| WebAuthnError::CryptoError("ES256 keygen failed".into()))?;
                let key_pair =
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), rng)
                        .map_err(|_| {
                            WebAuthnError::CryptoError("ES256 PKCS#8 parse failed".into())
                        })?;
                let pk_bytes = key_pair.public_key().as_ref();
                if pk_bytes.len() != P256_UNCOMPRESSED_KEY_LEN || pk_bytes[0] != 0x04 {
                    return Err(WebAuthnError::CryptoError(
                        "unexpected P-256 public key format".into(),
                    ));
                }
                let mut x = [0u8; 32];
                let mut y = [0u8; 32];
                x.copy_from_slice(&pk_bytes[1..33]);
                y.copy_from_slice(&pk_bytes[33..65]);
                Ok(Self::Es256 {
                    key_pair,
                    public_key: CosePublicKey::Es256 { x, y },
                })
            }
            CoseAlgorithm::EdDsa => {
                let pkcs8 = Ed25519KeyPair::generate_pkcs8(rng)
                    .map_err(|_| WebAuthnError::CryptoError("Ed25519 keygen failed".into()))?;
                let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| {
                    WebAuthnError::CryptoError("Ed25519 PKCS#8 parse failed".into())
                })?;
                let pk_bytes = key_pair.public_key().as_ref();
                let x: [u8; 32] = pk_bytes.try_into().map_err(|_| {
                    WebAuthnError::CryptoError("unexpected Ed25519 public key length".into())
                })?;
                Ok(Self::Ed25519 {
                    key_pair,
                    public_key: CosePublicKey::Ed25519 { x },
                })
            }
        }
    }

    fn public_key(&self) -> CosePublicKey {
        match self {
            Self::Es256 { public_key, .. } | Self::Ed25519 { public_key, .. } => public_key.clone(),
        }
    }

    fn sign(&self, message: &[u8], rng: &SystemRandom) -> Result<Vec<u8>, WebAuthnError> {
        match self {
            Self::Es256 { key_pair, .. } => key_pair
                .sign(rng, message)
                .map(|sig| sig.as_ref().to_vec())
                .map_err(|_| WebAuthnError::CryptoError("ES256 signing failed".into())),
            Self::Ed25519 { key_pair, .. } => Ok(key_pair.sign(message).as_ref().to_vec()),
        }
    }
}

struct VirtualCredentialRecord {
    credential_id: Vec<u8>,
    user_handle: Vec<u8>,
    key_pair: VirtualKeyPair,
    sign_count: u32,
}

/// Safe-Rust virtual WebAuthn authenticator backed by `ring` (ES256 & Ed25519).
pub struct VirtualAuthenticator {
    limits: WebAuthnLimits,
    rng: SystemRandom,
    aaguid: [u8; 16],
    user_present: bool,
    user_verified: bool,
    backup_eligible: bool,
    backup_state: bool,
    sign_count_increment: u32,
    credentials_by_rp: HashMap<String, Vec<VirtualCredentialRecord>>,
}

impl Default for VirtualAuthenticator {
    fn default() -> Self {
        Self::new(WebAuthnLimits::default())
    }
}

impl VirtualAuthenticator {
    /// Create a new virtual authenticator with the given resource limits.
    pub fn new(limits: WebAuthnLimits) -> Self {
        Self {
            limits,
            rng: SystemRandom::new(),
            aaguid: [0u8; 16],
            user_present: true,
            user_verified: true,
            backup_eligible: true,
            backup_state: false,
            sign_count_increment: 1,
            credentials_by_rp: HashMap::new(),
        }
    }

    /// Configure whether the virtual authenticator reports user presence (`UP`).
    pub fn set_user_present(&mut self, present: bool) {
        self.user_present = present;
    }

    /// Configure whether the virtual authenticator can perform user verification (`UV`).
    pub fn set_user_verified(&mut self, verified: bool) {
        self.user_verified = verified;
    }

    /// Configure the per-assertion `signCount` increment (default `1`).
    /// Setting to `0` simulates a counter that does not advance (useful for
    /// clone-detection tests).
    pub fn set_sign_count_increment(&mut self, increment: u32) {
        self.sign_count_increment = increment;
    }

    /// Return the number of stored credentials for `rp_id`.
    pub fn credential_count(&self, rp_id: &str) -> usize {
        self.credentials_by_rp
            .get(&rp_id.to_ascii_lowercase())
            .map_or(0, Vec::len)
    }

    fn compute_flags(
        &self,
        uv_req: UserVerificationRequirement,
        with_at: bool,
    ) -> Result<u8, WebAuthnError> {
        if !self.user_present {
            return Err(WebAuthnError::UserPresenceRequired);
        }
        let uv_set = match uv_req {
            UserVerificationRequirement::Required => {
                if !self.user_verified {
                    return Err(WebAuthnError::UserVerificationRequired);
                }
                true
            }
            UserVerificationRequirement::Preferred => self.user_verified,
            UserVerificationRequirement::Discouraged => false,
        };
        let mut flags = AUTH_FLAG_UP;
        if uv_set {
            flags |= AUTH_FLAG_UV;
        }
        if self.backup_eligible {
            flags |= AUTH_FLAG_BE;
        }
        if self.backup_state {
            flags |= AUTH_FLAG_BS;
        }
        if with_at {
            flags |= AUTH_FLAG_AT;
        }
        Ok(flags)
    }
}

impl AuthenticatorProvider for VirtualAuthenticator {
    fn make_credential(
        &mut self,
        origin: &str,
        options: &PublicKeyCredentialCreationOptions,
    ) -> Result<RegistrationResponse, WebAuthnError> {
        // 1. Validate all inputs before mutating state.
        rp_id_matches_origin(&options.rp_id, origin)?;
        let (normalized_origin, _) = parse_secure_domain_origin(origin)?;
        let rp_id_lower = options.rp_id.to_ascii_lowercase();

        if options.challenge.is_empty() || options.challenge.len() > self.limits.max_challenge_bytes
        {
            return Err(WebAuthnError::InvalidChallenge);
        }
        let chosen_alg = options
            .pub_key_cred_params
            .first()
            .copied()
            .ok_or(WebAuthnError::UnsupportedAlgorithm)?;

        let flags = self.compute_flags(options.user_verification, true)?;

        if let Some(existing) = self.credentials_by_rp.get(&rp_id_lower) {
            for cred in existing {
                if options
                    .exclude_credentials
                    .iter()
                    .any(|excluded| excluded == &cred.credential_id)
                {
                    return Err(WebAuthnError::CredentialAlreadyExists);
                }
            }
            if existing.len() >= self.limits.max_credentials_per_rp {
                return Err(WebAuthnError::CredentialLimitExceeded);
            }
        }

        // 2. Generate key pair and random 32-byte credential ID.
        let key_pair = VirtualKeyPair::generate(chosen_alg, &self.rng)?;
        let mut cred_id = vec![0u8; 32];
        self.rng
            .fill(&mut cred_id)
            .map_err(|_| WebAuthnError::CryptoError("RNG failure".into()))?;
        let public_key = key_pair.public_key();

        // 3. Build clientDataJSON, authenticatorData, and attestationObject.
        let client_data_json = ClientDataJson::build(
            "webauthn.create",
            &options.challenge,
            &normalized_origin,
            false,
            &self.limits,
        )?;
        let initial_sign_count = self.sign_count_increment;
        let auth_data = AuthenticatorData {
            rp_id_hash: sha256(rp_id_lower.as_bytes()),
            flags,
            sign_count: initial_sign_count,
            attested_credential_data: Some(AttestedCredentialData {
                aaguid: self.aaguid,
                credential_id: cred_id.clone(),
                public_key: public_key.clone(),
            }),
            extensions: None,
        };
        let auth_data_bytes = auth_data.encode(&self.limits)?;
        let att_obj_cbor = CborValue::Map(vec![
            (
                CborValue::Text("fmt".into()),
                CborValue::Text("none".into()),
            ),
            (
                CborValue::Text("attStmt".into()),
                CborValue::Map(Vec::new()),
            ),
            (
                CborValue::Text("authData".into()),
                CborValue::Bytes(auth_data_bytes.clone()),
            ),
        ]);
        let attestation_object = encode_cbor(&att_obj_cbor, &self.limits)?;

        // 4. Commit credential record atomically.
        self.credentials_by_rp
            .entry(rp_id_lower)
            .or_default()
            .push(VirtualCredentialRecord {
                credential_id: cred_id.clone(),
                user_handle: options.user_id.clone(),
                key_pair,
                sign_count: initial_sign_count,
            });

        Ok(RegistrationResponse {
            credential_id: cred_id,
            client_data_json,
            authenticator_data: auth_data_bytes,
            attestation_object,
            public_key,
        })
    }

    fn get_assertion(
        &mut self,
        origin: &str,
        options: &PublicKeyCredentialRequestOptions,
    ) -> Result<AssertionResponse, WebAuthnError> {
        // 1. Validate inputs before mutating counter.
        rp_id_matches_origin(&options.rp_id, origin)?;
        let (normalized_origin, _) = parse_secure_domain_origin(origin)?;
        let rp_id_lower = options.rp_id.to_ascii_lowercase();

        if options.challenge.is_empty() || options.challenge.len() > self.limits.max_challenge_bytes
        {
            return Err(WebAuthnError::InvalidChallenge);
        }
        let flags = self.compute_flags(options.user_verification, false)?;

        let creds = self
            .credentials_by_rp
            .get_mut(&rp_id_lower)
            .ok_or(WebAuthnError::CredentialNotFound)?;
        let matched = if options.allow_credentials.is_empty() {
            creds.last_mut()
        } else {
            creds.iter_mut().find(|c| {
                options
                    .allow_credentials
                    .iter()
                    .any(|allowed| allowed == &c.credential_id)
            })
        }
        .ok_or(WebAuthnError::CredentialNotFound)?;

        let next_sign_count = matched.sign_count.saturating_add(self.sign_count_increment);
        let client_data_json = ClientDataJson::build(
            "webauthn.get",
            &options.challenge,
            &normalized_origin,
            false,
            &self.limits,
        )?;
        let auth_data = AuthenticatorData {
            rp_id_hash: sha256(rp_id_lower.as_bytes()),
            flags,
            sign_count: next_sign_count,
            attested_credential_data: None,
            extensions: None,
        };
        let auth_data_bytes = auth_data.encode(&self.limits)?;

        // Signature input: authData || SHA-256(clientDataJSON)
        let client_data_hash = ClientDataJson::hash(&client_data_json);
        let mut signed_payload = Vec::with_capacity(auth_data_bytes.len() + 32);
        signed_payload.extend_from_slice(&auth_data_bytes);
        signed_payload.extend_from_slice(&client_data_hash);

        let signature = matched.key_pair.sign(&signed_payload, &self.rng)?;
        matched.sign_count = next_sign_count;

        Ok(AssertionResponse {
            credential_id: matched.credential_id.clone(),
            client_data_json,
            authenticator_data: auth_data_bytes,
            signature,
            user_handle: matched.user_handle.clone(),
        })
    }
}

// ---------------------------------------------------------------------------
// Relying-Party Verification Functions
// ---------------------------------------------------------------------------

/// Verify a WebAuthn registration response using default [`WebAuthnLimits`]
/// and `require_uv = false`.
pub fn verify_registration(
    origin: &str,
    expected_challenge: &[u8],
    rp_id: &str,
    response: &RegistrationResponse,
) -> Result<VerifiedRegistration, WebAuthnError> {
    verify_registration_with_options(
        origin,
        expected_challenge,
        rp_id,
        response,
        false,
        &WebAuthnLimits::default(),
    )
}

/// Verify a WebAuthn registration response with explicit UV requirement and
/// [`WebAuthnLimits`] (WebAuthn Level 3 §7.1).
pub fn verify_registration_with_options(
    origin: &str,
    expected_challenge: &[u8],
    rp_id: &str,
    response: &RegistrationResponse,
    require_uv: bool,
    limits: &WebAuthnLimits,
) -> Result<VerifiedRegistration, WebAuthnError> {
    rp_id_matches_origin(rp_id, origin)?;
    let (normalized_origin, _) = parse_secure_domain_origin(origin)?;
    let rp_id_lower = rp_id.to_ascii_lowercase();

    ClientDataJson::verify(
        &response.client_data_json,
        "webauthn.create",
        expected_challenge,
        &normalized_origin,
        limits,
    )?;

    // Decode attestationObject CBOR and extract authData.
    let att_cbor = decode_cbor(&response.attestation_object, limits)?;
    let auth_data_bytes = att_cbor
        .map_get_text("authData")
        .and_then(CborValue::as_bytes)
        .ok_or_else(|| {
            WebAuthnError::InvalidAttestationObject("missing authData in attestationObject".into())
        })?;
    if auth_data_bytes != response.authenticator_data.as_slice() {
        return Err(WebAuthnError::InvalidAttestationObject(
            "attestationObject authData does not match response authenticator_data".into(),
        ));
    }

    let auth_data = AuthenticatorData::decode(auth_data_bytes, limits)?;
    if auth_data.rp_id_hash != sha256(rp_id_lower.as_bytes()) {
        return Err(WebAuthnError::RpIdMismatch);
    }
    if !auth_data.user_present() {
        return Err(WebAuthnError::UserPresenceRequired);
    }
    if require_uv && !auth_data.user_verified() {
        return Err(WebAuthnError::UserVerificationRequired);
    }
    let backup_eligible = auth_data.backup_eligible();
    let backup_state = auth_data.backup_state();
    let acd = auth_data.attested_credential_data.ok_or_else(|| {
        WebAuthnError::InvalidAuthenticatorData("missing attested credential data".into())
    })?;
    if acd.credential_id != response.credential_id {
        return Err(WebAuthnError::InvalidAuthenticatorData(
            "credential ID mismatch".into(),
        ));
    }

    Ok(VerifiedRegistration {
        credential: StoredCredential {
            credential_id: acd.credential_id,
            rp_id: rp_id_lower,
            user_handle: Vec::new(),
            public_key: acd.public_key,
            sign_count: auth_data.sign_count,
            backup_eligible,
            backup_state,
        },
        flags: auth_data.flags,
    })
}

/// Verify a WebAuthn assertion response using default [`WebAuthnLimits`] and
/// `require_uv = false`.
pub fn verify_assertion(
    origin: &str,
    expected_challenge: &[u8],
    rp_id: &str,
    stored_credential: &StoredCredential,
    response: &AssertionResponse,
) -> Result<VerifiedAssertion, WebAuthnError> {
    verify_assertion_with_options(
        origin,
        expected_challenge,
        rp_id,
        stored_credential,
        response,
        false,
        &WebAuthnLimits::default(),
    )
}

/// Verify a WebAuthn assertion response with explicit UV requirement and
/// [`WebAuthnLimits`] (WebAuthn Level 3 §7.2).
///
/// Checks `rpIdHash`, `UP` (and `UV` when required), cryptographic signature
/// over `authData || SHA-256(clientDataJSON)` via `ring::signature::UnparsedPublicKey`,
/// and monotonic `signCount` progression (returning
/// [`WebAuthnError::ClonedAuthenticator`] on rollback or replay when either
/// counter is non-zero).
pub fn verify_assertion_with_options(
    origin: &str,
    expected_challenge: &[u8],
    rp_id: &str,
    stored_credential: &StoredCredential,
    response: &AssertionResponse,
    require_uv: bool,
    limits: &WebAuthnLimits,
) -> Result<VerifiedAssertion, WebAuthnError> {
    rp_id_matches_origin(rp_id, origin)?;
    let (normalized_origin, _) = parse_secure_domain_origin(origin)?;
    let rp_id_lower = rp_id.to_ascii_lowercase();

    if stored_credential.rp_id.to_ascii_lowercase() != rp_id_lower {
        return Err(WebAuthnError::RpIdMismatch);
    }
    if stored_credential.credential_id != response.credential_id {
        return Err(WebAuthnError::CredentialNotFound);
    }

    ClientDataJson::verify(
        &response.client_data_json,
        "webauthn.get",
        expected_challenge,
        &normalized_origin,
        limits,
    )?;

    let auth_data = AuthenticatorData::decode(&response.authenticator_data, limits)?;
    if auth_data.rp_id_hash != sha256(rp_id_lower.as_bytes()) {
        return Err(WebAuthnError::RpIdMismatch);
    }
    if !auth_data.user_present() {
        return Err(WebAuthnError::UserPresenceRequired);
    }
    if require_uv && !auth_data.user_verified() {
        return Err(WebAuthnError::UserVerificationRequired);
    }

    // Verify signature over `authData || SHA-256(clientDataJSON)`.
    let client_data_hash = ClientDataJson::hash(&response.client_data_json);
    let mut signed_payload = Vec::with_capacity(response.authenticator_data.len() + 32);
    signed_payload.extend_from_slice(&response.authenticator_data);
    signed_payload.extend_from_slice(&client_data_hash);

    stored_credential
        .public_key
        .verify(&signed_payload, &response.signature)?;

    // WebAuthn Level 3 §7.2 step 21: signature counter clone detection.
    if (auth_data.sign_count != 0 || stored_credential.sign_count != 0)
        && auth_data.sign_count <= stored_credential.sign_count
    {
        return Err(WebAuthnError::ClonedAuthenticator {
            stored: stored_credential.sign_count,
            received: auth_data.sign_count,
        });
    }

    Ok(VerifiedAssertion {
        new_sign_count: auth_data.sign_count,
        flags: auth_data.flags,
    })
}

// ---------------------------------------------------------------------------
// Payment Request Validation (`devices.payments`)
// ---------------------------------------------------------------------------

/// Errors produced by Payment Request validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaymentError {
    /// Payment Request API requires a secure context (`https://` or `http://localhost`).
    InsecureContext,
    /// Payment Request `show()` requires transient user activation.
    UserActivationRequired,
    /// Currency code is not a valid 3-letter uppercase ISO 4217 code.
    InvalidCurrency(String),
    /// Monetary amount string is not a valid decimal monetary value.
    InvalidAmount(String),
    /// `PaymentDetails.total.amount.value` must not be negative.
    NegativeTotal,
    /// Payment method identifier is neither a valid `https://` URL nor a standardized short name.
    InvalidMethodIdentifier(String),
    /// Duplicate payment method identifier in the same request.
    DuplicateMethodIdentifier(String),
    /// None of the requested payment methods are registered in the handler registry.
    MethodNotSupported,
    /// `PaymentItem.label` must not be empty.
    EmptyLabel,
    /// A configured resource limit was exceeded.
    LimitExceeded(&'static str),
}

impl fmt::Display for PaymentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsecureContext => f.write_str("Payment Request requires a secure context"),
            Self::UserActivationRequired => f.write_str("Payment Request requires user activation"),
            Self::InvalidCurrency(c) => write!(f, "invalid ISO 4217 currency code: {c}"),
            Self::InvalidAmount(a) => write!(f, "invalid monetary amount: {a}"),
            Self::NegativeTotal => f.write_str("payment total cannot be negative"),
            Self::InvalidMethodIdentifier(m) => {
                write!(f, "invalid payment method identifier: {m}")
            }
            Self::DuplicateMethodIdentifier(m) => {
                write!(f, "duplicate payment method identifier: {m}")
            }
            Self::MethodNotSupported => f.write_str("no requested payment method is supported"),
            Self::EmptyLabel => f.write_str("payment item label cannot be empty"),
            Self::LimitExceeded(what) => write!(f, "payment limit exceeded: {what}"),
        }
    }
}

impl std::error::Error for PaymentError {}

/// A validated W3C Payment Request `PaymentCurrencyAmount`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurrencyAmount {
    currency: String,
    value: String,
}

impl CurrencyAmount {
    /// Construct and validate a [`CurrencyAmount`].
    ///
    /// - `currency` must be a 3-letter ASCII uppercase ISO 4217 code (e.g. `"USD"`).
    /// - `value` must match the W3C Payment Request valid decimal monetary value
    ///   grammar: `^-?[0-9]+(\.[0-9]+)?$`.
    pub fn new(currency: &str, value: &str) -> Result<Self, PaymentError> {
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(PaymentError::InvalidCurrency(currency.to_owned()));
        }
        if !is_valid_decimal_monetary_value(value) {
            return Err(PaymentError::InvalidAmount(value.to_owned()));
        }
        Ok(Self {
            currency: currency.to_owned(),
            value: value.to_owned(),
        })
    }

    /// Return the 3-letter uppercase ISO 4217 currency code.
    pub fn currency(&self) -> &str {
        &self.currency
    }

    /// Return the validated decimal monetary amount string.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Return `true` if `value` starts with `-` (negative per Payment Request §5.1).
    pub fn is_negative(&self) -> bool {
        self.value.starts_with('-')
    }
}

fn is_valid_decimal_monetary_value(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let rest = value.strip_prefix('-').unwrap_or(value);
    if rest.is_empty() {
        return false;
    }
    if let Some((int_part, frac_part)) = rest.split_once('.') {
        !int_part.is_empty()
            && !frac_part.is_empty()
            && int_part.bytes().all(|b| b.is_ascii_digit())
            && frac_part.bytes().all(|b| b.is_ascii_digit())
    } else {
        rest.bytes().all(|b| b.is_ascii_digit())
    }
}

/// A validated W3C Payment Request `PaymentItem`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaymentItem {
    label: String,
    amount: CurrencyAmount,
    pending: bool,
}

impl PaymentItem {
    /// Create a validated [`PaymentItem`].
    pub fn new(label: &str, amount: CurrencyAmount, pending: bool) -> Result<Self, PaymentError> {
        if label.trim().is_empty() {
            return Err(PaymentError::EmptyLabel);
        }
        Ok(Self {
            label: label.to_owned(),
            amount,
            pending,
        })
    }

    /// Return the item label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Return the item amount.
    pub fn amount(&self) -> &CurrencyAmount {
        &self.amount
    }

    /// Return whether the amount is pending final calculation.
    pub fn pending(&self) -> bool {
        self.pending
    }
}

/// Validated W3C Payment Request `PaymentDetailsInit`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaymentDetails {
    id: Option<String>,
    total: PaymentItem,
    display_items: Vec<PaymentItem>,
}

impl PaymentDetails {
    /// Construct validated [`PaymentDetails`], rejecting negative `total` values
    /// and display item counts exceeding [`MAX_PAYMENT_DISPLAY_ITEMS`].
    pub fn new(
        id: Option<String>,
        total: PaymentItem,
        display_items: Vec<PaymentItem>,
    ) -> Result<Self, PaymentError> {
        if total.amount().is_negative() {
            return Err(PaymentError::NegativeTotal);
        }
        if display_items.len() > MAX_PAYMENT_DISPLAY_ITEMS {
            return Err(PaymentError::LimitExceeded("display_items"));
        }
        Ok(Self {
            id,
            total,
            display_items,
        })
    }

    /// Return the optional transaction ID.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Return the total payment item.
    pub fn total(&self) -> &PaymentItem {
        &self.total
    }

    /// Return the line-item breakdown.
    pub fn display_items(&self) -> &[PaymentItem] {
        &self.display_items
    }
}

/// Validate a W3C Payment Method Identifier (PMI §2).
///
/// Accepts either:
/// - A URL-based PMI: an `https://` URL with a host and no credentials.
/// - A standardized PMI: lowercase ASCII `[a-z0-9]` segments separated by single `-`.
pub fn validate_payment_method_identifier(identifier: &str) -> Result<(), PaymentError> {
    if identifier.is_empty() || identifier.len() > 256 {
        return Err(PaymentError::InvalidMethodIdentifier(identifier.to_owned()));
    }
    if identifier.contains("://") {
        let url = Url::parse(identifier, None)
            .map_err(|_| PaymentError::InvalidMethodIdentifier(identifier.to_owned()))?;
        if url.scheme() != "https"
            || url.host().is_none()
            || !url.username().is_empty()
            || !url.password().is_empty()
        {
            return Err(PaymentError::InvalidMethodIdentifier(identifier.to_owned()));
        }
        return Ok(());
    }

    // Standardized short name: `^[a-z0-9]+(-[a-z0-9]+)*$`
    if identifier.len() > 64 {
        return Err(PaymentError::InvalidMethodIdentifier(identifier.to_owned()));
    }
    let valid_short = identifier.split('-').all(|seg| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    });
    if !valid_short {
        return Err(PaymentError::InvalidMethodIdentifier(identifier.to_owned()));
    }
    Ok(())
}

/// A validated W3C Payment Request `PaymentMethodData` entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaymentMethodData {
    supported_methods: String,
    data_json: Option<String>,
}

impl PaymentMethodData {
    /// Construct and validate a [`PaymentMethodData`] entry.
    pub fn new(supported_methods: &str, data_json: Option<String>) -> Result<Self, PaymentError> {
        validate_payment_method_identifier(supported_methods)?;
        Ok(Self {
            supported_methods: supported_methods.to_owned(),
            data_json,
        })
    }

    /// Return the validated payment method identifier.
    pub fn supported_methods(&self) -> &str {
        &self.supported_methods
    }

    /// Return optional method-specific JSON data.
    pub fn data_json(&self) -> Option<&str> {
        self.data_json.as_deref()
    }
}

/// Registry of supported payment handlers enforcing secure-context,
/// user-activation, and method-identifier validation.
#[derive(Clone, Debug, Default)]
pub struct PaymentHandlerRegistry {
    handlers: Vec<String>,
}

impl PaymentHandlerRegistry {
    /// Create an empty payment handler registry.
    pub fn new() -> Self {
        Self {
            handlers: Vec::new(),
        }
    }

    /// Register a supported payment method identifier.
    pub fn register(&mut self, method_identifier: &str) -> Result<(), PaymentError> {
        validate_payment_method_identifier(method_identifier)?;
        if self.handlers.iter().any(|m| m == method_identifier) {
            return Err(PaymentError::DuplicateMethodIdentifier(
                method_identifier.to_owned(),
            ));
        }
        if self.handlers.len() >= MAX_PAYMENT_HANDLERS {
            return Err(PaymentError::LimitExceeded("payment_handlers"));
        }
        self.handlers.push(method_identifier.to_owned());
        Ok(())
    }

    /// Return whether `method_identifier` is registered.
    pub fn supports(&self, method_identifier: &str) -> bool {
        self.handlers.iter().any(|m| m == method_identifier)
    }

    /// Validate a payment request against secure context, transient user
    /// activation, method uniqueness, and registered handlers.
    ///
    /// Returns the first matching registered payment method identifier.
    pub fn validate_request(
        &self,
        origin_url: &str,
        user_activated: bool,
        methods: &[PaymentMethodData],
        details: &PaymentDetails,
    ) -> Result<String, PaymentError> {
        if parse_secure_domain_origin(origin_url).is_err() {
            return Err(PaymentError::InsecureContext);
        }
        if !user_activated {
            return Err(PaymentError::UserActivationRequired);
        }
        if details.total().amount().is_negative() {
            return Err(PaymentError::NegativeTotal);
        }
        if methods.is_empty() {
            return Err(PaymentError::MethodNotSupported);
        }

        let mut seen: Vec<&str> = Vec::with_capacity(methods.len());
        let mut matched: Option<&str> = None;
        for method in methods {
            let id = method.supported_methods();
            if seen.contains(&id) {
                return Err(PaymentError::DuplicateMethodIdentifier(id.to_owned()));
            }
            seen.push(id);
            if matched.is_none() && self.supports(id) {
                matched = Some(id);
            }
        }

        matched
            .map(str::to_owned)
            .ok_or(PaymentError::MethodNotSupported)
    }
}

// ---------------------------------------------------------------------------
// Notifications, Push & Badging Validation (`devices.notifications`)
// ---------------------------------------------------------------------------

/// Errors produced by Notifications, Push, and VAPID validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotificationError {
    /// Notifications and Push require a secure context.
    InsecureContext,
    /// Notification permission is denied.
    PermissionDenied,
    /// Push `p256dh` key length was not 65 bytes.
    InvalidP256dhKeyLength(usize),
    /// Push `p256dh` key did not start with `0x04` or had all-zero coordinates.
    InvalidP256dhKeyFormat,
    /// Push `auth` secret length was not 16 bytes.
    InvalidAuthSecretLength(usize),
    /// VAPID application server key or subject was invalid.
    InvalidVapidKey(String),
    /// Push subscription endpoint was not a valid `https://` URL.
    InvalidEndpoint(String),
}

impl fmt::Display for NotificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsecureContext => f.write_str("Notifications/Push require a secure context"),
            Self::PermissionDenied => f.write_str("notification permission denied"),
            Self::InvalidP256dhKeyLength(len) => {
                write!(f, "p256dh key must be 65 bytes, got {len}")
            }
            Self::InvalidP256dhKeyFormat => {
                f.write_str("p256dh key must be an uncompressed P-256 point (0x04 || x || y)")
            }
            Self::InvalidAuthSecretLength(len) => {
                write!(f, "push auth secret must be 16 bytes, got {len}")
            }
            Self::InvalidVapidKey(msg) => write!(f, "invalid VAPID key: {msg}"),
            Self::InvalidEndpoint(msg) => write!(f, "invalid push endpoint: {msg}"),
        }
    }
}

impl std::error::Error for NotificationError {}

/// Notification permission state (Notifications API §4).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NotificationPermission {
    /// User has not yet made a decision (`"default"`).
    #[default]
    Default,
    /// User granted permission (`"granted"`).
    Granted,
    /// User denied permission (`"denied"`).
    Denied,
}

impl NotificationPermission {
    /// Return the standard DOM string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Granted => "granted",
            Self::Denied => "denied",
        }
    }

    /// Return `true` only when permission is [`NotificationPermission::Granted`].
    pub fn can_show(self) -> bool {
        self == Self::Granted
    }
}

/// Validated Web Push subscription encryption keys (RFC 8291).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PushSubscriptionKeys {
    p256dh: [u8; P256_UNCOMPRESSED_KEY_LEN],
    auth: [u8; PUSH_AUTH_SECRET_LEN],
}

fn validate_uncompressed_p256_point(
    bytes: &[u8],
) -> Result<[u8; P256_UNCOMPRESSED_KEY_LEN], NotificationError> {
    if bytes.len() != P256_UNCOMPRESSED_KEY_LEN {
        return Err(NotificationError::InvalidP256dhKeyLength(bytes.len()));
    }
    if bytes[0] != 0x04 {
        return Err(NotificationError::InvalidP256dhKeyFormat);
    }
    if bytes[1..33].iter().all(|&b| b == 0) && bytes[33..65].iter().all(|&b| b == 0) {
        return Err(NotificationError::InvalidP256dhKeyFormat);
    }
    let mut out = [0u8; P256_UNCOMPRESSED_KEY_LEN];
    out.copy_from_slice(bytes);
    Ok(out)
}

impl PushSubscriptionKeys {
    /// Validate and construct [`PushSubscriptionKeys`] from raw byte slices.
    pub fn from_slices(p256dh: &[u8], auth: &[u8]) -> Result<Self, NotificationError> {
        let p256dh_arr = validate_uncompressed_p256_point(p256dh)?;
        if auth.len() != PUSH_AUTH_SECRET_LEN {
            return Err(NotificationError::InvalidAuthSecretLength(auth.len()));
        }
        let mut auth_arr = [0u8; PUSH_AUTH_SECRET_LEN];
        auth_arr.copy_from_slice(auth);
        Ok(Self {
            p256dh: p256dh_arr,
            auth: auth_arr,
        })
    }

    /// Validate and construct [`PushSubscriptionKeys`] from unpadded base64url strings.
    pub fn from_base64url(p256dh_b64: &str, auth_b64: &str) -> Result<Self, NotificationError> {
        let p256dh =
            base64url_decode(p256dh_b64).ok_or(NotificationError::InvalidP256dhKeyFormat)?;
        let auth =
            base64url_decode(auth_b64).ok_or(NotificationError::InvalidAuthSecretLength(0))?;
        Self::from_slices(&p256dh, &auth)
    }

    /// Return the 65-byte uncompressed P-256 public key.
    pub fn p256dh(&self) -> &[u8; P256_UNCOMPRESSED_KEY_LEN] {
        &self.p256dh
    }

    /// Return the 16-byte authentication secret.
    pub fn auth(&self) -> &[u8; PUSH_AUTH_SECRET_LEN] {
        &self.auth
    }

    /// Return the base64url-encoded `p256dh` key.
    pub fn p256dh_base64url(&self) -> String {
        base64url_encode(&self.p256dh)
    }

    /// Return the base64url-encoded `auth` secret.
    pub fn auth_base64url(&self) -> String {
        base64url_encode(&self.auth)
    }
}

/// Validated VAPID application server public key (RFC 8292).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VapidKey {
    public_key: [u8; P256_UNCOMPRESSED_KEY_LEN],
}

impl VapidKey {
    /// Validate a raw 65-byte uncompressed P-256 VAPID application server key.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, NotificationError> {
        let public_key = validate_uncompressed_p256_point(bytes)
            .map_err(|err| NotificationError::InvalidVapidKey(err.to_string()))?;
        Ok(Self { public_key })
    }

    /// Validate an unpadded base64url-encoded VAPID application server key.
    pub fn from_base64url(encoded: &str) -> Result<Self, NotificationError> {
        let bytes = base64url_decode(encoded)
            .ok_or_else(|| NotificationError::InvalidVapidKey("invalid base64url".into()))?;
        Self::from_bytes(&bytes)
    }

    /// Return the raw 65-byte uncompressed P-256 key.
    pub fn as_bytes(&self) -> &[u8; P256_UNCOMPRESSED_KEY_LEN] {
        &self.public_key
    }

    /// Return the base64url-encoded VAPID key.
    pub fn to_base64url(&self) -> String {
        base64url_encode(&self.public_key)
    }

    /// Validate a VAPID `sub` (subject) claim (`mailto:` or `https://`, RFC 8292 §2.1).
    pub fn validate_subject(subject: &str) -> Result<(), NotificationError> {
        if let Some(addr) = subject.strip_prefix("mailto:") {
            if let Some((local, domain)) = addr.split_once('@') {
                if !local.is_empty() && !domain.is_empty() && domain.contains('.') {
                    return Ok(());
                }
            }
            return Err(NotificationError::InvalidVapidKey(
                "invalid mailto: VAPID subject".into(),
            ));
        }
        let url = Url::parse(subject, None)
            .map_err(|_| NotificationError::InvalidVapidKey("invalid VAPID subject URL".into()))?;
        if url.scheme() == "https" && url.host().is_some() {
            Ok(())
        } else {
            Err(NotificationError::InvalidVapidKey(
                "VAPID subject must use mailto: or https://".into(),
            ))
        }
    }
}

/// Validate a Web Push subscription endpoint URL (must be `https://`).
pub fn validate_push_endpoint(endpoint: &str) -> Result<(), NotificationError> {
    let url = Url::parse(endpoint, None)
        .map_err(|_| NotificationError::InvalidEndpoint("malformed URL".into()))?;
    if url.scheme() != "https" || url.host().is_none() {
        return Err(NotificationError::InvalidEndpoint(
            "push endpoint must use https://".into(),
        ));
    }
    Ok(())
}

/// W3C Badging API application badge state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BadgeState {
    /// No badge is displayed (`"nothing"`).
    #[default]
    Cleared,
    /// A generic indicator dot/flag is displayed (`"flag"`).
    Flag,
    /// A positive integer count is displayed (`"integer"`, always `>= 1`).
    Count(u64),
}

impl BadgeState {
    /// Create a cleared badge state.
    pub fn new() -> Self {
        Self::Cleared
    }

    /// Apply `navigator.setAppBadge(contents)` per W3C Badging API §4:
    /// - `None` transitions to [`BadgeState::Flag`].
    /// - `Some(0)` transitions to [`BadgeState::Cleared`].
    /// - `Some(n)` (`n > 0`) transitions to [`BadgeState::Count`]`(n)`.
    pub fn set(&mut self, contents: Option<u64>) {
        *self = match contents {
            None => Self::Flag,
            Some(0) => Self::Cleared,
            Some(n) => Self::Count(n),
        };
    }

    /// Apply `navigator.clearAppBadge()`, transitioning to [`BadgeState::Cleared`].
    pub fn clear(&mut self) {
        *self = Self::Cleared;
    }
}
