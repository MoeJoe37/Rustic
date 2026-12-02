//! Browser profiles and the storage they hold (NET-06, M9).
//!
//! A [`Profile`] is one user's browsing state. It is *ephemeral* (memory
//! only, the default for tests and the CLI), *private* (memory only, never
//! written, cleared when dropped, never grants persistent storage) or
//! *persistent* (a directory guarded by a [`ProfileLock`], with versioned,
//! checksummed files replaced atomically and crash-recoverable WAL persistence
//! for IndexedDB). Corrupt or unreadable files are moved aside and reported as
//! [`Recovery`] entries; their contents are never trusted.
//!
//! Storage is keyed by a [`StorageKey`]: the origin and the top-level site
//! it is partitioned under, so a third-party frame's storage is separate
//! from the same origin's first-party storage. Every key has a quota, and
//! the profile has a total quota ([`Quotas`]).
//!
//! Subsystems provided by this crate:
//! - [`StorageArea`] / [`SessionStorage`]: HTML Web Storage (`localStorage`
//!   and `sessionStorage`) over UTF-16 keys and values.
//! - [`idb`]: IndexedDB 3.0 partitioned engine (schemas, keys, key paths,
//!   transactions, cursors, durability, WAL crash recovery & compaction).
//! - [`cache`]: W3C Service Workers §5 Cache API (`CacheStorage` and `Cache`)
//!   with `Vary` and `CacheQueryOptions` matching.
//! - [`sw`]: W3C Service Workers §4 registration store, lifecycle state
//!   machine, and longest-prefix scope matcher.
//! - [`quota`]: WHATWG Storage Standard quota estimation, `persist()` /
//!   `persisted()`, and deterministic best-effort LRU eviction.
//!
//! The crate does no networking and knows no sites: callers compute the
//! serialized origin and top-level site (`rustic-net`'s `site` module) and
//! hand them in.

mod area;
pub mod cache;
mod file;
pub mod idb;
mod key;
pub mod opfs;
mod profile;
pub mod quota;
pub mod sw;

pub use area::{StorageArea, StorageChange, StorageError};
pub use file::{FORMAT_VERSION, FileError, sha256};
pub use key::{StorageKey, StorageKeyError};
pub use profile::{
    Profile, ProfileError, ProfileKind, ProfileLock, Quotas, Recovery, SessionStorage,
};
pub use quota::{
    ClearSiteDataResult, EvictionReport, PersistenceMode, StorageEstimate, StorageUsageBreakdown,
};
