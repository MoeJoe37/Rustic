//! IndexedDB transaction engine, locking, overlays, cursors, and persistence hooks.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::file::{FileError, hex_hash, read_versioned, sync_dir};
use crate::key::StorageKey;
use crate::profile::{ProfileError, Quotas, Recovery, quarantine_path};

use super::error::IdbError;
use super::key::{IdbKey, IdbKeyRange};
use super::keypath::{KeyPath, next_generated_key, update_key_generator};
use super::schema::{
    DatabaseSchema, IndexOptions, IndexSchema, ObjectStoreOptions, ObjectStoreSchema,
};
use super::wal::{
    DEFAULT_WAL_CHECKPOINT_BYTES, DEFAULT_WAL_CHECKPOINT_COMMITS, DatabaseState, KeyManifest,
    MANIFEST_FILE, ObjectStoreData, StoreDelta, StoredRecord, TxDelta, WAL_KIND_DELETE_DB,
    WAL_KIND_TX_COMMIT, WalLoadError, WalLoadOutcome, append_wal_frame, checkpoint_database_dir,
    decode_manifest, encode_tx_delta, load_database_dir, record_cost, remove_tmp_files,
    write_manifest,
};

const MAX_DATABASES_PER_KEY: usize = 256;
const MAX_STORES_PER_DATABASE: usize = 1024;
const MAX_INDEXES_PER_STORE: usize = 1024;

/// Available byte headroom passed to [`IdbEngine::commit_transaction`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuotaBudget {
    /// Remaining per-key byte budget for IndexedDB + Cache + SW.
    pub per_key_room: usize,
    /// Remaining total profile byte budget across all stores.
    pub total_room: usize,
}

/// IndexedDB 3.0 transaction mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionMode {
    /// Read-only access; multiple concurrent readers allowed on overlapping stores.
    ReadOnly,
    /// Read-write access; exclusive per object store in scope.
    ReadWrite,
    /// Exclusive database-wide schema + data upgrade transaction.
    VersionChange,
}

/// IndexedDB 3.0 §4.6 transaction durability hint.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TransactionDurability {
    /// Engine default (strict `sync_all()` on WAL commit).
    #[default]
    Default,
    /// Require `sync_all()` to durable storage before commit returns.
    Strict,
    /// Write WAL frame without forcing `sync_all()` (still durable once flushed/checkpointed).
    Relaxed,
}

impl TransactionDurability {
    fn requires_sync(self) -> bool {
        !matches!(self, Self::Relaxed)
    }
}

/// Options for starting a transaction (`IDBTransactionOptions`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TransactionOptions {
    /// Durability guarantee for WAL writes.
    pub durability: TransactionDurability,
}

/// Opaque identifier for an active or queued IndexedDB transaction.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TransactionId(u64);

impl TransactionId {
    /// Raw numeric identifier (for IPC serialization).
    pub fn raw(self) -> u64 {
        self.0
    }
}

/// Opaque identifier for an open IndexedDB database connection (`IDBDatabase`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ConnectionId(u64);

impl ConnectionId {
    /// Raw numeric identifier (for IPC serialization).
    pub fn raw(self) -> u64 {
        self.0
    }
}

/// Opaque identifier for a blocked `open_database` or `delete_database` request.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PendingRequestId(u64);

impl PendingRequestId {
    /// Raw numeric identifier (for IPC serialization).
    pub fn raw(self) -> u64 {
        self.0
    }
}

/// Lifecycle notification emitted during IndexedDB 3.0 §4.1/§5.1 open/upgrade/delete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LifecycleEvent {
    /// Sent to an existing open connection when an upgrade or delete requests exclusive access.
    VersionChange {
        /// Connection that must close to allow the upgrade/delete to proceed.
        connection: ConnectionId,
        /// Owning storage key.
        storage_key: StorageKey,
        /// Target database name (UTF-16).
        db_name: Vec<u16>,
        /// Database version before the change.
        old_version: u64,
        /// Requested target version (`None` for `delete_database`).
        new_version: Option<u64>,
    },
    /// Sent to a pending upgrade or delete request while other connections remain open.
    Blocked {
        /// Pending request identifier.
        request: PendingRequestId,
        /// Owning storage key.
        storage_key: StorageKey,
        /// Target database name (UTF-16).
        db_name: Vec<u16>,
        /// Database version before the change.
        old_version: u64,
        /// Requested target version (`None` for `delete_database`).
        new_version: Option<u64>,
        /// Connections currently blocking the request.
        blocking_connections: Vec<ConnectionId>,
    },
    /// Sent when all blocking connections and transactions have finished for a pending request.
    Unblocked {
        /// Pending request identifier ready to complete.
        request: PendingRequestId,
        /// Owning storage key.
        storage_key: StorageKey,
        /// Target database name (UTF-16).
        db_name: Vec<u16>,
    },
}

/// Opaque identifier for an open cursor within a transaction.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CursorId(u64);

impl CursorId {
    /// Raw numeric identifier (for IPC serialization).
    pub fn raw(self) -> u64 {
        self.0
    }
}

/// IndexedDB 3.0 §4.7 cursor iteration direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorDirection {
    /// Ascending order, including duplicate index keys.
    Next,
    /// Ascending order, first primary key for each distinct key.
    NextUnique,
    /// Descending order, including duplicate index keys.
    Prev,
    /// Descending order, lowest primary key for each distinct key.
    PrevUnique,
}

/// Current record yielded by a cursor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CursorRecord {
    /// The cursor's effective key (primary key for object store cursors, index
    /// key for index cursors).
    pub key: IdbKey,
    /// The record's primary key in the object store.
    pub primary_key: IdbKey,
    /// The record's serialized value (`None` for key-only cursors).
    pub value: Option<Vec<u8>>,
}

/// Outcome of [`IdbEngine::open_database`] or [`IdbEngine::complete_pending_open`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenDatabaseResult {
    /// Open connection handle (`None` while blocked waiting on other connections).
    pub connection: Option<ConnectionId>,
    /// Current schema (or staged upgrade schema when `upgrade_tx` is `Some`).
    pub schema: DatabaseSchema,
    /// Committed version prior to open (`0` if the database did not exist).
    pub old_version: u64,
    /// Target version.
    pub new_version: u64,
    /// Active `VersionChange` transaction if a schema creation or upgrade is needed.
    pub upgrade_tx: Option<TransactionId>,
    /// Pending request handle if the upgrade is currently blocked by open connections.
    pub pending_request: Option<PendingRequestId>,
    /// `versionchange` / `blocked` lifecycle events emitted by this call.
    pub notifications: Vec<LifecycleEvent>,
}

/// Outcome of [`IdbEngine::delete_database`] or [`IdbEngine::complete_pending_delete`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeleteDatabaseResult {
    /// Database was deleted (or did not exist); carries its previous version (`0` if absent).
    Deleted {
        /// Version before deletion (`0` if the database did not exist).
        old_version: u64,
    },
    /// Deletion is blocked until all existing connections close.
    Blocked {
        /// Pending request handle to pass to [`IdbEngine::complete_pending_delete`] once unblocked.
        request: PendingRequestId,
        /// Current committed version before deletion.
        old_version: u64,
        /// `versionchange` (`new_version: None`) and `blocked` notifications emitted.
        notifications: Vec<LifecycleEvent>,
    },
}

#[derive(Clone, Debug)]
struct ConnectionEntry {
    key: StorageKey,
    db_name: Vec<u16>,
}

#[derive(Clone, Debug)]
enum PendingRequestKind {
    Open { requested_version: Option<u64> },
    Delete,
}

#[derive(Clone, Debug)]
struct PendingRequest {
    key: StorageKey,
    db_name: Vec<u16>,
    kind: PendingRequestKind,
}

#[derive(Clone, Debug)]
struct QueuedTransaction {
    tx_id: TransactionId,
    key: StorageKey,
    db_name: Vec<u16>,
    mode: TransactionMode,
    scope: BTreeSet<Vec<u16>>,
    durability: TransactionDurability,
}

#[derive(Clone, Debug, Default)]
struct StoreOverlay {
    cleared: bool,
    key_generator: Option<u64>,
    deleted_indexes: BTreeSet<u64>,
    deleted_keys: BTreeSet<IdbKey>,
    put_records: BTreeMap<IdbKey, StoredRecord>,
    index_added: BTreeMap<u64, BTreeSet<(IdbKey, IdbKey)>>,
    index_removed: BTreeMap<u64, BTreeSet<(IdbKey, IdbKey)>>,
}

impl StoreOverlay {
    fn stage_remove_index_entries(&mut self, index_id: u64, keys: &[IdbKey], primary_key: &IdbKey) {
        let added = self.index_added.entry(index_id).or_default();
        let removed = self.index_removed.entry(index_id).or_default();
        for ik in keys {
            let pair = (ik.clone(), primary_key.clone());
            if !added.remove(&pair) {
                removed.insert(pair);
            }
        }
    }

    fn stage_add_index_entries(&mut self, index_id: u64, keys: &[IdbKey], primary_key: &IdbKey) {
        let added = self.index_added.entry(index_id).or_default();
        let removed = self.index_removed.entry(index_id).or_default();
        for ik in keys {
            let pair = (ik.clone(), primary_key.clone());
            removed.remove(&pair);
            added.insert(pair);
        }
    }
}

#[derive(Clone, Debug)]
struct CursorState {
    store_name: Vec<u16>,
    store_id: u64,
    index_id: Option<u64>,
    range: Option<IdbKeyRange>,
    direction: CursorDirection,
    keys_only: bool,
    position: Option<(IdbKey, IdbKey)>,
    exhausted: bool,
}

#[derive(Clone, Debug)]
struct TransactionState {
    key: StorageKey,
    db_name: Vec<u16>,
    mode: TransactionMode,
    durability: TransactionDurability,
    /// Connection opened for a `VersionChange` tx (closed automatically on abort).
    upgrade_connection: Option<ConnectionId>,
    /// Object store names in scope (empty for `VersionChange`, which covers all stores).
    scope: BTreeSet<Vec<u16>>,
    /// Present for `VersionChange`; holds staged schema mutations.
    schema_override: Option<DatabaseSchema>,
    /// Store IDs deleted during a `VersionChange` transaction.
    deleted_store_ids: BTreeSet<u64>,
    /// Per-store write overlays keyed by `store_id`.
    store_overlays: BTreeMap<u64, StoreOverlay>,
    /// Open cursors belonging to this transaction.
    cursors: BTreeMap<CursorId, CursorState>,
    next_cursor_id: u64,
}

/// Per-profile IndexedDB storage engine, partitioned by [`StorageKey`].
#[derive(Debug)]
pub struct IdbEngine {
    dir: Option<PathBuf>,
    manifests: BTreeMap<StorageKey, KeyManifest>,
    databases: BTreeMap<StorageKey, BTreeMap<Vec<u16>, DatabaseState>>,
    key_bytes: BTreeMap<StorageKey, usize>,
    total_bytes: usize,
    next_tx_id: u64,
    next_connection_id: u64,
    next_request_id: u64,
    connections: BTreeMap<ConnectionId, ConnectionEntry>,
    pending_requests: BTreeMap<PendingRequestId, PendingRequest>,
    transactions: BTreeMap<TransactionId, TransactionState>,
    queued_transactions: Vec<QueuedTransaction>,
    activated_transactions: Vec<TransactionId>,
    wal_checkpoint_bytes: u64,
    wal_checkpoint_commits: u64,
}

impl Default for IdbEngine {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

impl IdbEngine {
    /// Create a purely in-memory IndexedDB engine (used by ephemeral/private profiles).
    pub fn new_in_memory() -> Self {
        Self {
            dir: None,
            manifests: BTreeMap::new(),
            databases: BTreeMap::new(),
            key_bytes: BTreeMap::new(),
            total_bytes: 0,
            next_tx_id: 1,
            next_connection_id: 1,
            next_request_id: 1,
            connections: BTreeMap::new(),
            pending_requests: BTreeMap::new(),
            transactions: BTreeMap::new(),
            queued_transactions: Vec::new(),
            activated_transactions: Vec::new(),
            wal_checkpoint_bytes: DEFAULT_WAL_CHECKPOINT_BYTES,
            wal_checkpoint_commits: DEFAULT_WAL_CHECKPOINT_COMMITS,
        }
    }

