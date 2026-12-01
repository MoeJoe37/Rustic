//! Persistent IndexedDB manifest, snapshots, and crash-recoverable WAL.
//!
//! Layout under `<profile_dir>/idb/<hash(storage_key)>/`:
//! - `manifest`: `RUSTICPF` v1 atomic file mapping `db_name -> db_id`.
//! - `<db_id>/snapshot`: `RUSTICPF` v1 atomic file holding full database state
//!   and `last_lsn`.
//! - `<db_id>/wal.log`: append-only framed log (`RUSTICWL`, version, lsn, kind,
//!   len, payload, crc32), synced with `sync_all()` before commit returns.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::file::{
    FileError, Reader, crc32, put_bool, put_bytes, put_u32, put_u64, put_utf8, put_utf16,
    read_versioned, sync_dir, write_atomic,
};
use crate::key::StorageKey;
use crate::profile::Recovery;

use super::key::{IdbKey, decode_key, encode_key};
use super::schema::{DatabaseSchema, decode_database_schema, encode_database_schema};

pub(crate) const WAL_MAGIC: &[u8; 8] = b"RUSTICWL";
pub(crate) const WAL_FORMAT_VERSION: u32 = 1;
pub(crate) const WAL_HEADER_BYTES: usize = 8 + 4 + 8 + 1 + 4;
pub(crate) const WAL_TRAILER_BYTES: usize = 4;
pub(crate) const WAL_KIND_TX_COMMIT: u8 = 1;
pub(crate) const WAL_KIND_DELETE_DB: u8 = 2;

pub(crate) const MANIFEST_FILE: &str = "manifest";
pub(crate) const SNAPSHOT_FILE: &str = "snapshot";
pub(crate) const WAL_FILE: &str = "wal.log";

/// Default WAL size threshold (1 MiB) that triggers automatic checkpointing.
pub const DEFAULT_WAL_CHECKPOINT_BYTES: u64 = 1024 * 1024;
/// Default WAL commit count threshold (128 commits) that triggers automatic checkpointing.
pub const DEFAULT_WAL_CHECKPOINT_COMMITS: u64 = 128;

/// One committed record inside an object store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StoredRecord {
    pub(crate) value: Vec<u8>,
    /// Extracted index keys per index ID.
    pub(crate) index_keys: BTreeMap<u64, Vec<IdbKey>>,
}

/// Exact quota byte cost of one stored record (encoded primary key + value +
/// encoded index keys).
pub(crate) fn record_cost(primary_key: &IdbKey, record: &StoredRecord) -> usize {
    let mut total = primary_key
        .encoded_size()
        .saturating_add(record.value.len());
    for keys in record.index_keys.values() {
        for key in keys {
            total = total.saturating_add(key.encoded_size());
        }
    }
    total
}

/// Committed data for one object store.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ObjectStoreData {
    pub(crate) records: BTreeMap<IdbKey, StoredRecord>,
    pub(crate) index_entries: BTreeMap<u64, BTreeSet<(IdbKey, IdbKey)>>,
    pub(crate) bytes: usize,
}

impl ObjectStoreData {
    pub(crate) fn insert_record(&mut self, primary_key: IdbKey, record: StoredRecord) {
        let added = record_cost(&primary_key, &record);
        if let Some(old) = self.records.remove(&primary_key) {
            self.bytes = self.bytes.saturating_sub(record_cost(&primary_key, &old));
            for (index_id, old_keys) in &old.index_keys {
                if let Some(entries) = self.index_entries.get_mut(index_id) {
                    for old_ik in old_keys {
                        entries.remove(&(old_ik.clone(), primary_key.clone()));
                    }
                }
            }
        }
        for (index_id, new_keys) in &record.index_keys {
            let entries = self.index_entries.entry(*index_id).or_default();
            for new_ik in new_keys {
                entries.insert((new_ik.clone(), primary_key.clone()));
            }
        }
        self.records.insert(primary_key, record);
        self.bytes = self.bytes.saturating_add(added);
    }

