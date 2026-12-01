//! WHATWG Storage Standard quota estimation, persistence mode (`persist()` /
//! `persisted()`), and deterministic best-effort LRU eviction metadata.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::file::{
    FileError, Reader, put_bool, put_u32, put_u64, put_utf8, read_versioned, write_atomic,
};
use crate::key::StorageKey;
use crate::profile::{ProfileError, Recovery, quarantine_path};

pub(crate) const QUOTA_META_FILE: &str = "quota-meta";

/// Storage Standard §3.2 storage box persistence mode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PersistenceMode {
    /// Default mode: eligible for LRU eviction under global storage pressure.
    #[default]
    BestEffort,
    /// Persistent mode granted via `persist()`: exempt from best-effort eviction.
    Persistent,
}

/// Per-subsystem byte usage breakdown for one [`StorageKey`] (`StorageEstimate.usageDetails`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StorageUsageBreakdown {
    /// Bytes charged to `localStorage`.
    pub local_storage: usize,
    /// Bytes charged to IndexedDB databases.
    pub indexed_db: usize,
    /// Bytes charged to Cache API caches.
    pub caches: usize,
    /// Bytes charged to Service Worker registrations and cached scripts.
    pub service_workers: usize,
}

impl StorageUsageBreakdown {
    /// Total bytes used across all storage subsystems for this storage key.
    pub fn total(&self) -> usize {
        self.local_storage
            .saturating_add(self.indexed_db)
            .saturating_add(self.caches)
            .saturating_add(self.service_workers)
    }
}

/// Result of `navigator.storage.estimate()` (Storage Standard §4.2).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StorageEstimate {
    /// Total bytes used by this storage key.
    pub usage: u64,
    /// Effective byte quota available to this storage key.
    pub quota: u64,
    /// Per-subsystem byte usage breakdown.
    pub usage_details: StorageUsageBreakdown,
}

/// Summary of one best-effort LRU eviction pass under global storage pressure.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EvictionReport {
    /// Storage keys evicted in LRU order (each cleared atomically as a whole).
    pub evicted_keys: Vec<StorageKey>,
    /// Total bytes reclaimed across all evicted keys.
    pub freed_bytes: usize,
}

/// Summary of clearing one storage key or origin (`Clear-Site-Data`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClearSiteDataResult {
    /// Number of distinct storage keys cleared.
    pub cleared_keys: usize,
    /// Total bytes freed across all cleared subsystems.
    pub freed_bytes: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct KeyQuotaMeta {
    persisted: bool,
    last_access_seq: u64,
}

/// Tracks per-storage-key persistence grants and deterministic LRU access order.
#[derive(Debug, Default)]
pub(crate) struct QuotaTracker {
    dir: Option<PathBuf>,
    next_seq: u64,
    entries: BTreeMap<StorageKey, KeyQuotaMeta>,
    dirty: bool,
}

impl QuotaTracker {
    pub(crate) fn new_in_memory() -> Self {
        Self {
            dir: None,
            next_seq: 1,
            entries: BTreeMap::new(),
            dirty: false,
        }
    }

    pub(crate) fn open(
        profile_dir: &Path,
        max_bytes: usize,
    ) -> Result<(Self, Option<Recovery>), ProfileError> {
        let mut tracker = Self {
            dir: Some(profile_dir.to_owned()),
            next_seq: 1,
            entries: BTreeMap::new(),
            dirty: false,
        };
        let path = profile_dir.join(QUOTA_META_FILE);
        match read_versioned(&path, max_bytes.max(64 * 1024)) {
            Ok(None) => Ok((tracker, None)),
            Ok(Some(payload)) => match decode_meta(&payload) {
                Ok((next_seq, entries)) => {
                    tracker.next_seq = next_seq.max(1);
                    tracker.entries = entries;
                    Ok((tracker, None))
                }
                Err(err) => {
                    let rec = quarantine_path(&path, QUOTA_META_FILE, &err.to_string())?;
                    Ok((tracker, Some(rec)))
                }
            },
            Err(FileError::NewerVersion(v)) => Err(ProfileError::NewerFormat(v)),
            Err(FileError::Io(e)) => Err(ProfileError::Io(e)),
            Err(err) => {
                let rec = quarantine_path(&path, QUOTA_META_FILE, &err.to_string())?;
                Ok((tracker, Some(rec)))
            }
        }
    }