    /// Override automatic WAL checkpoint thresholds (useful for tests or tuning).
    pub fn set_wal_checkpoint_thresholds(&mut self, bytes: u64, commits: u64) {
        self.wal_checkpoint_bytes = bytes.max(1);
        self.wal_checkpoint_commits = commits.max(1);
    }

    /// Open and recover persistent IndexedDB databases under `<profile_dir>/idb`.
    pub(crate) fn open(
        profile_dir: &Path,
        quotas: Quotas,
    ) -> Result<(Self, Vec<Recovery>), ProfileError> {
        let idb_root = profile_dir.join("idb");
        let mut engine = Self {
            dir: Some(idb_root.clone()),
            manifests: BTreeMap::new(),
            databases: BTreeMap::new(),
            key_bytes: BTreeMap::new(),
            total_bytes: 0,
            next_tx_id: 1,
            next_connection_id: 1,
            next_request_id: 1,
            connections: BTreeMap::new(),
            pending_requests: BTreeMap::new(),
            transactions: BTreeMap::new(),
            queued_transactions: Vec::new(),
            activated_transactions: Vec::new(),
            wal_checkpoint_bytes: DEFAULT_WAL_CHECKPOINT_BYTES,
            wal_checkpoint_commits: DEFAULT_WAL_CHECKPOINT_COMMITS,
        };
        let mut recoveries = Vec::new();
        if !idb_root.exists() {
            return Ok((engine, recoveries));
        }

        let mut key_dirs: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(&idb_root).map_err(ProfileError::Io)? {
            let entry = entry.map_err(ProfileError::Io)?;
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.contains(".corrupt-") {
                    continue;
                }
            }
            if path.is_dir() {
                key_dirs.push(path);
            }
        }
        key_dirs.sort();

        let max_manifest = quotas.total_bytes.saturating_mul(2).max(1024 * 1024);
        let max_db_bytes = quotas.idb_cache_per_key_bytes.min(quotas.total_bytes);

        for key_dir in key_dirs {
            remove_tmp_files(&key_dir);
            let dir_name = key_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("idb")
                .to_owned();
            let manifest_path = key_dir.join(MANIFEST_FILE);
            let manifest = match read_versioned(&manifest_path, max_manifest) {
                Ok(None) => {
                    // Empty or crashed before manifest write; remove leftover dir.
                    let _ = fs::remove_dir_all(&key_dir);
                    continue;
                }
                Ok(Some(payload)) => match decode_manifest(&payload) {
                    Ok(manifest) => manifest,
                    Err(err) => {
                        recoveries.push(quarantine_path(
                            &key_dir,
                            &format!("idb/{dir_name}"),
                            &err.to_string(),
                        )?);
                        continue;
                    }
                },
                Err(FileError::NewerVersion(v)) => return Err(ProfileError::NewerFormat(v)),
                Err(FileError::Io(e)) => return Err(ProfileError::Io(e)),
                Err(err) => {
                    recoveries.push(quarantine_path(
                        &key_dir,
                        &format!("idb/{dir_name}"),
                        &err.to_string(),
                    )?);
                    continue;
                }
            };

            let storage_key = manifest.storage_key.clone();
            let referenced_ids: BTreeSet<u64> = manifest.databases.values().copied().collect();

            // Sweep orphan database directories not listed in manifest.
            if let Ok(entries) = fs::read_dir(&key_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if name.contains(".corrupt-") {
                        continue;
                    }
                    let is_referenced = name
                        .parse::<u64>()
                        .ok()
                        .is_some_and(|id| referenced_ids.contains(&id));
                    if !is_referenced {
                        let _ = fs::remove_dir_all(&path);
                    }
                }
            }

            let mut updated_manifest = manifest.clone();
            let mut manifest_changed = false;
            let mut loaded_dbs: BTreeMap<Vec<u16>, DatabaseState> = BTreeMap::new();
            let mut key_used = 0usize;

            for (db_name, &db_id) in &manifest.databases {
                let db_dir = key_dir.join(db_id.to_string());
                remove_tmp_files(&db_dir);
                let label = format!("idb/{dir_name}/{db_id}");
                if !db_dir.exists() {
                    updated_manifest.databases.remove(db_name);
                    manifest_changed = true;
                    continue;
                }
                match load_database_dir(&db_dir, db_id, &label, max_db_bytes.saturating_mul(2)) {
                    Ok(WalLoadOutcome::Loaded {
                        state,
                        recoveries: db_rec,
                    }) => {
                        recoveries.extend(db_rec);
                        let next_key_used = key_used.checked_add(state.bytes);
                        let next_total = engine.total_bytes.checked_add(state.bytes);
                        let over_quota = match (next_key_used, next_total) {
                            (Some(ku), Some(tu)) => {
                                ku > quotas.idb_cache_per_key_bytes || tu > quotas.total_bytes
                            }
                            _ => true,
                        };
                        if over_quota {
                            recoveries.push(quarantine_path(
                                &db_dir,
                                &label,
                                "IndexedDB database exceeds configured quota",
                            )?);
                            updated_manifest.databases.remove(db_name);
                            manifest_changed = true;
                        } else {
                            key_used += state.bytes;
                            engine.total_bytes += state.bytes;
                            loaded_dbs.insert(db_name.clone(), state);
                        }
                    }
                    Ok(WalLoadOutcome::Deleted { recoveries: db_rec }) => {
                        recoveries.extend(db_rec);
                        let _ = fs::remove_dir_all(&db_dir);
                        updated_manifest.databases.remove(db_name);
                        manifest_changed = true;
                    }
                    Err(WalLoadError::NewerFormat(v)) => {
                        return Err(ProfileError::NewerFormat(v));
                    }
                    Err(WalLoadError::Io(e)) => return Err(ProfileError::Io(e)),
                    Err(WalLoadError::Corrupt(reason)) => {
                        recoveries.push(quarantine_path(&db_dir, &label, &reason)?);
                        updated_manifest.databases.remove(db_name);
                        manifest_changed = true;
                    }
                }
            }

            if manifest_changed {
                write_manifest(&key_dir, &updated_manifest).map_err(ProfileError::Io)?;
            }
            if !loaded_dbs.is_empty() {
                engine.key_bytes.insert(storage_key.clone(), key_used);
                engine.databases.insert(storage_key.clone(), loaded_dbs);
            }
            engine.manifests.insert(storage_key, updated_manifest);
        }