    pub(crate) fn remove_record(&mut self, primary_key: &IdbKey) {
        if let Some(old) = self.records.remove(primary_key) {
            self.bytes = self.bytes.saturating_sub(record_cost(primary_key, &old));
            for (index_id, old_keys) in &old.index_keys {
                if let Some(entries) = self.index_entries.get_mut(index_id) {
                    for old_ik in old_keys {
                        entries.remove(&(old_ik.clone(), primary_key.clone()));
                    }
                }
            }
        }
    }

    pub(crate) fn remove_index(&mut self, index_id: u64) {
        self.index_entries.remove(&index_id);
        for record in self.records.values_mut() {
            if let Some(removed_keys) = record.index_keys.remove(&index_id) {
                for key in &removed_keys {
                    self.bytes = self.bytes.saturating_sub(key.encoded_size());
                }
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.records.clear();
        for entries in self.index_entries.values_mut() {
            entries.clear();
        }
        self.bytes = 0;
    }

    pub(crate) fn recount(&mut self) -> usize {
        let mut total = 0usize;
        for (pk, record) in &self.records {
            total = total.saturating_add(record_cost(pk, record));
        }
        self.bytes = total;
        total
    }
}

/// Full committed state of one IndexedDB database.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DatabaseState {
    pub(crate) db_id: u64,
    pub(crate) schema: DatabaseSchema,
    pub(crate) stores: BTreeMap<u64, ObjectStoreData>,
    pub(crate) bytes: usize,
    pub(crate) last_lsn: u64,
    pub(crate) wal_commits: u64,
    pub(crate) wal_bytes: u64,
}

impl DatabaseState {
    pub(crate) fn new(db_id: u64, schema: DatabaseSchema) -> Self {
        let mut stores = BTreeMap::new();
        for store in schema.stores.values() {
            stores.insert(store.id, ObjectStoreData::default());
        }
        Self {
            db_id,
            schema,
            stores,
            bytes: 0,
            last_lsn: 0,
            wal_commits: 0,
            wal_bytes: 0,
        }
    }

    pub(crate) fn recount(&mut self) -> usize {
        let mut total = 0usize;
        for store in self.stores.values_mut() {
            total = total.saturating_add(store.recount());
        }
        self.bytes = total;
        total
    }

    pub(crate) fn apply_delta(&mut self, delta: &TxDelta) {
        if let Some(schema) = &delta.schema {
            self.schema = schema.clone();
        }
        for &deleted_store_id in &delta.deleted_store_ids {
            if let Some(removed) = self.stores.remove(&deleted_store_id) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
        // Ensure every store in current schema has a data entry.
        for store in self.schema.stores.values() {
            self.stores.entry(store.id).or_default();
        }
        for (store_id, store_delta) in &delta.store_deltas {
            if let Some(store_schema) = self.schema.stores.values_mut().find(|s| s.id == *store_id)
            {
                if let Some(kg) = store_delta.key_generator {
                    store_schema.key_generator = kg;
                }
            }
            let data = self.stores.entry(*store_id).or_default();
            let before = data.bytes;
            if store_delta.cleared {
                data.clear();
            }
            for &index_id in &store_delta.deleted_indexes {
                data.remove_index(index_id);
            }
            for pk in &store_delta.deleted_keys {
                data.remove_record(pk);
            }
            for (pk, record) in &store_delta.put_records {
                data.insert_record(pk.clone(), record.clone());
            }
            let after = data.bytes;
            self.bytes = self.bytes.saturating_sub(before).saturating_add(after);
        }
    }
}

/// Serializable per-store write delta for a committed transaction.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct StoreDelta {
    pub(crate) cleared: bool,
    pub(crate) key_generator: Option<u64>,
    pub(crate) deleted_indexes: Vec<u64>,
    pub(crate) deleted_keys: Vec<IdbKey>,
    pub(crate) put_records: Vec<(IdbKey, StoredRecord)>,
}

/// Serializable full transaction delta committed to the WAL.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TxDelta {
    pub(crate) schema: Option<DatabaseSchema>,
    pub(crate) deleted_store_ids: Vec<u64>,
    pub(crate) store_deltas: Vec<(u64, StoreDelta)>,
}

