//! IndexedDB error types mapping to IndexedDB 3.0 DOMException names.

use std::fmt;

/// Why an IndexedDB operation or transaction failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdbError {
    /// Invalid key, key range, or argument (`DataError`).
    DataError(String),
    /// Invalid key path syntax (`SyntaxError`).
    SyntaxError(String),
    /// Duplicate primary key, unique index collision, duplicate schema name,
    /// or key generator exhaustion past `2^53` (`ConstraintError`).
    ConstraintError(String),
    /// Database, object store, or index was not found (`NotFoundError`).
    NotFoundError(String),
    /// Operation is not permitted in the current transaction state or mode
    /// (`InvalidStateError`).
    InvalidStateError(String),
    /// Invalid combination of options or cursor continuation parameters
    /// (`InvalidAccessError`).
    InvalidAccessError(String),
    /// Mutation attempted inside a `ReadOnly` transaction (`ReadOnlyError`).
    ReadOnlyError(String),
    /// Transaction was aborted (`AbortError`).
    AbortError(String),
    /// Requested database version is lower than the existing version
    /// (`VersionError`).
    VersionError(String),
    /// The write would exceed per-key or total profile storage quotas
    /// (`QuotaExceededError`).
    QuotaExceeded,
    /// Another active transaction holds an incompatible lock on the database
    /// or overlapping object stores.
    TransactionConflict(String),
    /// Underlying persistence I/O failed.
    Io(String),
}

impl fmt::Display for IdbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DataError(msg) => write!(f, "DataError: {msg}"),
            Self::SyntaxError(msg) => write!(f, "SyntaxError: {msg}"),
            Self::ConstraintError(msg) => write!(f, "ConstraintError: {msg}"),
            Self::NotFoundError(msg) => write!(f, "NotFoundError: {msg}"),
            Self::InvalidStateError(msg) => write!(f, "InvalidStateError: {msg}"),
            Self::InvalidAccessError(msg) => write!(f, "InvalidAccessError: {msg}"),
            Self::ReadOnlyError(msg) => write!(f, "ReadOnlyError: {msg}"),
            Self::AbortError(msg) => write!(f, "AbortError: {msg}"),
            Self::VersionError(msg) => write!(f, "VersionError: {msg}"),
            Self::QuotaExceeded => f.write_str("QuotaExceededError: storage quota exceeded"),
            Self::TransactionConflict(msg) => write!(f, "TransactionConflict: {msg}"),
            Self::Io(msg) => write!(f, "IndexedDB I/O error: {msg}"),
        }
    }
}

impl std::error::Error for IdbError {}