        Ok((engine, recoveries))
    }

    /// Bytes currently charged to IndexedDB for `key`.
    pub fn bytes_for(&self, key: &StorageKey) -> usize {
        self.key_bytes.get(key).copied().unwrap_or(0)
    }

    /// Total bytes charged to IndexedDB across all storage keys.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Storage keys that currently hold at least one IndexedDB database.
    pub fn storage_keys(&self) -> Vec<StorageKey> {
        self.databases
            .iter()
            .filter(|(_, dbs)| !dbs.is_empty())
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// List `(db_name, version)` for every committed database under `key`.
    pub fn list_databases(&self, key: &StorageKey) -> Vec<(Vec<u16>, u64)> {
        self.databases
            .get(key)
            .map(|dbs| {
                dbs.iter()
                    .map(|(name, db)| (name.clone(), db.schema.version))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Return the committed schema for `(key, name)`, if it exists.
    pub fn database_schema(&self, key: &StorageKey, name: &[u16]) -> Option<&DatabaseSchema> {
        self.databases
            .get(key)
            .and_then(|dbs| dbs.get(name))
            .map(|db| &db.schema)
    }

    /// Whether `key` currently has any active or queued IndexedDB transactions.
    pub fn has_active_transactions_for_key(&self, key: &StorageKey) -> bool {
        self.transactions.values().any(|tx| &tx.key == key)
            || self.queued_transactions.iter().any(|tx| &tx.key == key)
    }

    /// Return open connection IDs currently attached to `(key, db_name)`.
    pub fn open_connections(&self, key: &StorageKey, db_name: &[u16]) -> Vec<ConnectionId> {
        self.connections
            .iter()
            .filter(|(_, c)| &c.key == key && c.db_name.as_slice() == db_name)
            .map(|(&id, _)| id)
            .collect()
    }

    /// Close an open database connection (`IDBDatabase.close`), returning any
    /// `Unblocked` notifications for pending upgrade or delete requests that are
    /// now free to proceed.
    pub fn close_connection(
        &mut self,
        conn_id: ConnectionId,
    ) -> Result<Vec<LifecycleEvent>, IdbError> {
        let entry = self
            .connections
            .remove(&conn_id)
            .ok_or_else(|| IdbError::NotFoundError("database connection does not exist".into()))?;
        Ok(self.collect_unblocked_events(&entry.key, &entry.db_name))
    }

    /// Purge all IndexedDB databases, connections, pending requests, and
    /// active/queued transactions for `key`.
    pub(crate) fn clear_storage_key(&mut self, key: &StorageKey) -> Result<bool, ProfileError> {
        self.transactions.retain(|_, tx| &tx.key != key);
        self.queued_transactions.retain(|tx| &tx.key != key);
        self.connections.retain(|_, c| &c.key != key);
        self.pending_requests.retain(|_, r| &r.key != key);
        let had_dbs = self
            .databases
            .remove(key)
            .is_some_and(|dbs| !dbs.is_empty());
        let had_manifest = self.manifests.remove(key).is_some();
        if let Some(freed) = self.key_bytes.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(freed);
        }
        if let Some(root) = &self.dir {
            let key_dir = key_dir_for(root, key);
            if key_dir.exists() {
                fs::remove_dir_all(&key_dir).map_err(ProfileError::Io)?;
                sync_dir(root);
            }
        }
        Ok(had_dbs || had_manifest)
    }

    /// Open a database, starting a `VersionChange` transaction if it does not
    /// exist or if `requested_version > current_version`.
    ///
    /// If an upgrade is requested while other connections to `(key, name)` are
    /// open, emits `LifecycleEvent::VersionChange` for every open connection
    /// and `LifecycleEvent::Blocked` for the queued request, returning
    /// `pending_request: Some(req_id)`. Call [`Self::complete_pending_open`]
    /// after the blocking connections close.
    pub fn open_database(
        &mut self,
        key: &StorageKey,
        name: Vec<u16>,
        requested_version: Option<u64>,
    ) -> Result<OpenDatabaseResult, IdbError> {
        if requested_version == Some(0) {
            return Err(IdbError::DataError(
                "database version must be at least 1".into(),
            ));
        }

        let existing = self
            .databases
            .get(key)
            .and_then(|dbs| dbs.get(&name))
            .map(|db| db.schema.clone());

        match existing {
            None => {
                if self.has_any_active_tx(key, &name) {
                    return Err(IdbError::TransactionConflict(
                        "another transaction is active on this database".into(),
                    ));
                }
                let db_count = self.databases.get(key).map_or(0, BTreeMap::len);
                if db_count >= MAX_DATABASES_PER_KEY {
                    return Err(IdbError::QuotaExceeded);
                }
                let target_version = requested_version.unwrap_or(1);
                let schema = DatabaseSchema::new(name.clone(), target_version);
                let conn_id = self.alloc_connection_id(key.clone(), name.clone());
                let tx_id = self.alloc_tx_id();
                self.transactions.insert(
                    tx_id,
                    TransactionState {
                        key: key.clone(),
                        db_name: name,
                        mode: TransactionMode::VersionChange,
                        durability: TransactionDurability::Default,
                        upgrade_connection: Some(conn_id),
                        scope: BTreeSet::new(),
                        schema_override: Some(schema.clone()),
                        deleted_store_ids: BTreeSet::new(),
                        store_overlays: BTreeMap::new(),
                        cursors: BTreeMap::new(),
                        next_cursor_id: 1,
                    },
                );
                Ok(OpenDatabaseResult {
                    connection: Some(conn_id),
                    schema,
                    old_version: 0,
                    new_version: target_version,
                    upgrade_tx: Some(tx_id),
                    pending_request: None,
                    notifications: Vec::new(),
                })
            }
            Some(current_schema) => {
                let current_version = current_schema.version;
                let target_version = requested_version.unwrap_or(current_version);
                match target_version.cmp(&current_version) {
                    Ordering::Less => Err(IdbError::VersionError(format!(
                        "requested version {target_version} is less than existing version {current_version}"
                    ))),
                    Ordering::Equal => {
                        if self.has_versionchange_tx(key, &name) {
                            return Err(IdbError::TransactionConflict(
                                "a versionchange transaction is active on this database".into(),
                            ));
                        }
                        let conn_id = self.alloc_connection_id(key.clone(), name);
                        Ok(OpenDatabaseResult {
                            connection: Some(conn_id),
                            schema: current_schema,
                            old_version: current_version,
                            new_version: current_version,
                            upgrade_tx: None,
                            pending_request: None,
                            notifications: Vec::new(),
                        })
                    }
                    Ordering::Greater => {
                        let blocking = self.open_connections(key, &name);
                        if !blocking.is_empty() {
                            let req_id = self.alloc_request_id();
                            self.pending_requests.insert(
                                req_id,
                                PendingRequest {
                                    key: key.clone(),
                                    db_name: name.clone(),
                                    kind: PendingRequestKind::Open {
                                        requested_version: Some(target_version),
                                    },
                                },
                            );
                            let mut notifications = Vec::with_capacity(blocking.len() + 1);
                            for &conn in &blocking {
                                notifications.push(LifecycleEvent::VersionChange {
                                    connection: conn,
                                    storage_key: key.clone(),
                                    db_name: name.clone(),
                                    old_version: current_version,
                                    new_version: Some(target_version),
                                });
                            }
                            notifications.push(LifecycleEvent::Blocked {
                                request: req_id,
                                storage_key: key.clone(),
                                db_name: name,
                                old_version: current_version,
                                new_version: Some(target_version),
                                blocking_connections: blocking,
                            });
                            return Ok(OpenDatabaseResult {
                                connection: None,
                                schema: current_schema,
                                old_version: current_version,
                                new_version: target_version,
                                upgrade_tx: None,
                                pending_request: Some(req_id),
                                notifications,
                            });
                        }
                        if self.has_any_active_tx(key, &name) {
                            return Err(IdbError::TransactionConflict(
                                "cannot start versionchange while another transaction is active"
                                    .into(),
                            ));
                        }
                        let mut upgraded = current_schema;
                        upgraded.version = target_version;
                        let conn_id = self.alloc_connection_id(key.clone(), name.clone());
                        let tx_id = self.alloc_tx_id();
                        self.transactions.insert(
                            tx_id,
                            TransactionState {
                                key: key.clone(),
                                db_name: name,
                                mode: TransactionMode::VersionChange,
                                durability: TransactionDurability::Default,
                                upgrade_connection: Some(conn_id),
                                scope: BTreeSet::new(),
                                schema_override: Some(upgraded.clone()),
                                deleted_store_ids: BTreeSet::new(),
                                store_overlays: BTreeMap::new(),
                                cursors: BTreeMap::new(),
                                next_cursor_id: 1,
                            },
                        );
                        Ok(OpenDatabaseResult {
                            connection: Some(conn_id),
                            schema: upgraded,
                            old_version: current_version,
                            new_version: target_version,
                            upgrade_tx: Some(tx_id),
                            pending_request: None,
                            notifications: Vec::new(),
                        })
                    }
                }
            }
        }
    }

    /// Complete a previously blocked [`Self::open_database`] request once all
    /// blocking connections have closed.
    pub fn complete_pending_open(
        &mut self,
        request_id: PendingRequestId,
    ) -> Result<OpenDatabaseResult, IdbError> {
        let req = self
            .pending_requests
            .get(&request_id)
            .ok_or_else(|| IdbError::NotFoundError("pending open request does not exist".into()))?
            .clone();
        let PendingRequestKind::Open { requested_version } = req.kind else {
            return Err(IdbError::InvalidStateError(
                "pending request is not an open request".into(),
            ));
        };
        if !self.open_connections(&req.key, &req.db_name).is_empty()
            || self.has_any_active_tx(&req.key, &req.db_name)
        {
            return Err(IdbError::TransactionConflict(
                "open request is still blocked by open connections or active transactions".into(),
            ));
        }
        self.pending_requests.remove(&request_id);
        self.open_database(&req.key, req.db_name, requested_version)
    }

    /// Delete a committed database.
    ///
    /// If open connections remain on `(key, name)`, queues the deletion and
    /// returns [`DeleteDatabaseResult::Blocked`] with `VersionChange`
    /// (`new_version: None`) and `Blocked` notifications. Call
    /// [`Self::complete_pending_delete`] once all connections close.
    pub fn delete_database(
        &mut self,
        key: &StorageKey,
        name: &[u16],
    ) -> Result<DeleteDatabaseResult, IdbError> {
        let blocking = self.open_connections(key, name);
        if !blocking.is_empty() {
            let old_version = self
                .databases
                .get(key)
                .and_then(|dbs| dbs.get(name))
                .map_or(0, |db| db.schema.version);
            let req_id = self.alloc_request_id();
            self.pending_requests.insert(
                req_id,
                PendingRequest {
                    key: key.clone(),
                    db_name: name.to_vec(),
                    kind: PendingRequestKind::Delete,
                },
            );
            let mut notifications = Vec::with_capacity(blocking.len() + 1);
            for &conn in &blocking {
                notifications.push(LifecycleEvent::VersionChange {
                    connection: conn,
                    storage_key: key.clone(),
                    db_name: name.to_vec(),
                    old_version,
                    new_version: None,
                });
            }
            notifications.push(LifecycleEvent::Blocked {
                request: req_id,
                storage_key: key.clone(),
                db_name: name.to_vec(),
                old_version,
                new_version: None,
                blocking_connections: blocking,
            });
            return Ok(DeleteDatabaseResult::Blocked {
                request: req_id,
                old_version,
                notifications,
            });
        }
        let old_version = self.delete_database_immediate(key, name)?;
        Ok(DeleteDatabaseResult::Deleted { old_version })
    }

    /// Complete a previously blocked [`Self::delete_database`] request once all
    /// blocking connections have closed.
    pub fn complete_pending_delete(
        &mut self,
        request_id: PendingRequestId,
    ) -> Result<DeleteDatabaseResult, IdbError> {
        let req = self
            .pending_requests
            .get(&request_id)
            .ok_or_else(|| IdbError::NotFoundError("pending delete request does not exist".into()))?
            .clone();
        if !matches!(req.kind, PendingRequestKind::Delete) {
            return Err(IdbError::InvalidStateError(
                "pending request is not a delete request".into(),
            ));
        }
        if !self.open_connections(&req.key, &req.db_name).is_empty()
            || self.has_any_active_tx(&req.key, &req.db_name)
        {
            return Err(IdbError::TransactionConflict(
                "delete request is still blocked by open connections or active transactions".into(),
            ));
        }
        self.pending_requests.remove(&request_id);
        let old_version = self.delete_database_immediate(&req.key, &req.db_name)?;
        Ok(DeleteDatabaseResult::Deleted { old_version })
    }

    fn delete_database_immediate(
        &mut self,
        key: &StorageKey,
        name: &[u16],
    ) -> Result<u64, IdbError> {
        if self.has_any_active_tx(key, name) {
            return Err(IdbError::TransactionConflict(
                "cannot delete database while a transaction is active".into(),
            ));
        }
        let Some(existing_db) = self.databases.get(key).and_then(|dbs| dbs.get(name)) else {
            return Ok(0);
        };
        let old_version = existing_db.schema.version;
        let db_id = existing_db.db_id;
        let next_lsn = existing_db.last_lsn.saturating_add(1);
        let freed = existing_db.bytes;

        if let Some(root) = &self.dir {
            let key_dir = key_dir_for(root, key);
            let db_dir = key_dir.join(db_id.to_string());
            append_wal_frame(&db_dir, next_lsn, WAL_KIND_DELETE_DB, &[], true)
                .map_err(|e| IdbError::Io(e.to_string()))?;
            if let Some(manifest) = self.manifests.get_mut(key) {
                manifest.databases.remove(name);
                write_manifest(&key_dir, manifest).map_err(|e| IdbError::Io(e.to_string()))?;
            }
            if db_dir.exists() {
                fs::remove_dir_all(&db_dir).map_err(|e| IdbError::Io(e.to_string()))?;
                sync_dir(&key_dir);
            }
        } else if let Some(manifest) = self.manifests.get_mut(key) {
            manifest.databases.remove(name);
        }

        if let Some(dbs) = self.databases.get_mut(key) {
            dbs.remove(name);
            if dbs.is_empty() {
                self.databases.remove(key);
            }
        }
        if let Some(kb) = self.key_bytes.get_mut(key) {
            *kb = kb.saturating_sub(freed);
            if *kb == 0 {
                self.key_bytes.remove(key);
            }
        }
        self.total_bytes = self.total_bytes.saturating_sub(freed);

        Ok(old_version)
    }

    /// Start a `ReadOnly` or `ReadWrite` transaction over `scope` with default
    /// durability. Fails immediately with [`IdbError::TransactionConflict`] if
    /// an incompatible lock is held.
    pub fn begin_transaction(
        &mut self,
        key: &StorageKey,
        db_name: &[u16],
        scope: Vec<Vec<u16>>,
        mode: TransactionMode,
    ) -> Result<TransactionId, IdbError> {
        self.begin_transaction_with_options(
            key,
            db_name,
            scope,
            mode,
            TransactionOptions::default(),
        )
    }

    /// Start a `ReadOnly` or `ReadWrite` transaction over `scope` with explicit
    /// [`TransactionOptions`] (durability). Fails immediately if an incompatible
    /// lock is held.
    pub fn begin_transaction_with_options(
        &mut self,
        key: &StorageKey,
        db_name: &[u16],
        scope: Vec<Vec<u16>>,
        mode: TransactionMode,
        options: TransactionOptions,
    ) -> Result<TransactionId, IdbError> {
        let scope_set = self.validate_transaction_scope(key, db_name, scope, mode)?;
        if !self.can_activate_tx(key, db_name, &scope_set, mode, None) {
            return Err(IdbError::TransactionConflict(
                "overlapping lock held by another transaction".into(),
            ));
        }
        let tx_id = self.alloc_tx_id();
        self.transactions.insert(
            tx_id,
            TransactionState {
                key: key.clone(),
                db_name: db_name.to_vec(),
                mode,
                durability: options.durability,
                upgrade_connection: None,
                scope: scope_set,
                schema_override: None,
                deleted_store_ids: BTreeSet::new(),
                store_overlays: BTreeMap::new(),
                cursors: BTreeMap::new(),
                next_cursor_id: 1,
            },
        );
        Ok(tx_id)
    }

    /// Schedule a `ReadOnly` or `ReadWrite` transaction per IndexedDB 3.0 §2.7
    /// lock-scheduling rules.
    ///
    /// Returns `(tx_id, active_now)`. If `active_now` is `false`, the transaction
    /// is queued in FIFO order and will activate automatically when conflicting
    /// transactions commit or abort (poll with [`Self::is_transaction_active`] or
    /// [`Self::take_activated_transactions`]).
    pub fn schedule_transaction(
        &mut self,
        key: &StorageKey,
        db_name: &[u16],
        scope: Vec<Vec<u16>>,
        mode: TransactionMode,
        options: TransactionOptions,
    ) -> Result<(TransactionId, bool), IdbError> {
        let scope_set = self.validate_transaction_scope(key, db_name, scope, mode)?;
        let tx_id = self.alloc_tx_id();
        if self.can_activate_tx(key, db_name, &scope_set, mode, None) {
            self.transactions.insert(
                tx_id,
                TransactionState {
                    key: key.clone(),
                    db_name: db_name.to_vec(),
                    mode,
                    durability: options.durability,
                    upgrade_connection: None,
                    scope: scope_set,
                    schema_override: None,
                    deleted_store_ids: BTreeSet::new(),
                    store_overlays: BTreeMap::new(),
                    cursors: BTreeMap::new(),
                    next_cursor_id: 1,
                },
            );
            Ok((tx_id, true))
        } else {
            self.queued_transactions.push(QueuedTransaction {
                tx_id,
                key: key.clone(),
                db_name: db_name.to_vec(),
                mode,
                scope: scope_set,
                durability: options.durability,
            });
            Ok((tx_id, false))
        }
    }

    /// Whether `tx_id` is currently active (as opposed to queued or finished).
    pub fn is_transaction_active(&self, tx_id: TransactionId) -> bool {
        self.transactions.contains_key(&tx_id)
    }

    /// Drain transaction IDs that were promoted from queued to active since the
    /// last call.
    pub fn take_activated_transactions(&mut self) -> Vec<TransactionId> {
        std::mem::take(&mut self.activated_transactions)
    }

    fn validate_transaction_scope(
        &self,
        key: &StorageKey,
        db_name: &[u16],
        scope: Vec<Vec<u16>>,
        mode: TransactionMode,
    ) -> Result<BTreeSet<Vec<u16>>, IdbError> {
        if mode == TransactionMode::VersionChange {
            return Err(IdbError::InvalidStateError(
                "versionchange transactions can only be started by open_database".into(),
            ));
        }
        if scope.is_empty() {
            return Err(IdbError::InvalidAccessError(
                "transaction scope must include at least one object store".into(),
            ));
        }
        let db = self
            .databases
            .get(key)
            .and_then(|dbs| dbs.get(db_name))
            .ok_or_else(|| IdbError::NotFoundError("database does not exist".into()))?;

        let mut scope_set = BTreeSet::new();
        for store_name in scope {
            if !db.schema.stores.contains_key(&store_name) {
                return Err(IdbError::NotFoundError(
                    "object store in transaction scope does not exist".into(),
                ));
            }
            scope_set.insert(store_name);
        }
        Ok(scope_set)
    }

    /// Check whether a transaction on `(key, db_name)` with `scope` and `mode`
    /// can activate right now without violating lock compatibility with active
    /// transactions or earlier queued transactions (FIFO fairness: a queued
    /// `ReadWrite` blocks later overlapping `ReadOnly` and `ReadWrite`).
    fn can_activate_tx(
        &self,
        key: &StorageKey,
        db_name: &[u16],
        scope: &BTreeSet<Vec<u16>>,
        mode: TransactionMode,
        queue_limit: Option<usize>,
    ) -> bool {
        for active in self.transactions.values() {
            if &active.key != key || active.db_name.as_slice() != db_name {
                continue;
            }
            if active.mode == TransactionMode::VersionChange {
                return false;
            }
            let overlaps = active.scope.iter().any(|s| scope.contains(s));
            if overlaps
                && (mode == TransactionMode::ReadWrite || active.mode == TransactionMode::ReadWrite)
            {
                return false;
            }
        }
        let limit = queue_limit.unwrap_or(self.queued_transactions.len());
        for earlier in self.queued_transactions.iter().take(limit) {
            if &earlier.key != key || earlier.db_name.as_slice() != db_name {
                continue;
            }
            let overlaps = earlier.scope.iter().any(|s| scope.contains(s));
            if overlaps
                && (mode == TransactionMode::ReadWrite
                    || earlier.mode == TransactionMode::ReadWrite)
            {
                return false;
            }
        }
        true
    }

    fn promote_queued_transactions(&mut self) {
        let mut idx = 0usize;
        while idx < self.queued_transactions.len() {
            let can_run = {
                let candidate = &self.queued_transactions[idx];
                self.can_activate_tx(
                    &candidate.key,
                    &candidate.db_name,
                    &candidate.scope,
                    candidate.mode,
                    Some(idx),
                )
            };
            if can_run {
                let q = self.queued_transactions.remove(idx);
                self.transactions.insert(
                    q.tx_id,
                    TransactionState {
                        key: q.key,
                        db_name: q.db_name,
                        mode: q.mode,
                        durability: q.durability,
                        upgrade_connection: None,
                        scope: q.scope,
                        schema_override: None,
                        deleted_store_ids: BTreeSet::new(),
                        store_overlays: BTreeMap::new(),
                        cursors: BTreeMap::new(),
                        next_cursor_id: 1,
                    },
                );
                self.activated_transactions.push(q.tx_id);
            } else {
                idx += 1;
            }
        }
    }

    /// Create an object store inside a `VersionChange` transaction.
    pub fn create_object_store(
        &mut self,
        tx_id: TransactionId,
        name: Vec<u16>,
        options: ObjectStoreOptions,
    ) -> Result<ObjectStoreSchema, IdbError> {
        if let Some(kp) = &options.key_path {
            kp.validate()?;
            if options.auto_increment && (kp.is_empty_single() || kp.is_array()) {
                return Err(IdbError::InvalidAccessError(
                    "autoIncrement cannot be combined with an empty or array keyPath".into(),
                ));
            }
        }
        let tx = self.tx_mut(tx_id)?;
        if tx.mode != TransactionMode::VersionChange {
            return Err(IdbError::InvalidStateError(
                "createObjectStore requires a versionchange transaction".into(),
            ));
        }
        let schema = tx
            .schema_override
            .as_mut()
            .ok_or_else(|| IdbError::InvalidStateError("missing versionchange schema".into()))?;
        if schema.stores.contains_key(&name) {
            return Err(IdbError::ConstraintError(
                "object store with this name already exists".into(),
            ));
        }
        if schema.stores.len() >= MAX_STORES_PER_DATABASE {
            return Err(IdbError::QuotaExceeded);
        }
        let id = schema.next_store_id;
        schema.next_store_id = schema
            .next_store_id
            .checked_add(1)
            .ok_or_else(|| IdbError::InvalidStateError("store id overflow".into()))?;
        let store = ObjectStoreSchema {
            id,
            name: name.clone(),
            key_path: options.key_path,
            auto_increment: options.auto_increment,
            key_generator: 1,
            next_index_id: 1,
            indexes: BTreeMap::new(),
        };
        schema.stores.insert(name, store.clone());
        Ok(store)
    }

    /// Delete an object store inside a `VersionChange` transaction.
    pub fn delete_object_store(
        &mut self,
        tx_id: TransactionId,
        name: &[u16],
    ) -> Result<(), IdbError> {
        let tx = self.tx_mut(tx_id)?;
        if tx.mode != TransactionMode::VersionChange {
            return Err(IdbError::InvalidStateError(
                "deleteObjectStore requires a versionchange transaction".into(),
            ));
        }
        let schema = tx
            .schema_override
            .as_mut()
            .ok_or_else(|| IdbError::InvalidStateError("missing versionchange schema".into()))?;
        let removed = schema
            .stores
            .remove(name)
            .ok_or_else(|| IdbError::NotFoundError("object store does not exist".into()))?;
        tx.store_overlays.remove(&removed.id);
        tx.deleted_store_ids.insert(removed.id);
        Ok(())
    }

    /// Create an index on an object store inside a `VersionChange` transaction.
    pub fn create_index(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: Vec<u16>,
        key_path: KeyPath,
        options: IndexOptions,
    ) -> Result<IndexSchema, IdbError> {
        key_path.validate()?;
        if options.multi_entry && key_path.is_array() {
            return Err(IdbError::InvalidAccessError(
                "multiEntry cannot be true with an array keyPath".into(),
            ));
        }
        let tx = self.tx_mut(tx_id)?;
        if tx.mode != TransactionMode::VersionChange {
            return Err(IdbError::InvalidStateError(
                "createIndex requires a versionchange transaction".into(),
            ));
        }
        let schema = tx
            .schema_override
            .as_mut()
            .ok_or_else(|| IdbError::InvalidStateError("missing versionchange schema".into()))?;
        let store = schema
            .stores
            .get_mut(store_name)
            .ok_or_else(|| IdbError::NotFoundError("object store does not exist".into()))?;
        if store.indexes.contains_key(&index_name) {
            return Err(IdbError::ConstraintError(
                "index with this name already exists".into(),
            ));
        }
        if store.indexes.len() >= MAX_INDEXES_PER_STORE {
            return Err(IdbError::QuotaExceeded);
        }
        let id = store.next_index_id;
        store.next_index_id = store
            .next_index_id
            .checked_add(1)
            .ok_or_else(|| IdbError::InvalidStateError("index id overflow".into()))?;
        let index = IndexSchema {
            id,
            name: index_name.clone(),
            key_path,
            unique: options.unique,
            multi_entry: options.multi_entry,
        };
        store.indexes.insert(index_name, index.clone());
        Ok(index)
    }

    /// Backfill extracted index keys for existing records after [`Self::create_index`]
    /// inside a `VersionChange` transaction. Validates uniqueness atomically before
    /// modifying the overlay.
    pub fn populate_index(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
        entries: Vec<(IdbKey, Vec<IdbKey>)>,
    ) -> Result<(), IdbError> {
        let (store_schema, index_schema) = {
            let tx = self.tx(tx_id)?;
            if tx.mode != TransactionMode::VersionChange {
                return Err(IdbError::InvalidStateError(
                    "populate_index requires a versionchange transaction".into(),
                ));
            }
            let store = self.effective_store_schema(tx, store_name)?;
            let index = store
                .indexes
                .get(index_name)
                .ok_or_else(|| IdbError::NotFoundError("index does not exist".into()))?
                .clone();
            (store.clone(), index)
        };

        // Validate and normalize every entry atomically before staging anything.
        let mut normalized_entries: Vec<(IdbKey, StoredRecord, Vec<IdbKey>)> =
            Vec::with_capacity(entries.len());
        let mut seen_unique: BTreeMap<IdbKey, IdbKey> = BTreeMap::new();

        for (pk_raw, raw_keys) in entries {
            let pk = pk_raw.normalized()?;
            let existing = self
                .get_merged_record(tx_id, store_schema.id, &pk)?
                .ok_or_else(|| {
                    IdbError::NotFoundError("cannot backfill index for missing primary key".into())
                })?;
            let normalized_keys = normalize_index_keys(&index_schema, raw_keys)?;
            if index_schema.unique {
                for ik in &normalized_keys {
                    if let Some(other_pk) = seen_unique.get(ik) {
                        if other_pk != &pk {
                            return Err(IdbError::ConstraintError(
                                "unique index constraint violated during backfill".into(),
                            ));
                        }
                    }
                    if self.unique_index_conflicts(
                        tx_id,
                        store_schema.id,
                        index_schema.id,
                        ik,
                        &pk,
                    )? {
                        return Err(IdbError::ConstraintError(
                            "unique index constraint violated during backfill".into(),
                        ));
                    }
                    seen_unique.insert(ik.clone(), pk.clone());
                }
            }
            normalized_entries.push((pk, existing, normalized_keys));
        }

        // Apply all validated entries to overlay.
        let tx = self.tx_mut(tx_id)?;
        let overlay = tx.store_overlays.entry(store_schema.id).or_default();
        for (pk, mut rec, keys) in normalized_entries {
            if let Some(old_keys) = rec.index_keys.insert(index_schema.id, keys.clone()) {
                overlay.stage_remove_index_entries(index_schema.id, &old_keys, &pk);
            }
            overlay.stage_add_index_entries(index_schema.id, &keys, &pk);
            overlay.deleted_keys.remove(&pk);
            overlay.put_records.insert(pk, rec);
        }
        Ok(())
    }

    /// Delete an index from an object store inside a `VersionChange` transaction.
    pub fn delete_index(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
    ) -> Result<(), IdbError> {
        let tx = self.tx_mut(tx_id)?;
        if tx.mode != TransactionMode::VersionChange {
            return Err(IdbError::InvalidStateError(
                "deleteIndex requires a versionchange transaction".into(),
            ));
        }
        let schema = tx
            .schema_override
            .as_mut()
            .ok_or_else(|| IdbError::InvalidStateError("missing versionchange schema".into()))?;
        let store = schema
            .stores
            .get_mut(store_name)
            .ok_or_else(|| IdbError::NotFoundError("object store does not exist".into()))?;
        let removed = store
            .indexes
            .remove(index_name)
            .ok_or_else(|| IdbError::NotFoundError("index does not exist".into()))?;
        let overlay = tx.store_overlays.entry(store.id).or_default();
        overlay.deleted_indexes.insert(removed.id);
        overlay.index_added.remove(&removed.id);
        overlay.index_removed.remove(&removed.id);
        for rec in overlay.put_records.values_mut() {
            rec.index_keys.remove(&removed.id);
        }
        Ok(())
    }

    /// Insert or replace a record (`IDBObjectStore.put`), returning its effective primary key.
    pub fn put(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        key: Option<IdbKey>,
        value: Vec<u8>,
        index_entries: BTreeMap<Vec<u16>, Vec<IdbKey>>,
    ) -> Result<IdbKey, IdbError> {
        self.write_record(tx_id, store_name, key, value, index_entries, false)
    }

    /// Insert a new record (`IDBObjectStore.add`), failing with `ConstraintError`
    /// if the primary key already exists.
    pub fn add(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        key: Option<IdbKey>,
        value: Vec<u8>,
        index_entries: BTreeMap<Vec<u16>, Vec<IdbKey>>,
    ) -> Result<IdbKey, IdbError> {
        self.write_record(tx_id, store_name, key, value, index_entries, true)
    }

    fn write_record(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        key: Option<IdbKey>,
        value: Vec<u8>,
        index_entries: BTreeMap<Vec<u16>, Vec<IdbKey>>,
        no_overwrite: bool,
    ) -> Result<IdbKey, IdbError> {
        let store_schema = {
            let tx = self.tx(tx_id)?;
            if tx.mode == TransactionMode::ReadOnly {
                return Err(IdbError::ReadOnlyError(
                    "cannot write inside a readonly transaction".into(),
                ));
            }
            self.check_scope(tx, store_name)?;
            self.effective_store_schema(tx, store_name)?.clone()
        };

        // Determine primary key and prospective key generator value.
        let current_gen = self
            .tx(tx_id)?
            .store_overlays
            .get(&store_schema.id)
            .and_then(|o| o.key_generator)
            .unwrap_or(store_schema.key_generator);

        let (primary_key, next_gen) = match key {
            None => {
                if !store_schema.auto_increment {
                    return Err(IdbError::DataError(
                        "a key is required for object stores without autoIncrement".into(),
                    ));
                }
                let (gen_key, next) = next_generated_key(current_gen)?;
                (gen_key, Some(next))
            }
            Some(explicit) => {
                let normalized = explicit.normalized()?;
                let updated = if store_schema.auto_increment {
                    let next = update_key_generator(current_gen, &normalized);
                    if next != current_gen {
                        Some(next)
                    } else {
                        None
                    }
                } else {
                    None
                };
                (normalized, updated)
            }
        };

        let existing = self.get_merged_record(tx_id, store_schema.id, &primary_key)?;
        if no_overwrite && existing.is_some() {
            return Err(IdbError::ConstraintError(
                "a record with this primary key already exists".into(),
            ));
        }

        // Validate index entries and unique constraints before mutating overlay.
        let mut resolved_index_keys: BTreeMap<u64, Vec<IdbKey>> = BTreeMap::new();
        for (idx_name, raw_keys) in index_entries {
            let idx_schema = store_schema.indexes.get(&idx_name).ok_or_else(|| {
                IdbError::NotFoundError("index name does not exist on object store".into())
            })?;
            let norm_keys = normalize_index_keys(idx_schema, raw_keys)?;
            if idx_schema.unique {
                for ik in &norm_keys {
                    if self.unique_index_conflicts(
                        tx_id,
                        store_schema.id,
                        idx_schema.id,
                        ik,
                        &primary_key,
                    )? {
                        return Err(IdbError::ConstraintError(
                            "unique index constraint violated".into(),
                        ));
                    }
                }
            }
            if !norm_keys.is_empty() {
                resolved_index_keys.insert(idx_schema.id, norm_keys);
            }
        }

        // Stage into overlay now that every validation passed.
        let tx = self.tx_mut(tx_id)?;
        let overlay = tx.store_overlays.entry(store_schema.id).or_default();
        if let Some(old_rec) = existing {
            for (idx_id, old_keys) in &old_rec.index_keys {
                overlay.stage_remove_index_entries(*idx_id, old_keys, &primary_key);
            }
        }
        for (idx_id, new_keys) in &resolved_index_keys {
            overlay.stage_add_index_entries(*idx_id, new_keys, &primary_key);
        }
        overlay.deleted_keys.remove(&primary_key);
        overlay.put_records.insert(
            primary_key.clone(),
            StoredRecord {
                value,
                index_keys: resolved_index_keys,
            },
        );
        if let Some(gen_val) = next_gen {
            overlay.key_generator = Some(gen_val);
        }
        Ok(primary_key)
    }

    /// Delete all records whose primary key falls inside `range`. Returns the
    /// number of deleted records.
    pub fn delete(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        range: &IdbKeyRange,
    ) -> Result<usize, IdbError> {
        let store_id = {
            let tx = self.tx(tx_id)?;
            if tx.mode == TransactionMode::ReadOnly {
                return Err(IdbError::ReadOnlyError(
                    "cannot delete inside a readonly transaction".into(),
                ));
            }
            self.check_scope(tx, store_name)?;
            self.effective_store_schema(tx, store_name)?.id
        };

        let matching = self.merged_store_records(tx_id, store_id, Some(range))?;
        let count = matching.len();
        if count == 0 {
            return Ok(0);
        }

        let tx = self.tx_mut(tx_id)?;
        let overlay = tx.store_overlays.entry(store_id).or_default();
        for (pk, rec) in matching {
            for (idx_id, old_keys) in &rec.index_keys {
                overlay.stage_remove_index_entries(*idx_id, old_keys, &pk);
            }
            overlay.put_records.remove(&pk);
            overlay.deleted_keys.insert(pk);
        }
        Ok(count)
    }

    /// Remove all records from `store_name` within the transaction.
    pub fn clear(&mut self, tx_id: TransactionId, store_name: &[u16]) -> Result<(), IdbError> {
        let store_id = {
            let tx = self.tx(tx_id)?;
            if tx.mode == TransactionMode::ReadOnly {
                return Err(IdbError::ReadOnlyError(
                    "cannot clear inside a readonly transaction".into(),
                ));
            }
            self.check_scope(tx, store_name)?;
            self.effective_store_schema(tx, store_name)?.id
        };

        let tx = self.tx_mut(tx_id)?;
        let overlay = tx.store_overlays.entry(store_id).or_default();
        overlay.cleared = true;
        overlay.put_records.clear();
        overlay.deleted_keys.clear();
        overlay.index_added.clear();
        overlay.index_removed.clear();
        Ok(())
    }

    /// `IDBObjectStore.get(range)`: value of the first matching record.
    pub fn get(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        range: &IdbKeyRange,
    ) -> Result<Option<Vec<u8>>, IdbError> {
        let store_id = self.resolve_readable_store(tx_id, store_name)?;
        let entries = self.merged_store_records(tx_id, store_id, Some(range))?;
        Ok(entries.into_iter().next().map(|(_, rec)| rec.value))
    }

    /// `IDBObjectStore.getKey(range)`: primary key of the first matching record.
    pub fn get_key(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        range: &IdbKeyRange,
    ) -> Result<Option<IdbKey>, IdbError> {
        let store_id = self.resolve_readable_store(tx_id, store_name)?;
        let keys = self.merged_store_keys(tx_id, store_id, Some(range))?;
        Ok(keys.into_iter().next())
    }

    /// `IDBObjectStore.getAll(range, count)`: `(primary_key, value)` pairs in order.
    pub fn get_all(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        range: Option<&IdbKeyRange>,
        count: Option<usize>,
    ) -> Result<Vec<(IdbKey, Vec<u8>)>, IdbError> {
        let store_id = self.resolve_readable_store(tx_id, store_name)?;
        let mut entries = self.merged_store_records(tx_id, store_id, range)?;
        if let Some(limit) = count {
            entries.truncate(limit);
        }
        Ok(entries
            .into_iter()
            .map(|(pk, rec)| (pk, rec.value))
            .collect())
    }

    /// `IDBObjectStore.getAllKeys(range, count)`: primary keys in order.
    pub fn get_all_keys(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        range: Option<&IdbKeyRange>,
        count: Option<usize>,
    ) -> Result<Vec<IdbKey>, IdbError> {
        let store_id = self.resolve_readable_store(tx_id, store_name)?;
        let mut keys = self.merged_store_keys(tx_id, store_id, range)?;
        if let Some(limit) = count {
            keys.truncate(limit);
        }
        Ok(keys)
    }

    /// `IDBObjectStore.count(range)`: number of matching records.
    pub fn count(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        range: Option<&IdbKeyRange>,
    ) -> Result<usize, IdbError> {
        let store_id = self.resolve_readable_store(tx_id, store_name)?;
        Ok(self.merged_store_keys(tx_id, store_id, range)?.len())
    }

    /// `IDBIndex.get(range)`: value of the first matching record.
    pub fn index_get(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
        range: &IdbKeyRange,
    ) -> Result<Option<Vec<u8>>, IdbError> {
        let (store_id, index_id) = self.resolve_readable_index(tx_id, store_name, index_name)?;
        let entries = self.merged_index_entries(tx_id, store_id, index_id, Some(range))?;
        let Some((_, pk)) = entries.into_iter().next() else {
            return Ok(None);
        };
        Ok(self
            .get_merged_record(tx_id, store_id, &pk)?
            .map(|rec| rec.value))
    }

    /// `IDBIndex.getKey(range)`: primary key of the first matching index entry.
    pub fn index_get_key(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
        range: &IdbKeyRange,
    ) -> Result<Option<IdbKey>, IdbError> {
        let (store_id, index_id) = self.resolve_readable_index(tx_id, store_name, index_name)?;
        let entries = self.merged_index_entries(tx_id, store_id, index_id, Some(range))?;
        Ok(entries.into_iter().next().map(|(_, pk)| pk))
    }

    /// `IDBIndex.getAll(range, count)`: `(index_key, primary_key, value)` tuples in order.
    pub fn index_get_all(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
        range: Option<&IdbKeyRange>,
        count: Option<usize>,
    ) -> Result<Vec<(IdbKey, IdbKey, Vec<u8>)>, IdbError> {
        let (store_id, index_id) = self.resolve_readable_index(tx_id, store_name, index_name)?;
        let mut entries = self.merged_index_entries(tx_id, store_id, index_id, range)?;
        if let Some(limit) = count {
            entries.truncate(limit);
        }
        let mut out = Vec::with_capacity(entries.len());
        for (ik, pk) in entries {
            if let Some(rec) = self.get_merged_record(tx_id, store_id, &pk)? {
                out.push((ik, pk, rec.value));
            }
        }
        Ok(out)
    }

    /// `IDBIndex.getAllKeys(range, count)`: `(index_key, primary_key)` pairs in order.
    pub fn index_get_all_keys(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
        range: Option<&IdbKeyRange>,
        count: Option<usize>,
    ) -> Result<Vec<(IdbKey, IdbKey)>, IdbError> {
        let (store_id, index_id) = self.resolve_readable_index(tx_id, store_name, index_name)?;
        let mut entries = self.merged_index_entries(tx_id, store_id, index_id, range)?;
        if let Some(limit) = count {
            entries.truncate(limit);
        }
        Ok(entries)
    }

    /// `IDBIndex.count(range)`: number of matching index entries.
    pub fn index_count(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
        range: Option<&IdbKeyRange>,
    ) -> Result<usize, IdbError> {
        let (store_id, index_id) = self.resolve_readable_index(tx_id, store_name, index_name)?;
        Ok(self
            .merged_index_entries(tx_id, store_id, index_id, range)?
            .len())
    }

    /// Open a cursor over an object store (`index_name = None`) or index
    /// (`index_name = Some(...)`), positioned at its first record if any.
    pub fn open_cursor(
        &mut self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: Option<&[u16]>,
        range: Option<IdbKeyRange>,
        direction: CursorDirection,
        keys_only: bool,
    ) -> Result<(CursorId, Option<CursorRecord>), IdbError> {
        let (store_id, index_id) = match index_name {
            None => (self.resolve_readable_store(tx_id, store_name)?, None),
            Some(idx) => {
                let (sid, iid) = self.resolve_readable_index(tx_id, store_name, idx)?;
                (sid, Some(iid))
            }
        };

        let pairs = self.cursor_pairs(tx_id, store_id, index_id, range.as_ref())?;
        let initial_pos = select_initial_position(&pairs, direction);
        let record = match &initial_pos {
            Some((k, pk)) => Some(self.build_cursor_record(tx_id, store_id, k, pk, keys_only)?),
            None => None,
        };

        let tx = self.tx_mut(tx_id)?;
        let cursor_id = CursorId(tx.next_cursor_id);
        tx.next_cursor_id = tx.next_cursor_id.saturating_add(1);
        tx.cursors.insert(
            cursor_id,
            CursorState {
                store_name: store_name.to_vec(),
                store_id,
                index_id,
                range,
                direction,
                keys_only,
                exhausted: initial_pos.is_none(),
                position: initial_pos,
            },
        );
        Ok((cursor_id, record))
    }

    /// Return the cursor's current record without advancing.
    pub fn cursor_current(
        &self,
        tx_id: TransactionId,
        cursor_id: CursorId,
    ) -> Result<Option<CursorRecord>, IdbError> {
        let cursor = self
            .tx(tx_id)?
            .cursors
            .get(&cursor_id)
            .ok_or_else(|| IdbError::NotFoundError("cursor does not exist".into()))?
            .clone();
        let Some((k, pk)) = &cursor.position else {
            return Ok(None);
        };
        Ok(Some(self.build_cursor_record(
            tx_id,
            cursor.store_id,
            k,
            pk,
            cursor.keys_only,
        )?))
    }

    /// Advance a cursor by `count` positions (`IDBCursor.advance`).
    pub fn cursor_advance(
        &mut self,
        tx_id: TransactionId,
        cursor_id: CursorId,
        count: usize,
    ) -> Result<Option<CursorRecord>, IdbError> {
        if count == 0 {
            return Err(IdbError::DataError(
                "cursor advance count must be greater than zero".into(),
            ));
        }
        let mut cursor = self
            .tx(tx_id)?
            .cursors
            .get(&cursor_id)
            .ok_or_else(|| IdbError::NotFoundError("cursor does not exist".into()))?
            .clone();
        if cursor.exhausted || cursor.position.is_none() {
            return Err(IdbError::InvalidStateError(
                "cannot advance an exhausted cursor".into(),
            ));
        }

        let pairs = self.cursor_pairs(
            tx_id,
            cursor.store_id,
            cursor.index_id,
            cursor.range.as_ref(),
        )?;
        let mut pos = cursor.position.clone();
        for _ in 0..count {
            let Some((cur_k, cur_pk)) = pos.as_ref() else {
                break;
            };
            pos = step_cursor_once(&pairs, cursor.direction, cur_k, cur_pk);
        }

        let record = match &pos {
            Some((k, pk)) => {
                Some(self.build_cursor_record(tx_id, cursor.store_id, k, pk, cursor.keys_only)?)
            }
            None => None,
        };
        cursor.exhausted = pos.is_none();
        cursor.position = pos;
        let _ = cursor.store_name.len();
        self.tx_mut(tx_id)?.cursors.insert(cursor_id, cursor);
        Ok(record)
    }

    /// Continue a cursor to the next entry or to `target_key` (`IDBCursor.continue`).
    pub fn cursor_continue(
        &mut self,
        tx_id: TransactionId,
        cursor_id: CursorId,
        target_key: Option<IdbKey>,
    ) -> Result<Option<CursorRecord>, IdbError> {
        let mut cursor = self
            .tx(tx_id)?
            .cursors
            .get(&cursor_id)
            .ok_or_else(|| IdbError::NotFoundError("cursor does not exist".into()))?
            .clone();
        if cursor.exhausted {
            return Err(IdbError::InvalidStateError(
                "cannot continue an exhausted cursor".into(),
            ));
        }
        let Some((cur_k, cur_pk)) = cursor.position.clone() else {
            return Err(IdbError::InvalidStateError(
                "cannot continue an exhausted cursor".into(),
            ));
        };

        let pairs = self.cursor_pairs(
            tx_id,
            cursor.store_id,
            cursor.index_id,
            cursor.range.as_ref(),
        )?;

        let next_pos = match target_key {
            None => step_cursor_once(&pairs, cursor.direction, &cur_k, &cur_pk),
            Some(raw_target) => {
                let target = raw_target.normalized()?;
                match cursor.direction {
                    CursorDirection::Next | CursorDirection::NextUnique => {
                        if target <= cur_k {
                            return Err(IdbError::DataError(
                                "continue key must be strictly greater than current cursor key"
                                    .into(),
                            ));
                        }
                        pairs.iter().find(|(k, _)| k >= &target).cloned()
                    }
                    CursorDirection::Prev => {
                        if target >= cur_k {
                            return Err(IdbError::DataError(
                                "continue key must be strictly less than current cursor key".into(),
                            ));
                        }
                        pairs.iter().rev().find(|(k, _)| k <= &target).cloned()
                    }
                    CursorDirection::PrevUnique => {
                        if target >= cur_k {
                            return Err(IdbError::DataError(
                                "continue key must be strictly less than current cursor key".into(),
                            ));
                        }
                        select_prev_unique_le(&pairs, &target)
                    }
                }
            }
        };

        let record = match &next_pos {
            Some((k, pk)) => {
                Some(self.build_cursor_record(tx_id, cursor.store_id, k, pk, cursor.keys_only)?)
            }
            None => None,
        };
        cursor.exhausted = next_pos.is_none();
        cursor.position = next_pos;
        self.tx_mut(tx_id)?.cursors.insert(cursor_id, cursor);
        Ok(record)
    }

    /// Continue an index cursor to `(target_key, target_primary_key)`
    /// (`IDBCursor.continuePrimaryKey`).
    pub fn cursor_continue_primary_key(
        &mut self,
        tx_id: TransactionId,
        cursor_id: CursorId,
        target_key: IdbKey,
        target_primary_key: IdbKey,
    ) -> Result<Option<CursorRecord>, IdbError> {
        let mut cursor = self
            .tx(tx_id)?
            .cursors
            .get(&cursor_id)
            .ok_or_else(|| IdbError::NotFoundError("cursor does not exist".into()))?
            .clone();
        if cursor.index_id.is_none()
            || matches!(
                cursor.direction,
                CursorDirection::NextUnique | CursorDirection::PrevUnique
            )
        {
            return Err(IdbError::InvalidAccessError(
                "continuePrimaryKey requires a Next or Prev index cursor".into(),
            ));
        }
        if cursor.exhausted {
            return Err(IdbError::InvalidStateError(
                "cannot continue an exhausted cursor".into(),
            ));
        }
        let Some((cur_k, cur_pk)) = cursor.position.clone() else {
            return Err(IdbError::InvalidStateError(
                "cannot continue an exhausted cursor".into(),
            ));
        };

        let target_k = target_key.normalized()?;
        let target_pk = target_primary_key.normalized()?;
        match cursor.direction {
            CursorDirection::Next => {
                if target_k < cur_k || (target_k == cur_k && target_pk <= cur_pk) {
                    return Err(IdbError::DataError(
                        "continuePrimaryKey target must advance forward in cursor direction".into(),
                    ));
                }
            }
            CursorDirection::Prev => {
                if target_k > cur_k || (target_k == cur_k && target_pk >= cur_pk) {
                    return Err(IdbError::DataError(
                        "continuePrimaryKey target must advance backward in cursor direction"
                            .into(),
                    ));
                }
            }
            CursorDirection::NextUnique | CursorDirection::PrevUnique => unreachable!(),
        }

        let pairs = self.cursor_pairs(
            tx_id,
            cursor.store_id,
            cursor.index_id,
            cursor.range.as_ref(),
        )?;
        let next_pos = match cursor.direction {
            CursorDirection::Next => pairs
                .iter()
                .find(|(k, pk)| (k, pk) >= (&target_k, &target_pk))
                .cloned(),
            CursorDirection::Prev => pairs
                .iter()
                .rev()
                .find(|(k, pk)| (k, pk) <= (&target_k, &target_pk))
                .cloned(),
            CursorDirection::NextUnique | CursorDirection::PrevUnique => unreachable!(),
        };

        let record = match &next_pos {
            Some((k, pk)) => {
                Some(self.build_cursor_record(tx_id, cursor.store_id, k, pk, cursor.keys_only)?)
            }
            None => None,
        };
        cursor.exhausted = next_pos.is_none();
        cursor.position = next_pos;
        self.tx_mut(tx_id)?.cursors.insert(cursor_id, cursor);
        Ok(record)
    }

    /// Update the record at the cursor's current position (`IDBCursor.update`).
    ///
    /// Per IndexedDB 3.0 §4.7:
    /// - Fails with `ReadOnlyError` on a `ReadOnly` transaction.
    /// - Fails with `InvalidStateError` if the cursor is exhausted, has no
    ///   position, is a key-only cursor, or its effective store was deleted.
    /// - If the store uses in-line keys and `inline_key` is provided (or if
    ///   `store.key_path.is_some()`), `inline_key` must match the cursor's
    ///   current primary key (otherwise `DataError`).
    /// - Enforces unique index constraints atomically before mutating state.
    pub fn cursor_update(
        &mut self,
        tx_id: TransactionId,
        cursor_id: CursorId,
        value: Vec<u8>,
        index_entries: BTreeMap<Vec<u16>, Vec<IdbKey>>,
        inline_key: Option<IdbKey>,
    ) -> Result<IdbKey, IdbError> {
        let (cursor, store_schema) = {
            let tx = self.tx(tx_id)?;
            if tx.mode == TransactionMode::ReadOnly {
                return Err(IdbError::ReadOnlyError(
                    "cannot update cursor inside a readonly transaction".into(),
                ));
            }
            let cursor = tx
                .cursors
                .get(&cursor_id)
                .ok_or_else(|| IdbError::NotFoundError("cursor does not exist".into()))?
                .clone();
            if cursor.keys_only {
                return Err(IdbError::InvalidStateError(
                    "cannot call update() on a key-only cursor".into(),
                ));
            }
            if cursor.exhausted || cursor.position.is_none() {
                return Err(IdbError::InvalidStateError(
                    "cannot update an exhausted cursor".into(),
                ));
            }
            let store = self
                .effective_store_schema(tx, &cursor.store_name)
                .map_err(|_| {
                    IdbError::InvalidStateError("cursor's object store was deleted".into())
                })?;
            if store.id != cursor.store_id {
                return Err(IdbError::InvalidStateError(
                    "cursor's object store was replaced".into(),
                ));
            }
            (cursor, store.clone())
        };

        let (_, primary_key) = cursor
            .position
            .ok_or_else(|| IdbError::InvalidStateError("cursor has no current position".into()))?;

        if store_schema.key_path.is_some() {
            if let Some(in_key) = inline_key {
                let normalized = in_key.normalized()?;
                if normalized != primary_key {
                    return Err(IdbError::DataError(
                        "inline key of updated value does not match cursor's primary key".into(),
                    ));
                }
            }
        }

        self.write_record(
            tx_id,
            &cursor.store_name,
            Some(primary_key),
            value,
            index_entries,
            false,
        )
    }

    /// Delete the record at the cursor's current position (`IDBCursor.delete`).
    ///
    /// Per IndexedDB 3.0 §4.7, allowed on both value and key-only cursors in
    /// `ReadWrite` or `VersionChange` transactions. Does not advance the
    /// cursor's position; subsequent `continue`/`advance` steps relative to the
    /// deleted entry's position.
    pub fn cursor_delete(
        &mut self,
        tx_id: TransactionId,
        cursor_id: CursorId,
    ) -> Result<(), IdbError> {
        let cursor = {
            let tx = self.tx(tx_id)?;
            if tx.mode == TransactionMode::ReadOnly {
                return Err(IdbError::ReadOnlyError(
                    "cannot delete via cursor inside a readonly transaction".into(),
                ));
            }
            let cursor = tx
                .cursors
                .get(&cursor_id)
                .ok_or_else(|| IdbError::NotFoundError("cursor does not exist".into()))?
                .clone();
            if cursor.exhausted || cursor.position.is_none() {
                return Err(IdbError::InvalidStateError(
                    "cannot delete on an exhausted cursor".into(),
                ));
            }
            let store = self
                .effective_store_schema(tx, &cursor.store_name)
                .map_err(|_| {
                    IdbError::InvalidStateError("cursor's object store was deleted".into())
                })?;
            if store.id != cursor.store_id {
                return Err(IdbError::InvalidStateError(
                    "cursor's object store was replaced".into(),
                ));
            }
            cursor
        };

        let (_, primary_key) = cursor
            .position
            .ok_or_else(|| IdbError::InvalidStateError("cursor has no current position".into()))?;
        let range = IdbKeyRange::only(primary_key)?;
        self.delete(tx_id, &cursor.store_name, &range)?;
        Ok(())
    }

    /// Return the storage key associated with an active transaction (used by
    /// `Profile` to compute exact quota headroom before committing).
    pub(crate) fn tx_storage_key(&self, tx_id: TransactionId) -> Result<StorageKey, IdbError> {
        Ok(self.tx(tx_id)?.key.clone())
    }

    /// Commit `tx_id`, checking `budget` before mutating committed state or
    /// writing the WAL. On failure, aborts the transaction with zero partial state.
    pub fn commit_transaction(
        &mut self,
        tx_id: TransactionId,
        budget: QuotaBudget,
    ) -> Result<(), IdbError> {
        let tx = self
            .transactions
            .remove(&tx_id)
            .ok_or_else(|| IdbError::InvalidStateError("transaction is not active".into()))?;

        if tx.mode == TransactionMode::ReadOnly {
            self.promote_queued_transactions();
            return Ok(());
        }

        let delta = build_tx_delta(&tx);
        let existing_db = self
            .databases
            .get(&tx.key)
            .and_then(|dbs| dbs.get(&tx.db_name));
        let old_db_bytes = existing_db.map_or(0, |db| db.bytes);
        let new_db_bytes = compute_post_commit_bytes(existing_db, &delta)?;
        let net_increase = new_db_bytes.saturating_sub(old_db_bytes);

        if net_increase > budget.per_key_room || net_increase > budget.total_room {
            // Transaction already removed from `self.transactions`; zero state touched.
            if let Some(conn) = tx.upgrade_connection {
                self.connections.remove(&conn);
            }
            self.promote_queued_transactions();
            return Err(IdbError::QuotaExceeded);
        }

        let is_new_db = existing_db.is_none();
        let (db_id, next_lsn) = match existing_db {
            Some(db) => (db.db_id, db.last_lsn.saturating_add(1)),
            None => {
                let manifest = self
                    .manifests
                    .entry(tx.key.clone())
                    .or_insert_with(|| KeyManifest::new(tx.key.clone()));
                let id = manifest.next_db_id;
                (id, 1)
            }
        };

        // Persist WAL before committing in-memory state.
        let mut frame_bytes = 0u64;
        if let Some(root) = &self.dir {
            let key_dir = key_dir_for(root, &tx.key);
            let db_dir = key_dir.join(db_id.to_string());
            let payload = encode_tx_delta(&delta).map_err(|e| IdbError::Io(e.to_string()))?;
            let sync = tx.durability.requires_sync();
            frame_bytes = append_wal_frame(&db_dir, next_lsn, WAL_KIND_TX_COMMIT, &payload, sync)
                .map_err(|e| IdbError::Io(e.to_string()))?;
            if is_new_db {
                let manifest = self
                    .manifests
                    .entry(tx.key.clone())
                    .or_insert_with(|| KeyManifest::new(tx.key.clone()));
                manifest.next_db_id = manifest.next_db_id.saturating_add(1);
                manifest.databases.insert(tx.db_name.clone(), db_id);
                write_manifest(&key_dir, manifest).map_err(|e| IdbError::Io(e.to_string()))?;
            }
        } else if is_new_db {
            let manifest = self
                .manifests
                .entry(tx.key.clone())
                .or_insert_with(|| KeyManifest::new(tx.key.clone()));
            manifest.next_db_id = manifest.next_db_id.saturating_add(1);
            manifest.databases.insert(tx.db_name.clone(), db_id);
        }

        // Apply delta to committed in-memory database.
        let dbs = self.databases.entry(tx.key.clone()).or_default();
        let db = match dbs.get_mut(&tx.db_name) {
            Some(db) => {
                db.apply_delta(&delta);
                db.last_lsn = next_lsn;
                db.wal_commits = db.wal_commits.saturating_add(1);
                db.wal_bytes = db.wal_bytes.saturating_add(frame_bytes);
                db
            }
            None => {
                let schema = delta
                    .schema
                    .clone()
                    .unwrap_or_else(|| DatabaseSchema::new(tx.db_name.clone(), 1));
                let mut created = DatabaseState::new(db_id, schema);
                created.apply_delta(&delta);
                created.last_lsn = next_lsn;
                created.wal_commits = 1;
                created.wal_bytes = frame_bytes;
                dbs.entry(tx.db_name.clone()).or_insert(created)
            }
        };

        // Update exact byte accounting.
        let committed_bytes = db.bytes;
        let key_total = self.key_bytes.entry(tx.key.clone()).or_insert(0);
        *key_total = key_total
            .saturating_sub(old_db_bytes)
            .saturating_add(committed_bytes);
        self.total_bytes = self
            .total_bytes
            .saturating_sub(old_db_bytes)
            .saturating_add(committed_bytes);

        // Automatic WAL compaction / checkpointing when threshold is reached.
        if let Some(root) = &self.dir {
            if db.wal_bytes >= self.wal_checkpoint_bytes
                || db.wal_commits >= self.wal_checkpoint_commits
            {
                let db_dir = key_dir_for(root, &tx.key).join(db.db_id.to_string());
                checkpoint_database_dir(&db_dir, db).map_err(|e| IdbError::Io(e.to_string()))?;
            }
        }

        self.promote_queued_transactions();
        Ok(())
    }

    /// Abort `tx_id`, discarding all staged schema/data mutations and releasing
    /// its locks with zero changes to committed state or quotas.
    ///
    /// Also cancels a queued transaction if `tx_id` is still waiting in the
    /// scheduler queue, and closes the connection opened for a `VersionChange`
    /// transaction per IndexedDB 3.0 §4.1.
    pub fn abort_transaction(&mut self, tx_id: TransactionId) -> Result<(), IdbError> {
        if let Some(tx) = self.transactions.remove(&tx_id) {
            if let Some(conn) = tx.upgrade_connection {
                self.connections.remove(&conn);
            }
            self.promote_queued_transactions();
            return Ok(());
        }
        if let Some(pos) = self
            .queued_transactions
            .iter()
            .position(|q| q.tx_id == tx_id)
        {
            self.queued_transactions.remove(pos);
            self.promote_queued_transactions();
            return Ok(());
        }
        Err(IdbError::InvalidStateError(
            "transaction is not active".into(),
        ))
    }

    /// Manually checkpoint a persistent database's snapshot and rotate its WAL.
    pub fn checkpoint_database(&mut self, key: &StorageKey, name: &[u16]) -> Result<(), IdbError> {
        let Some(root) = &self.dir else {
            return Ok(());
        };
        let db = self
            .databases
            .get_mut(key)
            .and_then(|dbs| dbs.get_mut(name))
            .ok_or_else(|| IdbError::NotFoundError("database does not exist".into()))?;
        let db_dir = key_dir_for(root, key).join(db.db_id.to_string());
        checkpoint_database_dir(&db_dir, db).map_err(|e| IdbError::Io(e.to_string()))
    }

    fn alloc_tx_id(&mut self) -> TransactionId {
        let id = TransactionId(self.next_tx_id);
        self.next_tx_id = self.next_tx_id.saturating_add(1);
        id
    }

    fn alloc_connection_id(&mut self, key: StorageKey, db_name: Vec<u16>) -> ConnectionId {
        let id = ConnectionId(self.next_connection_id);
        self.next_connection_id = self.next_connection_id.saturating_add(1);
        self.connections
            .insert(id, ConnectionEntry { key, db_name });
        id
    }

    fn alloc_request_id(&mut self) -> PendingRequestId {
        let id = PendingRequestId(self.next_request_id);
        self.next_request_id = self.next_request_id.saturating_add(1);
        id
    }

    fn collect_unblocked_events(&self, key: &StorageKey, db_name: &[u16]) -> Vec<LifecycleEvent> {
        if !self.open_connections(key, db_name).is_empty() || self.has_any_active_tx(key, db_name) {
            return Vec::new();
        }
        self.pending_requests
            .iter()
            .filter(|(_, req)| &req.key == key && req.db_name.as_slice() == db_name)
            .map(|(&request, req)| LifecycleEvent::Unblocked {
                request,
                storage_key: req.key.clone(),
                db_name: req.db_name.clone(),
            })
            .collect()
    }

    fn has_any_active_tx(&self, key: &StorageKey, db_name: &[u16]) -> bool {
        self.transactions
            .values()
            .any(|tx| &tx.key == key && tx.db_name.as_slice() == db_name)
    }

    fn has_versionchange_tx(&self, key: &StorageKey, db_name: &[u16]) -> bool {
        self.transactions.values().any(|tx| {
            &tx.key == key
                && tx.db_name.as_slice() == db_name
                && tx.mode == TransactionMode::VersionChange
        })
    }

    fn tx(&self, tx_id: TransactionId) -> Result<&TransactionState, IdbError> {
        self.transactions
            .get(&tx_id)
            .ok_or_else(|| IdbError::InvalidStateError("transaction is not active".into()))
    }

    fn tx_mut(&mut self, tx_id: TransactionId) -> Result<&mut TransactionState, IdbError> {
        self.transactions
            .get_mut(&tx_id)
            .ok_or_else(|| IdbError::InvalidStateError("transaction is not active".into()))
    }

    fn check_scope(&self, tx: &TransactionState, store_name: &[u16]) -> Result<(), IdbError> {
        if tx.mode == TransactionMode::VersionChange {
            return Ok(());
        }
        if !tx.scope.contains(store_name) {
            return Err(IdbError::NotFoundError(
                "object store is not in transaction scope".into(),
            ));
        }
        Ok(())
    }

    fn effective_store_schema<'a>(
        &'a self,
        tx: &'a TransactionState,
        store_name: &[u16],
    ) -> Result<&'a ObjectStoreSchema, IdbError> {
        if let Some(schema) = &tx.schema_override {
            return schema
                .stores
                .get(store_name)
                .ok_or_else(|| IdbError::NotFoundError("object store does not exist".into()));
        }
        self.databases
            .get(&tx.key)
            .and_then(|dbs| dbs.get(&tx.db_name))
            .and_then(|db| db.schema.stores.get(store_name))
            .ok_or_else(|| IdbError::NotFoundError("object store does not exist".into()))
    }

    fn committed_store_data<'a>(
        &'a self,
        tx: &TransactionState,
        store_id: u64,
    ) -> Option<&'a ObjectStoreData> {
        if tx.deleted_store_ids.contains(&store_id) {
            return None;
        }
        self.databases
            .get(&tx.key)
            .and_then(|dbs| dbs.get(&tx.db_name))
            .and_then(|db| db.stores.get(&store_id))
    }

    fn resolve_readable_store(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
    ) -> Result<u64, IdbError> {
        let tx = self.tx(tx_id)?;
        self.check_scope(tx, store_name)?;
        Ok(self.effective_store_schema(tx, store_name)?.id)
    }

    fn resolve_readable_index(
        &self,
        tx_id: TransactionId,
        store_name: &[u16],
        index_name: &[u16],
    ) -> Result<(u64, u64), IdbError> {
        let tx = self.tx(tx_id)?;
        self.check_scope(tx, store_name)?;
        let store = self.effective_store_schema(tx, store_name)?;
        let index = store
            .indexes
            .get(index_name)
            .ok_or_else(|| IdbError::NotFoundError("index does not exist".into()))?;
        Ok((store.id, index.id))
    }

    fn get_merged_record(
        &self,
        tx_id: TransactionId,
        store_id: u64,
        pk: &IdbKey,
    ) -> Result<Option<StoredRecord>, IdbError> {
        let tx = self.tx(tx_id)?;
        if let Some(overlay) = tx.store_overlays.get(&store_id) {
            if let Some(rec) = overlay.put_records.get(pk) {
                return Ok(Some(rec.clone()));
            }
            if overlay.cleared || overlay.deleted_keys.contains(pk) {
                return Ok(None);
            }
        }
        let Some(committed) = self.committed_store_data(tx, store_id) else {
            return Ok(None);
        };
        let Some(mut rec) = committed.records.get(pk).cloned() else {
            return Ok(None);
        };
        if let Some(overlay) = tx.store_overlays.get(&store_id) {
            for idx_id in &overlay.deleted_indexes {
                rec.index_keys.remove(idx_id);
            }
        }
        Ok(Some(rec))
    }

    fn unique_index_conflicts(
        &self,
        tx_id: TransactionId,
        store_id: u64,
        index_id: u64,
        index_key: &IdbKey,
        self_pk: &IdbKey,
    ) -> Result<bool, IdbError> {
        let entries = self.merged_index_entries(
            tx_id,
            store_id,
            index_id,
            Some(&IdbKeyRange::only(index_key.clone())?),
        )?;
        Ok(entries.iter().any(|(_, pk)| pk != self_pk))
    }

    fn merged_store_records(
        &self,
        tx_id: TransactionId,
        store_id: u64,
        range: Option<&IdbKeyRange>,
    ) -> Result<Vec<(IdbKey, StoredRecord)>, IdbError> {
        let tx = self.tx(tx_id)?;
        let overlay = tx.store_overlays.get(&store_id);
        let cleared = overlay.is_some_and(|o| o.cleared);
        let mut merged: BTreeMap<IdbKey, StoredRecord> = BTreeMap::new();

        if !cleared {
            if let Some(committed) = self.committed_store_data(tx, store_id) {
                for (pk, rec) in &committed.records {
                    if let Some(r) = range {
                        if !r.contains_valid(pk) {
                            continue;
                        }
                    }
                    if let Some(o) = overlay {
                        if o.deleted_keys.contains(pk) {
                            continue;
                        }
                    }
                    let mut cloned = rec.clone();
                    if let Some(o) = overlay {
                        for idx_id in &o.deleted_indexes {
                            cloned.index_keys.remove(idx_id);
                        }
                    }
                    merged.insert(pk.clone(), cloned);
                }
            }
        }

        if let Some(o) = overlay {
            for (pk, rec) in &o.put_records {
                if let Some(r) = range {
                    if !r.contains_valid(pk) {
                        continue;
                    }
                }
                merged.insert(pk.clone(), rec.clone());
            }
        }

        Ok(merged.into_iter().collect())
    }

    fn merged_store_keys(
        &self,
        tx_id: TransactionId,
        store_id: u64,
        range: Option<&IdbKeyRange>,
    ) -> Result<Vec<IdbKey>, IdbError> {
        let tx = self.tx(tx_id)?;
        let overlay = tx.store_overlays.get(&store_id);
        let cleared = overlay.is_some_and(|o| o.cleared);
        let mut merged: BTreeSet<IdbKey> = BTreeSet::new();

        if !cleared {
            if let Some(committed) = self.committed_store_data(tx, store_id) {
                for pk in committed.records.keys() {
                    if let Some(r) = range {
                        if !r.contains_valid(pk) {
                            continue;
                        }
                    }
                    if let Some(o) = overlay {
                        if o.deleted_keys.contains(pk) {
                            continue;
                        }
                    }
                    merged.insert(pk.clone());
                }
            }
        }

        if let Some(o) = overlay {
            for pk in o.put_records.keys() {
                if let Some(r) = range {
                    if !r.contains_valid(pk) {
                        continue;
                    }
                }
                merged.insert(pk.clone());
            }
        }

        Ok(merged.into_iter().collect())
    }

    fn merged_index_entries(
        &self,
        tx_id: TransactionId,
        store_id: u64,
        index_id: u64,
        range: Option<&IdbKeyRange>,
    ) -> Result<Vec<(IdbKey, IdbKey)>, IdbError> {
        let tx = self.tx(tx_id)?;
        let overlay = tx.store_overlays.get(&store_id);
        let cleared = overlay.is_some_and(|o| o.cleared);
        let deleted_index = overlay.is_some_and(|o| o.deleted_indexes.contains(&index_id));
        if deleted_index {
            return Ok(Vec::new());
        }

        let mut merged: BTreeSet<(IdbKey, IdbKey)> = BTreeSet::new();
        if !cleared {
            if let Some(committed) = self.committed_store_data(tx, store_id) {
                if let Some(entries) = committed.index_entries.get(&index_id) {
                    let removed = overlay.and_then(|o| o.index_removed.get(&index_id));
                    for pair in entries {
                        if let Some(r) = range {
                            if !r.contains_valid(&pair.0) {
                                continue;
                            }
                        }
                        if removed.is_some_and(|rem| rem.contains(pair)) {
                            continue;
                        }
                        merged.insert(pair.clone());
                    }
                }
            }
        }

        if let Some(added) = overlay.and_then(|o| o.index_added.get(&index_id)) {
            for pair in added {
                if let Some(r) = range {
                    if !r.contains_valid(&pair.0) {
                        continue;
                    }
                }
                merged.insert(pair.clone());
            }
        }

        Ok(merged.into_iter().collect())
    }

    fn cursor_pairs(
        &self,
        tx_id: TransactionId,
        store_id: u64,
        index_id: Option<u64>,
        range: Option<&IdbKeyRange>,
    ) -> Result<Vec<(IdbKey, IdbKey)>, IdbError> {
        match index_id {
            None => Ok(self
                .merged_store_keys(tx_id, store_id, range)?
                .into_iter()
                .map(|pk| (pk.clone(), pk))
                .collect()),
            Some(iid) => self.merged_index_entries(tx_id, store_id, iid, range),
        }
    }

    fn build_cursor_record(
        &self,
        tx_id: TransactionId,
        store_id: u64,
        key: &IdbKey,
        primary_key: &IdbKey,
        keys_only: bool,
    ) -> Result<CursorRecord, IdbError> {
        let value = if keys_only {
            None
        } else {
            self.get_merged_record(tx_id, store_id, primary_key)?
                .map(|rec| rec.value)
        };
        Ok(CursorRecord {
            key: key.clone(),
            primary_key: primary_key.clone(),
            value,
        })
    }
}