/// Storage-key manifest mapping `db_name -> db_id`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct KeyManifest {
    pub(crate) storage_key: StorageKey,
    pub(crate) next_db_id: u64,
    pub(crate) databases: BTreeMap<Vec<u16>, u64>,
}

impl KeyManifest {
    pub(crate) fn new(storage_key: StorageKey) -> Self {
        Self {
            storage_key,
            next_db_id: 1,
            databases: BTreeMap::new(),
        }
    }
}

pub(crate) fn encode_manifest(manifest: &KeyManifest) -> Vec<u8> {
    let mut out = Vec::new();
    put_utf8(&mut out, &manifest.storage_key.encode());
    put_u64(&mut out, manifest.next_db_id);
    put_u32(&mut out, manifest.databases.len());
    for (name, &db_id) in &manifest.databases {
        put_utf16(&mut out, name);
        put_u64(&mut out, db_id);
    }
    out
}

pub(crate) fn decode_manifest(bytes: &[u8]) -> Result<KeyManifest, FileError> {
    let mut reader = Reader::new(bytes);
    let storage_key = StorageKey::decode(reader.utf8()?).ok_or(FileError::Corrupt)?;
    let next_db_id = reader.u64()?;
    let count = reader.count(12)?;
    let mut databases = BTreeMap::new();
    for _ in 0..count {
        let name = reader.utf16()?;
        let db_id = reader.u64()?;
        if databases.insert(name, db_id).is_some() {
            return Err(FileError::Corrupt);
        }
    }
    if !reader.is_empty() {
        return Err(FileError::Corrupt);
    }
    Ok(KeyManifest {
        storage_key,
        next_db_id,
        databases,
    })
}

pub(crate) fn write_manifest(key_dir: &Path, manifest: &KeyManifest) -> io::Result<()> {
    fs::create_dir_all(key_dir)?;
    let payload = encode_manifest(manifest);
    write_atomic(key_dir, MANIFEST_FILE, &payload)
}

fn encode_stored_record(out: &mut Vec<u8>, pk: &IdbKey, record: &StoredRecord) -> io::Result<()> {
    let encoded_pk =
        encode_key(pk).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    put_bytes(out, &encoded_pk);
    put_bytes(out, &record.value);
    put_u32(out, record.index_keys.len());
    for (&index_id, keys) in &record.index_keys {
        put_u64(out, index_id);
        put_u32(out, keys.len());
        for key in keys {
            let encoded = encode_key(key)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            put_bytes(out, &encoded);
        }
    }
    Ok(())
}

fn decode_stored_record(reader: &mut Reader<'_>) -> Result<(IdbKey, StoredRecord), FileError> {
    let pk = decode_key(reader.bytes()?).map_err(|_| FileError::Corrupt)?;
    let value = reader.bytes()?.to_vec();
    let idx_count = reader.count(12)?;
    let mut index_keys = BTreeMap::new();
    for _ in 0..idx_count {
        let index_id = reader.u64()?;
        let key_count = reader.count(4)?;
        let mut keys = Vec::with_capacity(key_count);
        for _ in 0..key_count {
            keys.push(decode_key(reader.bytes()?).map_err(|_| FileError::Corrupt)?);
        }
        if index_keys.insert(index_id, keys).is_some() {
            return Err(FileError::Corrupt);
        }
    }
    Ok((pk, StoredRecord { value, index_keys }))
}

