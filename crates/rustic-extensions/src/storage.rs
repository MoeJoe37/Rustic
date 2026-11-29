//! `rustic.storage.local` (EXT-05): a per-extension key/value area of JSON
//! values with a byte quota, atomic multi-key writes and change records.
//!
//! An area is either persistent (saved with the profile through
//! [`StorageArea::to_json`]) or ephemeral (private sessions: dropped with
//! the session, never written).

use std::collections::BTreeMap;

use rustic_devtools::json::Value;

/// The default quota: 5 MiB of key and JSON value bytes.
pub const DEFAULT_QUOTA_BYTES: usize = 5 * 1024 * 1024;
/// The quota with `unlimitedStorage`: bounded still, against runaway growth.
pub const UNLIMITED_QUOTA_BYTES: usize = 1 << 30;
/// Most keys in one area.
pub const MAX_KEYS: usize = 100_000;

/// Why a storage operation failed; nothing changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StorageError {
    /// The write would exceed the quota.
    QuotaExceeded,
    /// A value is not valid bounded JSON.
    InvalidValue,
    /// Too many keys.
    TooManyKeys,
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::QuotaExceeded => "QUOTA_BYTES quota exceeded",
            Self::InvalidValue => "storage value is not valid JSON",
            Self::TooManyKeys => "too many storage keys",
        })
    }
}

impl std::error::Error for StorageError {}

/// One key's change, for `storage.onChanged`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    /// The key.
    pub key: String,
    /// The old JSON value, if the key existed.
    pub old_value: Option<String>,
    /// The new JSON value, if the key still exists.
    pub new_value: Option<String>,
}

/// A storage area.
#[derive(Clone, Debug, Default)]
pub struct StorageArea {
    items: BTreeMap<String, String>,
    bytes: usize,
    quota: usize,
    ephemeral: bool,
}

impl StorageArea {
    /// A persistent area with `quota` bytes.
    pub fn new(quota: usize) -> Self {
        Self {
            quota,
            ..Self::default()
        }
    }

    /// An ephemeral (private-session) area.
    pub fn ephemeral(quota: usize) -> Self {
        Self {
            quota,
            ephemeral: true,
            ..Self::default()
        }
    }

    /// Whether the area is dropped with its session.
    pub fn is_ephemeral(&self) -> bool {
        self.ephemeral
    }

    /// Bytes in use (keys plus JSON values).
    pub fn bytes_in_use(&self) -> usize {
        self.bytes
    }

    /// The quota.
    pub fn quota(&self) -> usize {
        self.quota
    }

    /// Change the quota (permission grant or revocation); existing items
    /// stay even above a smaller quota, but further growth is refused.
    pub fn set_quota(&mut self, quota: usize) {
        self.quota = quota;
    }

    /// One value's JSON.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.items.get(key).map(String::as_str)
    }

    /// Every key and value, in key order.
    pub fn items(&self) -> impl Iterator<Item = (&str, &str)> {
        self.items.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Set several keys at once: all or nothing.
    pub fn set(&mut self, entries: &[(String, String)]) -> Result<Vec<Change>, StorageError> {
        let mut bytes = self.bytes;
        let mut new_keys = 0;
        for (key, value) in entries {
            Value::parse(value).map_err(|_| StorageError::InvalidValue)?;
            match self.items.get(key) {
                Some(old) => bytes = bytes - old.len() + value.len(),
                None => {
                    bytes += key.len() + value.len();
                    new_keys += 1;
                }
            }
        }
        if bytes > self.quota && bytes > self.bytes {
            return Err(StorageError::QuotaExceeded);
        }
        if self.items.len() + new_keys > MAX_KEYS {
            return Err(StorageError::TooManyKeys);
        }
        let mut changes = Vec::new();
        for (key, value) in entries {
            let old = self.items.insert(key.clone(), value.clone());
            if old.as_deref() != Some(value.as_str()) {
                changes.push(Change {
                    key: key.clone(),
                    old_value: old,
                    new_value: Some(value.clone()),
                });
            }
        }
        self.bytes = bytes;
        Ok(changes)
    }

    /// Remove keys.
    pub fn remove(&mut self, keys: &[String]) -> Vec<Change> {
        let mut changes = Vec::new();
        for key in keys {
            if let Some(old) = self.items.remove(key) {
                self.bytes -= key.len() + old.len();
                changes.push(Change {
                    key: key.clone(),
                    old_value: Some(old),
                    new_value: None,
                });
            }
        }
        changes
    }

    /// Remove everything.
    pub fn clear(&mut self) -> Vec<Change> {
        let keys: Vec<String> = self.items.keys().cloned().collect();
        self.remove(&keys)
    }

    /// The area as one JSON object, for the profile (`None` if ephemeral).
    pub fn to_json(&self) -> Option<String> {
        if self.ephemeral {
            return None;
        }
        let mut out = String::from("{");
        for (index, (key, value)) in self.items.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&Value::string(key.clone()).to_json());
            out.push(':');
            out.push_str(value);
        }
        out.push('}');
        Some(out)
    }

    /// Restore an area saved with [`Self::to_json`].
    pub fn from_json(text: &str, quota: usize) -> Result<Self, StorageError> {
        let Value::Object(members) = Value::parse(text).map_err(|_| StorageError::InvalidValue)?
        else {
            return Err(StorageError::InvalidValue);
        };
        let mut area = Self::new(quota.max(text.len()));
        let entries: Vec<(String, String)> = members
            .into_iter()
            .map(|(key, value)| (key, value.to_json()))
            .collect();
        area.set(&entries)?;
        area.quota = quota;
        Ok(area)
    }
}