fn key_dir_for(idb_root: &Path, key: &StorageKey) -> PathBuf {
    idb_root.join(hex_hash(key.encode().as_bytes()))
}

fn normalize_index_keys(
    index: &IndexSchema,
    raw_keys: Vec<IdbKey>,
) -> Result<Vec<IdbKey>, IdbError> {
    if !index.multi_entry {
        if raw_keys.len() > 1 {
            return Err(IdbError::DataError(
                "multiple index keys provided for non-multiEntry index".into(),
            ));
        }
        let mut out = Vec::with_capacity(raw_keys.len());
        for k in raw_keys {
            out.push(k.normalized()?);
        }
        return Ok(out);
    }
    let mut dedup = BTreeSet::new();
    for k in raw_keys {
        dedup.insert(k.normalized()?);
    }
    Ok(dedup.into_iter().collect())
}

fn select_initial_position(
    pairs: &[(IdbKey, IdbKey)],
    direction: CursorDirection,
) -> Option<(IdbKey, IdbKey)> {
    match direction {
        CursorDirection::Next | CursorDirection::NextUnique => pairs.first().cloned(),
        CursorDirection::Prev => pairs.last().cloned(),
        CursorDirection::PrevUnique => {
            let max_key = &pairs.last()?.0;
            pairs.iter().find(|(k, _)| k == max_key).cloned()
        }
    }
}