    pub(crate) fn touch(&mut self, key: &StorageKey) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let meta = self.entries.entry(key.clone()).or_default();
        meta.last_access_seq = seq;
        self.dirty = true;
    }

    pub(crate) fn set_persisted(
        &mut self,
        key: &StorageKey,
        persisted: bool,
    ) -> Result<(), ProfileError> {
        let meta = self.entries.entry(key.clone()).or_default();
        if meta.persisted != persisted {
            meta.persisted = persisted;
            self.dirty = true;
            self.flush()?;
        }
        Ok(())
    }

    pub(crate) fn is_persisted(&self, key: &StorageKey) -> bool {
        self.entries.get(key).is_some_and(|m| m.persisted)
    }

    pub(crate) fn persistence_mode(&self, key: &StorageKey) -> PersistenceMode {
        if self.is_persisted(key) {
            PersistenceMode::Persistent
        } else {
            PersistenceMode::BestEffort
        }
    }

    pub(crate) fn last_access_seq(&self, key: &StorageKey) -> u64 {
        self.entries.get(key).map_or(0, |m| m.last_access_seq)
    }

    pub(crate) fn remove_key(&mut self, key: &StorageKey) -> bool {
        if self.entries.remove(key).is_some() {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Filter `candidates` to `BestEffort` keys and sort them in deterministic
    /// LRU order (oldest `last_access_seq` first, tie-broken by `StorageKey`).
    pub(crate) fn rank_eviction_candidates(
        &self,
        candidates: impl IntoIterator<Item = StorageKey>,
    ) -> Vec<StorageKey> {
        let mut eligible: Vec<(u64, StorageKey)> = candidates
            .into_iter()
            .filter(|k| !self.is_persisted(k))
            .map(|k| (self.last_access_seq(&k), k))
            .collect();
        eligible.sort_by(|(seq_a, key_a), (seq_b, key_b)| seq_a.cmp(seq_b).then(key_a.cmp(key_b)));
        eligible.into_iter().map(|(_, k)| k).collect()
    }

    pub(crate) fn flush(&mut self) -> Result<(), ProfileError> {
        let Some(dir) = self.dir.as_ref().filter(|_| self.dirty) else {
            return Ok(());
        };
        let payload = encode_meta(self.next_seq, &self.entries);
        write_atomic(dir, QUOTA_META_FILE, &payload).map_err(ProfileError::Io)?;
        self.dirty = false;
        Ok(())
    }
}

fn encode_meta(next_seq: u64, entries: &BTreeMap<StorageKey, KeyQuotaMeta>) -> Vec<u8> {
    let mut out = Vec::new();
    put_u64(&mut out, next_seq);
    put_u32(&mut out, entries.len());
    for (key, meta) in entries {
        put_utf8(&mut out, &key.encode());
        put_bool(&mut out, meta.persisted);
        put_u64(&mut out, meta.last_access_seq);
    }
    out
}

fn decode_meta(bytes: &[u8]) -> Result<(u64, BTreeMap<StorageKey, KeyQuotaMeta>), FileError> {
    let mut reader = Reader::new(bytes);
    let next_seq = reader.u64()?;
    let count = reader.count(13)?;
    let mut entries = BTreeMap::new();
    for _ in 0..count {
        let key = StorageKey::decode(reader.utf8()?).ok_or(FileError::Corrupt)?;
        let persisted = reader.bool()?;
        let last_access_seq = reader.u64()?;
        if entries
            .insert(
                key,
                KeyQuotaMeta {
                    persisted,
                    last_access_seq,
                },
            )
            .is_some()
        {
            return Err(FileError::Corrupt);
        }
    }
    if !reader.is_empty() {
        return Err(FileError::Corrupt);
    }
    Ok((next_seq, entries))
}