pub(crate) fn encode_snapshot(state: &DatabaseState) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    put_u64(&mut out, state.last_lsn);
    encode_database_schema(&mut out, &state.schema);
    put_u32(&mut out, state.stores.len());
    for (&store_id, data) in &state.stores {
        put_u64(&mut out, store_id);
        put_u32(&mut out, data.records.len());
        for (pk, record) in &data.records {
            encode_stored_record(&mut out, pk, record)?;
        }
    }
    Ok(out)
}

pub(crate) fn decode_snapshot(db_id: u64, bytes: &[u8]) -> Result<DatabaseState, FileError> {
    let mut reader = Reader::new(bytes);
    let last_lsn = reader.u64()?;
    let schema = decode_database_schema(&mut reader)?;
    let store_count = reader.count(12)?;
    let mut stores = BTreeMap::new();
    for _ in 0..store_count {
        let store_id = reader.u64()?;
        let rec_count = reader.count(12)?;
        let mut data = ObjectStoreData::default();
        for _ in 0..rec_count {
            let (pk, record) = decode_stored_record(&mut reader)?;
            data.insert_record(pk, record);
        }
        if stores.insert(store_id, data).is_some() {
            return Err(FileError::Corrupt);
        }
    }
    if !reader.is_empty() {
        return Err(FileError::Corrupt);
    }
    for store in schema.stores.values() {
        stores.entry(store.id).or_default();
    }
    let mut state = DatabaseState {
        db_id,
        schema,
        stores,
        bytes: 0,
        last_lsn,
        wal_commits: 0,
        wal_bytes: 0,
    };
    state.recount();
    Ok(state)
}

pub(crate) fn encode_tx_delta(delta: &TxDelta) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    match &delta.schema {
        None => put_bool(&mut out, false),
        Some(schema) => {
            put_bool(&mut out, true);
            encode_database_schema(&mut out, schema);
        }
    }
    put_u32(&mut out, delta.deleted_store_ids.len());
    for &id in &delta.deleted_store_ids {
        put_u64(&mut out, id);
    }
    put_u32(&mut out, delta.store_deltas.len());
    for (store_id, sd) in &delta.store_deltas {
        put_u64(&mut out, *store_id);
        put_bool(&mut out, sd.cleared);
        match sd.key_generator {
            None => put_bool(&mut out, false),
            Some(kg) => {
                put_bool(&mut out, true);
                put_u64(&mut out, kg);
            }
        }
        put_u32(&mut out, sd.deleted_indexes.len());
        for &idx_id in &sd.deleted_indexes {
            put_u64(&mut out, idx_id);
        }
        put_u32(&mut out, sd.deleted_keys.len());
        for pk in &sd.deleted_keys {
            let encoded = encode_key(pk)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            put_bytes(&mut out, &encoded);
        }
        put_u32(&mut out, sd.put_records.len());
        for (pk, record) in &sd.put_records {
            encode_stored_record(&mut out, pk, record)?;
        }
    }
    Ok(out)
}

pub(crate) fn decode_tx_delta(bytes: &[u8]) -> Result<TxDelta, FileError> {
    let mut reader = Reader::new(bytes);
    let schema = if reader.bool()? {
        Some(decode_database_schema(&mut reader)?)
    } else {
        None
    };
    let del_store_count = reader.count(8)?;
    let mut deleted_store_ids = Vec::with_capacity(del_store_count);
    for _ in 0..del_store_count {
        deleted_store_ids.push(reader.u64()?);
    }
    let sd_count = reader.count(22)?;
    let mut store_deltas = Vec::with_capacity(sd_count);
    for _ in 0..sd_count {
        let store_id = reader.u64()?;
        let cleared = reader.bool()?;
        let key_generator = if reader.bool()? {
            Some(reader.u64()?)
        } else {
            None
        };
        let del_idx_count = reader.count(8)?;
        let mut deleted_indexes = Vec::with_capacity(del_idx_count);
        for _ in 0..del_idx_count {
            deleted_indexes.push(reader.u64()?);
        }
        let del_key_count = reader.count(4)?;
        let mut deleted_keys = Vec::with_capacity(del_key_count);
        for _ in 0..del_key_count {
            deleted_keys.push(decode_key(reader.bytes()?).map_err(|_| FileError::Corrupt)?);
        }
        let put_count = reader.count(12)?;
        let mut put_records = Vec::with_capacity(put_count);
        for _ in 0..put_count {
            put_records.push(decode_stored_record(&mut reader)?);
        }
        store_deltas.push((
            store_id,
            StoreDelta {
                cleared,
                key_generator,
                deleted_indexes,
                deleted_keys,
                put_records,
            },
        ));
    }
    if !reader.is_empty() {
        return Err(FileError::Corrupt);
    }
    Ok(TxDelta {
        schema,
        deleted_store_ids,
        store_deltas,
    })
}