fn select_prev_unique_le(
    pairs: &[(IdbKey, IdbKey)],
    upper_inclusive: &IdbKey,
) -> Option<(IdbKey, IdbKey)> {
    let target_key = &pairs.iter().rev().find(|(k, _)| k <= upper_inclusive)?.0;
    pairs.iter().find(|(k, _)| k == target_key).cloned()
}

fn step_cursor_once(
    pairs: &[(IdbKey, IdbKey)],
    direction: CursorDirection,
    cur_k: &IdbKey,
    cur_pk: &IdbKey,
) -> Option<(IdbKey, IdbKey)> {
    match direction {
        CursorDirection::Next => pairs
            .iter()
            .find(|(k, pk)| (k, pk) > (cur_k, cur_pk))
            .cloned(),
        CursorDirection::NextUnique => pairs.iter().find(|(k, _)| k > cur_k).cloned(),
        CursorDirection::Prev => pairs
            .iter()
            .rev()
            .find(|(k, pk)| (k, pk) < (cur_k, cur_pk))
            .cloned(),
        CursorDirection::PrevUnique => {
            let prev_key = &pairs.iter().rev().find(|(k, _)| k < cur_k)?.0;
            pairs.iter().find(|(k, _)| k == prev_key).cloned()
        }
    }
}

fn build_tx_delta(tx: &TransactionState) -> TxDelta {
    let mut store_deltas = Vec::with_capacity(tx.store_overlays.len());
    for (&store_id, overlay) in &tx.store_overlays {
        if tx.deleted_store_ids.contains(&store_id) {
            continue;
        }
        store_deltas.push((
            store_id,
            StoreDelta {
                cleared: overlay.cleared,
                key_generator: overlay.key_generator,
                deleted_indexes: overlay.deleted_indexes.iter().copied().collect(),
                deleted_keys: overlay.deleted_keys.iter().cloned().collect(),
                put_records: overlay
                    .put_records
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            },
        ));
    }
    TxDelta {
        schema: tx.schema_override.clone(),
        deleted_store_ids: tx.deleted_store_ids.iter().copied().collect(),
        store_deltas,
    }
}

fn compute_post_commit_bytes(
    committed: Option<&DatabaseState>,
    delta: &TxDelta,
) -> Result<usize, IdbError> {
    let deleted_stores: BTreeSet<u64> = delta.deleted_store_ids.iter().copied().collect();
    let delta_map: BTreeMap<u64, &StoreDelta> = delta
        .store_deltas
        .iter()
        .map(|(id, sd)| (*id, sd))
        .collect();

    let mut total = 0usize;

    if let Some(db) = committed {
        for (&store_id, store) in &db.stores {
            if deleted_stores.contains(&store_id) {
                continue;
            }
            let store_bytes = match delta_map.get(&store_id) {
                None => store.bytes,
                Some(sd) => compute_store_post_bytes(Some(store), sd)?,
            };
            total = total
                .checked_add(store_bytes)
                .ok_or(IdbError::QuotaExceeded)?;
        }
    }

    for (store_id, sd) in &delta.store_deltas {
        if deleted_stores.contains(store_id) {
            continue;
        }
        let already_counted = committed.is_some_and(|db| db.stores.contains_key(store_id));
        if !already_counted {
            let store_bytes = compute_store_post_bytes(None, sd)?;
            total = total
                .checked_add(store_bytes)
                .ok_or(IdbError::QuotaExceeded)?;
        }
    }

    Ok(total)
}