/// Append one WAL frame to `<db_dir>/wal.log` and optionally call `sync_all()`
/// depending on transaction durability (`Strict`/`Default` sync; `Relaxed` does not).
/// Returns the total byte length of the frame appended.
pub(crate) fn append_wal_frame(
    db_dir: &Path,
    lsn: u64,
    kind: u8,
    payload: &[u8],
    sync: bool,
) -> io::Result<u64> {
    fs::create_dir_all(db_dir)?;
    let payload_len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "WAL frame too large"))?;
    let total_len = WAL_HEADER_BYTES
        .checked_add(payload.len())
        .and_then(|n| n.checked_add(WAL_TRAILER_BYTES))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "WAL frame size overflow"))?;
    let mut frame = Vec::with_capacity(total_len);
    frame.extend_from_slice(WAL_MAGIC);
    frame.extend_from_slice(&WAL_FORMAT_VERSION.to_le_bytes());
    frame.extend_from_slice(&lsn.to_le_bytes());
    frame.push(kind);
    frame.extend_from_slice(&payload_len.to_le_bytes());
    frame.extend_from_slice(payload);
    let crc = crc32(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());

    let wal_path = db_dir.join(WAL_FILE);
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&wal_path)?;
    file.write_all(&frame)?;
    if sync {
        file.sync_all()?;
    }
    Ok(frame.len() as u64)
}

/// Write an atomic snapshot and rotate (truncate) `wal.log`.
pub(crate) fn checkpoint_database_dir(db_dir: &Path, state: &mut DatabaseState) -> io::Result<()> {
    fs::create_dir_all(db_dir)?;
    let payload = encode_snapshot(state)?;
    write_atomic(db_dir, SNAPSHOT_FILE, &payload)?;
    let wal_path = db_dir.join(WAL_FILE);
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&wal_path)?;
    file.sync_all()?;
    sync_dir(db_dir);
    state.wal_commits = 0;
    state.wal_bytes = 0;
    Ok(())
}

/// Outcome of loading one database directory from `snapshot` + `wal.log`.
pub(crate) enum WalLoadOutcome {
    /// Loaded intact (possibly after truncating a torn/corrupt tail frame).
    Loaded {
        state: DatabaseState,
        recoveries: Vec<Recovery>,
    },
    /// The database was deleted by a committed `DeleteDb` WAL record.
    Deleted { recoveries: Vec<Recovery> },
}

/// Why loading a database directory failed cleanly.
pub(crate) enum WalLoadError {
    NewerFormat(u32),
    Corrupt(String),
    Io(io::Error),
}

fn find_magic(haystack: &[u8]) -> bool {
    haystack
        .windows(WAL_MAGIC.len())
        .any(|window| window == WAL_MAGIC)
}

fn truncate_wal(wal_path: &Path, new_len: u64) -> io::Result<()> {
    let file = OpenOptions::new().write(true).open(wal_path)?;
    file.set_len(new_len)?;
    file.sync_all()?;
    Ok(())
}