fn compute_store_post_bytes(
    committed: Option<&ObjectStoreData>,
    sd: &StoreDelta,
) -> Result<usize, IdbError> {
    let mut bytes = if sd.cleared {
        0usize
    } else {
        committed.map_or(0, |s| s.bytes)
    };

    if !sd.cleared {
        if let Some(store) = committed {
            let deleted_keys: BTreeSet<&IdbKey> = sd.deleted_keys.iter().collect();
            let put_keys: BTreeSet<&IdbKey> = sd.put_records.iter().map(|(pk, _)| pk).collect();

            for pk in &deleted_keys {
                if let Some(old) = store.records.get(*pk) {
                    bytes = bytes.saturating_sub(record_cost(pk, old));
                }
            }
            for pk in &put_keys {
                if deleted_keys.contains(pk) {
                    continue;
                }
                if let Some(old) = store.records.get(*pk) {
                    bytes = bytes.saturating_sub(record_cost(pk, old));
                }
            }
            if !sd.deleted_indexes.is_empty() {
                for (pk, rec) in &store.records {
                    if deleted_keys.contains(pk) || put_keys.contains(pk) {
                        continue;
                    }
                    for idx_id in &sd.deleted_indexes {
                        if let Some(keys) = rec.index_keys.get(idx_id) {
                            for k in keys {
                                bytes = bytes.saturating_sub(k.encoded_size());
                            }
                        }
                    }
                }
            }
        }
    }

    for (pk, rec) in &sd.put_records {
        bytes = bytes
            .checked_add(record_cost(pk, rec))
            .ok_or(IdbError::QuotaExceeded)?;
    }

    Ok(bytes)
}