/// Load a database directory by reading `snapshot` (if present) and replaying
/// `wal.log` frames with `lsn > last_lsn`.
pub(crate) fn load_database_dir(
    db_dir: &Path,
    db_id: u64,
    label_prefix: &str,
    max_bytes: usize,
) -> Result<WalLoadOutcome, WalLoadError> {
    let mut recoveries = Vec::new();
    let snapshot_path = db_dir.join(SNAPSHOT_FILE);
    let mut state: Option<DatabaseState> = match read_versioned(&snapshot_path, max_bytes) {
        Ok(None) => None,
        Ok(Some(payload)) => Some(
            decode_snapshot(db_id, &payload)
                .map_err(|e| WalLoadError::Corrupt(format!("corrupt snapshot: {e}")))?,
        ),
        Err(FileError::NewerVersion(v)) => return Err(WalLoadError::NewerFormat(v)),
        Err(FileError::Io(e)) => return Err(WalLoadError::Io(e)),
        Err(e) => return Err(WalLoadError::Corrupt(format!("unreadable snapshot: {e}"))),
    };

    let wal_path = db_dir.join(WAL_FILE);
    let wal_bytes = match fs::File::open(&wal_path) {
        Ok(file) => {
            let max_wal = max_bytes.saturating_mul(4).max(4 * 1024 * 1024);
            let meta = file.metadata().map_err(WalLoadError::Io)?;
            if !meta.is_file() {
                return Err(WalLoadError::Corrupt(
                    "wal.log is not a regular file".into(),
                ));
            }
            if meta.len() > max_wal as u64 {
                return Err(WalLoadError::Corrupt("wal.log exceeds quota limit".into()));
            }
            let mut buf = Vec::new();
            file.take(max_wal as u64 + 1)
                .read_to_end(&mut buf)
                .map_err(WalLoadError::Io)?;
            if buf.len() > max_wal {
                return Err(WalLoadError::Corrupt("wal.log exceeds quota limit".into()));
            }
            buf
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(WalLoadError::Io(e)),
    };

    let mut offset = 0usize;
    let mut deleted = false;
    let mut wal_commits = 0u64;
    let mut truncated_tail_at: Option<(usize, &'static str)> = None;

    while offset < wal_bytes.len() {
        let rem = &wal_bytes[offset..];
        let has_later_magic = rem.len() > 1 && find_magic(&rem[1..]);

        if rem.len() < WAL_HEADER_BYTES {
            if has_later_magic {
                return Err(WalLoadError::Corrupt(
                    "mid-file truncated WAL frame header".into(),
                ));
            }
            truncated_tail_at = Some((offset, "truncated WAL tail header"));
            break;
        }

        if &rem[..8] != WAL_MAGIC {
            if has_later_magic {
                return Err(WalLoadError::Corrupt("mid-file WAL magic mismatch".into()));
            }
            truncated_tail_at = Some((offset, "corrupt WAL tail magic"));
            break;
        }

        let version = u32::from_le_bytes(rem[8..12].try_into().expect("four bytes"));
        let lsn = u64::from_le_bytes(rem[12..20].try_into().expect("eight bytes"));
        let kind = rem[20];
        let payload_len = u32::from_le_bytes(rem[21..25].try_into().expect("four bytes")) as usize;

        let frame_len = WAL_HEADER_BYTES
            .checked_add(payload_len)
            .and_then(|n| n.checked_add(WAL_TRAILER_BYTES));
        let Some(frame_len) = frame_len else {
            if has_later_magic {
                return Err(WalLoadError::Corrupt("mid-file WAL length overflow".into()));
            }
            truncated_tail_at = Some((offset, "corrupt WAL tail length"));
            break;
        };

        if frame_len > rem.len() {
            if has_later_magic {
                return Err(WalLoadError::Corrupt("mid-file truncated WAL frame".into()));
            }
            truncated_tail_at = Some((offset, "truncated WAL tail frame"));
            break;
        }

        let frame = &rem[..frame_len];
        let is_last_frame = offset + frame_len == wal_bytes.len();
        let stored_crc = u32::from_le_bytes(
            frame[frame_len - WAL_TRAILER_BYTES..]
                .try_into()
                .expect("four bytes"),
        );
        let computed_crc = crc32(&frame[..frame_len - WAL_TRAILER_BYTES]);

        if stored_crc != computed_crc {
            if is_last_frame || !has_later_magic {
                truncated_tail_at = Some((offset, "WAL tail frame CRC-32 mismatch"));
                break;
            }
            return Err(WalLoadError::Corrupt(
                "mid-file WAL frame CRC-32 mismatch".into(),
            ));
        }

        if version > WAL_FORMAT_VERSION {
            return Err(WalLoadError::NewerFormat(version));
        }
        if version < WAL_FORMAT_VERSION {
            return Err(WalLoadError::Corrupt(
                "unsupported older WAL version".into(),
            ));
        }

        let current_lsn = state.as_ref().map_or(0, |s| s.last_lsn);
        if lsn > current_lsn {
            let payload = &frame[WAL_HEADER_BYTES..frame_len - WAL_TRAILER_BYTES];
            match kind {
                WAL_KIND_TX_COMMIT => {
                    let delta = match decode_tx_delta(payload) {
                        Ok(delta) => delta,
                        Err(_) if is_last_frame => {
                            truncated_tail_at = Some((offset, "corrupt WAL tail payload"));
                            break;
                        }
                        Err(_) => {
                            return Err(WalLoadError::Corrupt(
                                "mid-file WAL TxCommit payload corrupt".into(),
                            ));
                        }
                    };
                    let db = match state.as_mut() {
                        Some(db) => db,
                        None => {
                            let Some(schema) = delta.schema.clone() else {
                                if is_last_frame {
                                    truncated_tail_at =
                                        Some((offset, "WAL tail missing initial schema"));
                                    break;
                                }
                                return Err(WalLoadError::Corrupt(
                                    "WAL TxCommit missing initial database schema".into(),
                                ));
                            };
                            state.insert(DatabaseState::new(db_id, schema))
                        }
                    };
                    db.apply_delta(&delta);
                    db.last_lsn = lsn;
                    deleted = false;
                }
                WAL_KIND_DELETE_DB => {
                    deleted = true;
                    if let Some(db) = state.as_mut() {
                        db.last_lsn = lsn;
                    }
                }
                _ => {
                    if is_last_frame {
                        truncated_tail_at = Some((offset, "unknown WAL tail frame kind"));
                        break;
                    }
                    return Err(WalLoadError::Corrupt(
                        "unknown mid-file WAL frame kind".into(),
                    ));
                }
            }
        }

        offset += frame_len;
        wal_commits += 1;
    }

    if let Some((good_len, reason)) = truncated_tail_at {
        truncate_wal(&wal_path, good_len as u64).map_err(WalLoadError::Io)?;
        recoveries.push(Recovery {
            file: format!("{label_prefix}/{WAL_FILE}"),
            reason: reason.to_owned(),
            moved_to: wal_path,
        });
    }

    if deleted {
        return Ok(WalLoadOutcome::Deleted { recoveries });
    }

    match state {
        Some(mut db) => {
            db.wal_commits = wal_commits;
            db.wal_bytes = offset as u64;
            db.recount();
            Ok(WalLoadOutcome::Loaded {
                state: db,
                recoveries,
            })
        }
        None => {
            // Directory existed with no valid snapshot and no committed frames
            // (for example, crash during initial DB creation before first commit).
            Ok(WalLoadOutcome::Deleted { recoveries })
        }
    }
}

/// Remove leftover `.tmp` files in a directory (best effort).
pub(crate) fn remove_tmp_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path: PathBuf = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.ends_with(".tmp") {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
}
