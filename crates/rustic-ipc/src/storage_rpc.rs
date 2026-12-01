//! Broker IPC messages for IndexedDB, Cache API, Service Workers and StorageManager
//! quota/persistence (protocol v4).
//!
//! Every list length is validated against a strict bound and against remaining frame
//! bytes before allocation so a hostile renderer cannot trigger unbounded memory growth.

use crate::protocol::MAX_HEADERS;
use crate::wire::{DecodeError, Reader, Writer};

/// Most object stores in one IndexedDB transaction scope or database list.
pub const MAX_IDB_NAMES: usize = 1024;
/// Most key-path segments in one IndexedDB key path.
pub const MAX_KEY_PATH_PARTS: usize = 64;
/// Most records or keys returned in one IndexedDB `getAll` / `getAllKeys` reply.
pub const MAX_IDB_RESULTS: usize = 65_536;
/// Most Cache API entries or cache names returned in one reply.
pub const MAX_CACHE_RESULTS: usize = 16_384;
/// Most Service Worker registrations returned in one reply.
pub const MAX_SW_REGISTRATIONS: usize = 1024;

/// A UTF-16 string encoded as little-endian code units.
fn put_units(writer: &mut Writer, units: &[u16]) {
    writer.u32(u32::try_from(units.len()).unwrap_or(u32::MAX));
    for &unit in units {
        writer.u16(unit);
    }
}

fn get_units(reader: &mut Reader<'_>) -> Result<Vec<u16>, DecodeError> {
    let count = reader.u32()? as usize;
    let mut out = Vec::new();
    // Bounded check: each u16 takes 2 bytes. We allocate incrementally only after
    // validating that we won't exceed a sane cap; Reader::u16 checks remaining bytes.
    if count > 1_048_576 {
        return Err(DecodeError::OutOfRange);
    }
    out.reserve(count.min(1024));
    for _ in 0..count {
        out.push(reader.u16()?);
    }
    Ok(out)
}

fn put_units_list(writer: &mut Writer, items: &[Vec<u16>]) {
    writer.u32(u32::try_from(items.len()).unwrap_or(u32::MAX));
    for item in items {
        put_units(writer, item);
    }
}

fn get_units_list(reader: &mut Reader<'_>, max: usize) -> Result<Vec<Vec<u16>>, DecodeError> {
    let count = reader.u32()? as usize;
    if count > max {
        return Err(DecodeError::OutOfRange);
    }
    let mut out = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        out.push(get_units(reader)?);
    }
    Ok(out)
}

fn put_opt_bytes(writer: &mut Writer, value: Option<&[u8]>) {
    match value {
        Some(bytes) => {
            writer.u8(1);
            writer.bytes(bytes);
        }
        None => writer.u8(0),
    }
}

fn get_opt_bytes(reader: &mut Reader<'_>) -> Result<Option<Vec<u8>>, DecodeError> {
    match reader.u8()? {
        0 => Ok(None),
        1 => reader.bytes().map(Some),
        _ => Err(DecodeError::InvalidFlag),
    }
}

fn put_opt_u64(writer: &mut Writer, value: Option<u64>) {
    match value {
        Some(v) => {
            writer.u8(1);
            writer.u64(v);
        }
        None => writer.u8(0),
    }
}

fn get_opt_u64(reader: &mut Reader<'_>) -> Result<Option<u64>, DecodeError> {
    match reader.u8()? {
        0 => Ok(None),
        1 => reader.u64().map(Some),
        _ => Err(DecodeError::InvalidFlag),
    }
}

fn put_headers(writer: &mut Writer, headers: &[(String, Vec<u8>)]) {
    writer.u32(u32::try_from(headers.len()).unwrap_or(u32::MAX));
    for (name, value) in headers {
        writer.str(name);
        writer.bytes(value);
    }
}

fn get_headers(reader: &mut Reader<'_>) -> Result<Vec<(String, Vec<u8>)>, DecodeError> {
    let count = reader.u32()? as usize;
    if count > MAX_HEADERS {
        return Err(DecodeError::OutOfRange);
    }
    let mut out = Vec::with_capacity(count.min(32));
    for _ in 0..count {
        let name = reader.string()?;
        let value = reader.bytes()?;
        out.push((name, value));
    }
    Ok(out)
}

/// An IndexedDB operation from a renderer to the broker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdbOp {
    /// Open (or create/upgrade) a database.
    Open {
        /// Database name (UTF-16).
        name: Vec<u16>,
        /// Requested version, or `None` for the current version.
        version: Option<u64>,
    },
    /// Delete a database by name.
    DeleteDatabase {
        /// Database name (UTF-16).
        name: Vec<u16>,
    },
    /// List database names and versions in this storage partition.
    ListDatabases,
    /// Close an open database connection handle.
    CloseConnection {
        /// Connection handle assigned by the broker.
        connection: u64,
    },
    /// Begin a transaction on an open connection.
    BeginTransaction {
        /// Connection handle.
        connection: u64,
        /// Object store names in scope.
        stores: Vec<Vec<u16>>,
        /// `0` = readonly, `1` = readwrite, `2` = versionchange.
        mode: u8,
        /// `0` = default, `1` = strict, `2` = relaxed.
        durability: u8,
    },
    /// Commit a transaction.
    CommitTransaction {
        /// Transaction handle.
        tx: u64,
    },
    /// Abort a transaction and roll back all writes.
    AbortTransaction {
        /// Transaction handle.
        tx: u64,
    },
    /// Create an object store inside a `versionchange` transaction.
    CreateObjectStore {
        /// Transaction handle.
        tx: u64,
        /// Store name (UTF-16).
        name: Vec<u16>,
        /// Optional key path (one element for single, multiple for array).
        key_path: Option<Vec<Vec<u16>>>,
        /// Whether an auto-incrementing key generator is enabled.
        auto_increment: bool,
    },
    /// Delete an object store inside a `versionchange` transaction.
    DeleteObjectStore {
        /// Transaction handle.
        tx: u64,
        /// Store name (UTF-16).
        name: Vec<u16>,
    },
    /// Create an index on an object store.
    CreateIndex {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
        /// Index name.
        name: Vec<u16>,
        /// Key path (single or array).
        key_path: Vec<Vec<u16>>,
        /// Unique constraint.
        unique: bool,
        /// Multi-entry flag.
        multi_entry: bool,
    },
    /// Delete an index from an object store.
    DeleteIndex {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
        /// Index name.
        name: Vec<u16>,
    },
    /// Insert or update a record (`put` / `add`).
    Put {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
        /// Optional order-preserving encoded primary key.
        key: Option<Vec<u8>>,
        /// RSCL v1 binary structured-cloned value.
        value: Vec<u8>,
        /// `true` for `add`, `false` for `put`.
        no_overwrite: bool,
    },
    /// Read a single value or primary key from a store or index.
    Get {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
        /// Optional index name.
        index: Option<Vec<u16>>,
        /// Lower bound encoded key.
        lower: Option<Vec<u8>>,
        /// Whether the lower bound is exclusive.
        lower_open: bool,
        /// Upper bound encoded key.
        upper: Option<Vec<u8>>,
        /// Whether the upper bound is exclusive.
        upper_open: bool,
        /// `true` for `getKey`, `false` for `get`.
        key_only: bool,
    },
    /// Read multiple values or keys from a store or index.
    GetAll {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
        /// Optional index name.
        index: Option<Vec<u16>>,
        /// Lower bound encoded key.
        lower: Option<Vec<u8>>,
        /// Whether the lower bound is exclusive.
        lower_open: bool,
        /// Upper bound encoded key.
        upper: Option<Vec<u8>>,
        /// Whether the upper bound is exclusive.
        upper_open: bool,
        /// Optional result count limit.
        count: Option<u32>,
        /// `true` for `getAllKeys`, `false` for `getAll`.
        keys_only: bool,
    },
    /// Count matching records in a store or index.
    Count {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
        /// Optional index name.
        index: Option<Vec<u16>>,
        /// Lower bound encoded key.
        lower: Option<Vec<u8>>,
        /// Whether the lower bound is exclusive.
        lower_open: bool,
        /// Upper bound encoded key.
        upper: Option<Vec<u8>>,
        /// Whether the upper bound is exclusive.
        upper_open: bool,
    },
    /// Delete records matching a key range.
    Delete {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
        /// Lower bound encoded key.
        lower: Option<Vec<u8>>,
        /// Whether the lower bound is exclusive.
        lower_open: bool,
        /// Upper bound encoded key.
        upper: Option<Vec<u8>>,
        /// Whether the upper bound is exclusive.
        upper_open: bool,
    },
    /// Clear all records in an object store.
    Clear {
        /// Transaction handle.
        tx: u64,
        /// Store name.
        store: Vec<u16>,
    },
}

/// The broker's answer to an [`IdbOp`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdbReply {
    /// Operation succeeded with no payload.
    Ok,
    /// Database opened.
    Opened {
        /// Connection handle.
        connection: u64,
        /// Active database version.
        version: u64,
        /// Optional `versionchange` transaction handle when an upgrade is needed.
        upgrade_tx: Option<u64>,
    },
    /// Transaction started.
    Transaction(u64),
    /// Encoded key result (or `None` when not found).
    Key(Option<Vec<u8>>),
    /// RSCL v1 encoded value (or `None` when not found).
    Value(Option<Vec<u8>>),
    /// List of encoded keys or values.
    Values(Vec<Vec<u8>>),
    /// Record count.
    Count(u64),
    /// Database `(name, version)` pairs.
    Databases(Vec<(Vec<u16>, u64)>),
    /// A DOMException error (`name` and `message`).
    Error {
        /// DOMException name (e.g. `ConstraintError`, `QuotaExceededError`).
        name: String,
        /// Human-readable message.
        message: String,
    },
}

/// A serialized HTTP response carried across the Cache API IPC boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheResponseWire {
    /// Response URL.
    pub url: String,
    /// HTTP status code.
    pub status: u16,
    /// HTTP status text.
    pub status_text: String,
    /// Header `(name, value)` pairs.
    pub headers: Vec<(String, Vec<u8>)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

/// A Cache API operation from a renderer to the broker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CacheOp {
    /// `caches.open(name)`.
    Open {
        /// Cache name.
        name: String,
    },
    /// `caches.has(name)`.
    Has {
        /// Cache name.
        name: String,
    },
    /// `caches.delete(name)`.
    Delete {
        /// Cache name.
        name: String,
    },
    /// `caches.keys()`.
    Keys,
    /// `caches.match(...)` or `cache.match(...)`.
    Match {
        /// `None` searches all caches in creation order; `Some(name)` searches one cache.
        cache_name: Option<String>,
        /// Request URL.
        url: String,
        /// Request method.
        method: String,
        /// Request headers (for `Vary` matching).
        headers: Vec<(String, Vec<u8>)>,
        /// Ignore query string.
        ignore_search: bool,
        /// Ignore HTTP method.
        ignore_method: bool,
        /// Ignore `Vary` headers.
        ignore_vary: bool,
    },
    /// `cache.matchAll(...)`.
    MatchAll {
        /// Cache name.
        cache_name: String,
        /// Optional request URL filter.
        url: Option<String>,
        /// Request method.
        method: String,
        /// Request headers.
        headers: Vec<(String, Vec<u8>)>,
        /// Ignore query string.
        ignore_search: bool,
        /// Ignore HTTP method.
        ignore_method: bool,
        /// Ignore `Vary` headers.
        ignore_vary: bool,
    },
    /// `cache.put(request, response)`.
    Put {
        /// Cache name.
        cache_name: String,
        /// Request URL.
        request_url: String,
        /// Request method.
        request_method: String,
        /// Request headers.
        request_headers: Vec<(String, Vec<u8>)>,
        /// Response payload.
        response: CacheResponseWire,
    },
    /// `cache.delete(request, options)`.
    DeleteEntry {
        /// Cache name.
        cache_name: String,
        /// Request URL.
        url: String,
        /// Request method.
        method: String,
        /// Request headers.
        headers: Vec<(String, Vec<u8>)>,
        /// Ignore query string.
        ignore_search: bool,
        /// Ignore HTTP method.
        ignore_method: bool,
        /// Ignore `Vary` headers.
        ignore_vary: bool,
    },
    /// `cache.keys(request?, options?)`.
    EntryKeys {
        /// Cache name.
        cache_name: String,
        /// Optional request URL filter.
        url: Option<String>,
        /// Request method.
        method: String,
        /// Ignore query string.
        ignore_search: bool,
        /// Ignore HTTP method.
        ignore_method: bool,
    },
}

/// The broker's answer to a [`CacheOp`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CacheReply {
    /// Operation succeeded with no payload.
    Ok,
    /// Boolean result (`has`, `delete`).
    Bool(bool),
    /// Cache name list.
    Names(Vec<String>),
    /// Single matched response.
    Response(Option<CacheResponseWire>),
    /// Multiple matched responses.
    Responses(Vec<CacheResponseWire>),
    /// Request `(url, method)` pairs from `cache.keys()`.
    RequestUrls(Vec<(String, String)>),
    /// Error reply.
    Error {
        /// Error or DOMException name.
        name: String,
        /// Error message.
        message: String,
    },
}

/// A Service Worker registration record on the wire.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceWorkerRegistrationWire {
    /// Normalized scope URL.
    pub scope_url: String,
    /// Script URL.
    pub script_url: String,
    /// `0` = classic, `1` = module.
    pub worker_type: u8,
    /// `0` = imports, `1` = all, `2` = none.
    pub update_via_cache: u8,
    /// Installing worker `(script_url, state)` if any.
    pub installing: Option<(String, u8)>,
    /// Waiting worker `(script_url, state)` if any.
    pub waiting: Option<(String, u8)>,
    /// Active worker `(script_url, state)` if any.
    pub active: Option<(String, u8)>,
}

/// A Service Worker registration operation from a renderer to the broker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServiceWorkerOp {
    /// `navigator.serviceWorker.register(scriptURL, options)`.
    Register {
        /// Resolved script URL.
        script_url: String,
        /// Optional explicit scope URL.
        scope_url: Option<String>,
        /// `0` = classic, `1` = module.
        worker_type: u8,
        /// `0` = imports, `1` = all, `2` = none.
        update_via_cache: u8,
        /// Fetched script source bytes.
        script_bytes: Vec<u8>,
        /// Optional `Service-Worker-Allowed` response header value.
        service_worker_allowed: Option<String>,
    },
    /// `navigator.serviceWorker.getRegistration(clientURL)`.
    GetRegistration {
        /// Client URL to match against scopes.
        client_url: String,
    },
    /// `navigator.serviceWorker.getRegistrations()`.
    GetRegistrations,
    /// `registration.update()`.
    Update {
        /// Scope URL of the registration.
        scope_url: String,
        /// Freshly fetched script bytes.
        script_bytes: Vec<u8>,
    },
    /// `registration.unregister()`.
    Unregister {
        /// Scope URL of the registration.
        scope_url: String,
    },
    /// Advance a worker slot's lifecycle state after install/activate completes.
    SetState {
        /// Scope URL.
        scope_url: String,
        /// `0` = installing, `1` = waiting, `2` = active.
        slot: u8,
        /// Lifecycle state enum value (`0..=5`).
        state: u8,
    },
}

/// The broker's answer to a [`ServiceWorkerOp`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServiceWorkerReply {
    /// Boolean result (`unregister`, `update` changed).
    Bool(bool),
    /// Single registration result.
    Registration(Option<ServiceWorkerRegistrationWire>),
    /// All registrations for this storage key.
    Registrations(Vec<ServiceWorkerRegistrationWire>),
    /// Error reply.
    Error {
        /// Error or DOMException name.
        name: String,
        /// Error message.
        message: String,
    },
}

/// A StorageManager quota/persistence operation from a renderer to the broker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuotaOp {
    /// `navigator.storage.estimate()`.
    Estimate,
    /// `navigator.storage.persist()`.
    Persist,
    /// `navigator.storage.persisted()`.
    Persisted,
}

/// The broker's answer to a [`QuotaOp`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuotaReply {
    /// Storage usage estimate and per-subsystem breakdown.
    Estimate {
        /// Total used bytes for this storage key.
        usage: u64,
        /// Effective quota bytes for this storage key.
        quota: u64,
        /// `localStorage` usage in bytes.
        local_storage: u64,
        /// IndexedDB usage in bytes.
        indexed_db: u64,
        /// Cache API usage in bytes.
        caches: u64,
        /// Service Worker registration usage in bytes.
        service_workers: u64,
    },
    /// Boolean result (`persist`, `persisted`).
    Bool(bool),
    /// Error reply.
    Error {
        /// Error or DOMException name.
        name: String,
        /// Error message.
        message: String,
    },
}

pub(crate) fn put_idb_op(writer: &mut Writer, op: &IdbOp) {
    match op {
        IdbOp::Open { name, version } => {
            writer.u8(0);
            put_units(writer, name);
            put_opt_u64(writer, *version);
        }
        IdbOp::DeleteDatabase { name } => {
            writer.u8(1);
            put_units(writer, name);
        }
        IdbOp::ListDatabases => writer.u8(2),
        IdbOp::CloseConnection { connection } => {
            writer.u8(3);
            writer.u64(*connection);
        }
        IdbOp::BeginTransaction {
            connection,
            stores,
            mode,
            durability,
        } => {
            writer.u8(4);
            writer.u64(*connection);
            put_units_list(writer, stores);
            writer.u8(*mode);
            writer.u8(*durability);
        }
        IdbOp::CommitTransaction { tx } => {
            writer.u8(5);
            writer.u64(*tx);
        }
        IdbOp::AbortTransaction { tx } => {
            writer.u8(6);
            writer.u64(*tx);
        }
        IdbOp::CreateObjectStore {
            tx,
            name,
            key_path,
            auto_increment,
        } => {
            writer.u8(7);
            writer.u64(*tx);
            put_units(writer, name);
            match key_path {
                Some(parts) => {
                    writer.u8(1);
                    put_units_list(writer, parts);
                }
                None => writer.u8(0),
            }
            writer.bool(*auto_increment);
        }
        IdbOp::DeleteObjectStore { tx, name } => {
            writer.u8(8);
            writer.u64(*tx);
            put_units(writer, name);
        }
        IdbOp::CreateIndex {
            tx,
            store,
            name,
            key_path,
            unique,
            multi_entry,
        } => {
            writer.u8(9);
            writer.u64(*tx);
            put_units(writer, store);
            put_units(writer, name);
            put_units_list(writer, key_path);
            writer.bool(*unique);
            writer.bool(*multi_entry);
        }
        IdbOp::DeleteIndex { tx, store, name } => {
            writer.u8(10);
            writer.u64(*tx);
            put_units(writer, store);
            put_units(writer, name);
        }
        IdbOp::Put {
            tx,
            store,
            key,
            value,
            no_overwrite,
        } => {
            writer.u8(11);
            writer.u64(*tx);
            put_units(writer, store);
            put_opt_bytes(writer, key.as_deref());
            writer.bytes(value);
            writer.bool(*no_overwrite);
        }
        IdbOp::Get {
            tx,
            store,
            index,
            lower,
            lower_open,
            upper,
            upper_open,
            key_only,
        } => {
            writer.u8(12);
            writer.u64(*tx);
            put_units(writer, store);
            match index {
                Some(name) => {
                    writer.u8(1);
                    put_units(writer, name);
                }
                None => writer.u8(0),
            }
            put_opt_bytes(writer, lower.as_deref());
            writer.bool(*lower_open);
            put_opt_bytes(writer, upper.as_deref());
            writer.bool(*upper_open);
            writer.bool(*key_only);
        }
        IdbOp::GetAll {
            tx,
            store,
            index,
            lower,
            lower_open,
            upper,
            upper_open,
            count,
            keys_only,
        } => {
            writer.u8(13);
            writer.u64(*tx);
            put_units(writer, store);
            match index {
                Some(name) => {
                    writer.u8(1);
                    put_units(writer, name);
                }
                None => writer.u8(0),
            }
            put_opt_bytes(writer, lower.as_deref());
            writer.bool(*lower_open);
            put_opt_bytes(writer, upper.as_deref());
            writer.bool(*upper_open);
            match count {
                Some(n) => {
                    writer.u8(1);
                    writer.u32(*n);
                }
                None => writer.u8(0),
            }
            writer.bool(*keys_only);
        }
        IdbOp::Count {
            tx,
            store,
            index,
            lower,
            lower_open,
            upper,
            upper_open,
        } => {
            writer.u8(14);
            writer.u64(*tx);
            put_units(writer, store);
            match index {
                Some(name) => {
                    writer.u8(1);
                    put_units(writer, name);
                }
                None => writer.u8(0),
            }
            put_opt_bytes(writer, lower.as_deref());
            writer.bool(*lower_open);
            put_opt_bytes(writer, upper.as_deref());
            writer.bool(*upper_open);
        }
        IdbOp::Delete {
            tx,
            store,
            lower,
            lower_open,
            upper,
            upper_open,
        } => {
            writer.u8(15);
            writer.u64(*tx);
            put_units(writer, store);
            put_opt_bytes(writer, lower.as_deref());
            writer.bool(*lower_open);
            put_opt_bytes(writer, upper.as_deref());
            writer.bool(*upper_open);
        }
        IdbOp::Clear { tx, store } => {
            writer.u8(16);
            writer.u64(*tx);
            put_units(writer, store);
        }
    }
}

pub(crate) fn get_idb_op(reader: &mut Reader<'_>) -> Result<IdbOp, DecodeError> {
    Ok(match reader.u8()? {
        0 => IdbOp::Open {
            name: get_units(reader)?,
            version: get_opt_u64(reader)?,
        },
        1 => IdbOp::DeleteDatabase {
            name: get_units(reader)?,
        },
        2 => IdbOp::ListDatabases,
        3 => IdbOp::CloseConnection {
            connection: reader.u64()?,
        },
        4 => IdbOp::BeginTransaction {
            connection: reader.u64()?,
            stores: get_units_list(reader, MAX_IDB_NAMES)?,
            mode: reader.u8()?,
            durability: reader.u8()?,
        },
        5 => IdbOp::CommitTransaction { tx: reader.u64()? },
        6 => IdbOp::AbortTransaction { tx: reader.u64()? },
        7 => IdbOp::CreateObjectStore {
            tx: reader.u64()?,
            name: get_units(reader)?,
            key_path: match reader.u8()? {
                0 => None,
                1 => Some(get_units_list(reader, MAX_KEY_PATH_PARTS)?),
                _ => return Err(DecodeError::InvalidFlag),
            },
            auto_increment: reader.bool()?,
        },
        8 => IdbOp::DeleteObjectStore {
            tx: reader.u64()?,
            name: get_units(reader)?,
        },
        9 => IdbOp::CreateIndex {
            tx: reader.u64()?,
            store: get_units(reader)?,
            name: get_units(reader)?,
            key_path: get_units_list(reader, MAX_KEY_PATH_PARTS)?,
            unique: reader.bool()?,
            multi_entry: reader.bool()?,
        },
        10 => IdbOp::DeleteIndex {
            tx: reader.u64()?,
            store: get_units(reader)?,
            name: get_units(reader)?,
        },
        11 => IdbOp::Put {
            tx: reader.u64()?,
            store: get_units(reader)?,
            key: get_opt_bytes(reader)?,
            value: reader.bytes()?,
            no_overwrite: reader.bool()?,
        },
        12 => IdbOp::Get {
            tx: reader.u64()?,
            store: get_units(reader)?,
            index: match reader.u8()? {
                0 => None,
                1 => Some(get_units(reader)?),
                _ => return Err(DecodeError::InvalidFlag),
            },
            lower: get_opt_bytes(reader)?,
            lower_open: reader.bool()?,
            upper: get_opt_bytes(reader)?,
            upper_open: reader.bool()?,
            key_only: reader.bool()?,
        },
        13 => IdbOp::GetAll {
            tx: reader.u64()?,
            store: get_units(reader)?,
            index: match reader.u8()? {
                0 => None,
                1 => Some(get_units(reader)?),
                _ => return Err(DecodeError::InvalidFlag),
            },
            lower: get_opt_bytes(reader)?,
            lower_open: reader.bool()?,
            upper: get_opt_bytes(reader)?,
            upper_open: reader.bool()?,
            count: match reader.u8()? {
                0 => None,
                1 => Some(reader.u32()?),
                _ => return Err(DecodeError::InvalidFlag),
            },
            keys_only: reader.bool()?,
        },
        14 => IdbOp::Count {
            tx: reader.u64()?,
            store: get_units(reader)?,
            index: match reader.u8()? {
                0 => None,
                1 => Some(get_units(reader)?),
                _ => return Err(DecodeError::InvalidFlag),
            },
            lower: get_opt_bytes(reader)?,
            lower_open: reader.bool()?,
            upper: get_opt_bytes(reader)?,
            upper_open: reader.bool()?,
        },
        15 => IdbOp::Delete {
            tx: reader.u64()?,
            store: get_units(reader)?,
            lower: get_opt_bytes(reader)?,
            lower_open: reader.bool()?,
            upper: get_opt_bytes(reader)?,
            upper_open: reader.bool()?,
        },
        16 => IdbOp::Clear {
            tx: reader.u64()?,
            store: get_units(reader)?,
        },
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}

pub(crate) fn put_idb_reply(writer: &mut Writer, reply: &IdbReply) {
    match reply {
        IdbReply::Ok => writer.u8(0),
        IdbReply::Opened {
            connection,
            version,
            upgrade_tx,
        } => {
            writer.u8(1);
            writer.u64(*connection);
            writer.u64(*version);
            put_opt_u64(writer, *upgrade_tx);
        }
        IdbReply::Transaction(tx) => {
            writer.u8(2);
            writer.u64(*tx);
        }
        IdbReply::Key(key) => {
            writer.u8(3);
            put_opt_bytes(writer, key.as_deref());
        }
        IdbReply::Value(value) => {
            writer.u8(4);
            put_opt_bytes(writer, value.as_deref());
        }
        IdbReply::Values(values) => {
            writer.u8(5);
            writer.u32(u32::try_from(values.len()).unwrap_or(u32::MAX));
            for value in values {
                writer.bytes(value);
            }
        }
        IdbReply::Count(count) => {
            writer.u8(6);
            writer.u64(*count);
        }
        IdbReply::Databases(dbs) => {
            writer.u8(7);
            writer.u32(u32::try_from(dbs.len()).unwrap_or(u32::MAX));
            for (name, version) in dbs {
                put_units(writer, name);
                writer.u64(*version);
            }
        }
        IdbReply::Error { name, message } => {
            writer.u8(8);
            writer.str(name);
            writer.str(message);
        }
    }
}

pub(crate) fn get_idb_reply(reader: &mut Reader<'_>) -> Result<IdbReply, DecodeError> {
    Ok(match reader.u8()? {
        0 => IdbReply::Ok,
        1 => IdbReply::Opened {
            connection: reader.u64()?,
            version: reader.u64()?,
            upgrade_tx: get_opt_u64(reader)?,
        },
        2 => IdbReply::Transaction(reader.u64()?),
        3 => IdbReply::Key(get_opt_bytes(reader)?),
        4 => IdbReply::Value(get_opt_bytes(reader)?),
        5 => {
            let count = reader.u32()? as usize;
            if count > MAX_IDB_RESULTS {
                return Err(DecodeError::OutOfRange);
            }
            let mut out = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                out.push(reader.bytes()?);
            }
            IdbReply::Values(out)
        }
        6 => IdbReply::Count(reader.u64()?),
        7 => {
            let count = reader.u32()? as usize;
            if count > MAX_IDB_NAMES {
                return Err(DecodeError::OutOfRange);
            }
            let mut out = Vec::with_capacity(count.min(32));
            for _ in 0..count {
                let name = get_units(reader)?;
                let version = reader.u64()?;
                out.push((name, version));
            }
            IdbReply::Databases(out)
        }
        8 => IdbReply::Error {
            name: reader.string()?,
            message: reader.string()?,
        },
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}

fn put_cache_response(writer: &mut Writer, response: &CacheResponseWire) {
    writer.str(&response.url);
    writer.u16(response.status);
    writer.str(&response.status_text);
    put_headers(writer, &response.headers);
    writer.bytes(&response.body);
}

fn get_cache_response(reader: &mut Reader<'_>) -> Result<CacheResponseWire, DecodeError> {
    Ok(CacheResponseWire {
        url: reader.string()?,
        status: reader.u16()?,
        status_text: reader.string()?,
        headers: get_headers(reader)?,
        body: reader.bytes()?,
    })
}

pub(crate) fn put_cache_op(writer: &mut Writer, op: &CacheOp) {
    match op {
        CacheOp::Open { name } => {
            writer.u8(0);
            writer.str(name);
        }
        CacheOp::Has { name } => {
            writer.u8(1);
            writer.str(name);
        }
        CacheOp::Delete { name } => {
            writer.u8(2);
            writer.str(name);
        }
        CacheOp::Keys => writer.u8(3),
        CacheOp::Match {
            cache_name,
            url,
            method,
            headers,
            ignore_search,
            ignore_method,
            ignore_vary,
        } => {
            writer.u8(4);
            writer.opt_str(cache_name.as_deref());
            writer.str(url);
            writer.str(method);
            put_headers(writer, headers);
            writer.bool(*ignore_search);
            writer.bool(*ignore_method);
            writer.bool(*ignore_vary);
        }
        CacheOp::MatchAll {
            cache_name,
            url,
            method,
            headers,
            ignore_search,
            ignore_method,
            ignore_vary,
        } => {
            writer.u8(5);
            writer.str(cache_name);
            writer.opt_str(url.as_deref());
            writer.str(method);
            put_headers(writer, headers);
            writer.bool(*ignore_search);
            writer.bool(*ignore_method);
            writer.bool(*ignore_vary);
        }
        CacheOp::Put {
            cache_name,
            request_url,
            request_method,
            request_headers,
            response,
        } => {
            writer.u8(6);
            writer.str(cache_name);
            writer.str(request_url);
            writer.str(request_method);
            put_headers(writer, request_headers);
            put_cache_response(writer, response);
        }
        CacheOp::DeleteEntry {
            cache_name,
            url,
            method,
            headers,
            ignore_search,
            ignore_method,
            ignore_vary,
        } => {
            writer.u8(7);
            writer.str(cache_name);
            writer.str(url);
            writer.str(method);
            put_headers(writer, headers);
            writer.bool(*ignore_search);
            writer.bool(*ignore_method);
            writer.bool(*ignore_vary);
        }
        CacheOp::EntryKeys {
            cache_name,
            url,
            method,
            ignore_search,
            ignore_method,
        } => {
            writer.u8(8);
            writer.str(cache_name);
            writer.opt_str(url.as_deref());
            writer.str(method);
            writer.bool(*ignore_search);
            writer.bool(*ignore_method);
        }
    }
}

pub(crate) fn get_cache_op(reader: &mut Reader<'_>) -> Result<CacheOp, DecodeError> {
    Ok(match reader.u8()? {
        0 => CacheOp::Open {
            name: reader.string()?,
        },
        1 => CacheOp::Has {
            name: reader.string()?,
        },
        2 => CacheOp::Delete {
            name: reader.string()?,
        },
        3 => CacheOp::Keys,
        4 => CacheOp::Match {
            cache_name: reader.opt_string()?,
            url: reader.string()?,
            method: reader.string()?,
            headers: get_headers(reader)?,
            ignore_search: reader.bool()?,
            ignore_method: reader.bool()?,
            ignore_vary: reader.bool()?,
        },
        5 => CacheOp::MatchAll {
            cache_name: reader.string()?,
            url: reader.opt_string()?,
            method: reader.string()?,
            headers: get_headers(reader)?,
            ignore_search: reader.bool()?,
            ignore_method: reader.bool()?,
            ignore_vary: reader.bool()?,
        },
        6 => CacheOp::Put {
            cache_name: reader.string()?,
            request_url: reader.string()?,
            request_method: reader.string()?,
            request_headers: get_headers(reader)?,
            response: get_cache_response(reader)?,
        },
        7 => CacheOp::DeleteEntry {
            cache_name: reader.string()?,
            url: reader.string()?,
            method: reader.string()?,
            headers: get_headers(reader)?,
            ignore_search: reader.bool()?,
            ignore_method: reader.bool()?,
            ignore_vary: reader.bool()?,
        },
        8 => CacheOp::EntryKeys {
            cache_name: reader.string()?,
            url: reader.opt_string()?,
            method: reader.string()?,
            ignore_search: reader.bool()?,
            ignore_method: reader.bool()?,
        },
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}

pub(crate) fn put_cache_reply(writer: &mut Writer, reply: &CacheReply) {
    match reply {
        CacheReply::Ok => writer.u8(0),
        CacheReply::Bool(value) => {
            writer.u8(1);
            writer.bool(*value);
        }
        CacheReply::Names(names) => {
            writer.u8(2);
            writer.strs(names);
        }
        CacheReply::Response(response) => {
            writer.u8(3);
            match response {
                Some(resp) => {
                    writer.u8(1);
                    put_cache_response(writer, resp);
                }
                None => writer.u8(0),
            }
        }
        CacheReply::Responses(responses) => {
            writer.u8(4);
            writer.u32(u32::try_from(responses.len()).unwrap_or(u32::MAX));
            for resp in responses {
                put_cache_response(writer, resp);
            }
        }
        CacheReply::RequestUrls(pairs) => {
            writer.u8(5);
            writer.u32(u32::try_from(pairs.len()).unwrap_or(u32::MAX));
            for (url, method) in pairs {
                writer.str(url);
                writer.str(method);
            }
        }
        CacheReply::Error { name, message } => {
            writer.u8(6);
            writer.str(name);
            writer.str(message);
        }
    }
}

pub(crate) fn get_cache_reply(reader: &mut Reader<'_>) -> Result<CacheReply, DecodeError> {
    Ok(match reader.u8()? {
        0 => CacheReply::Ok,
        1 => CacheReply::Bool(reader.bool()?),
        2 => CacheReply::Names(reader.strings(MAX_CACHE_RESULTS)?),
        3 => CacheReply::Response(match reader.u8()? {
            0 => None,
            1 => Some(get_cache_response(reader)?),
            _ => return Err(DecodeError::InvalidFlag),
        }),
        4 => {
            let count = reader.u32()? as usize;
            if count > MAX_CACHE_RESULTS {
                return Err(DecodeError::OutOfRange);
            }
            let mut out = Vec::with_capacity(count.min(32));
            for _ in 0..count {
                out.push(get_cache_response(reader)?);
            }
            CacheReply::Responses(out)
        }
        5 => {
            let count = reader.u32()? as usize;
            if count > MAX_CACHE_RESULTS {
                return Err(DecodeError::OutOfRange);
            }
            let mut out = Vec::with_capacity(count.min(32));
            for _ in 0..count {
                let url = reader.string()?;
                let method = reader.string()?;
                out.push((url, method));
            }
            CacheReply::RequestUrls(out)
        }
        6 => CacheReply::Error {
            name: reader.string()?,
            message: reader.string()?,
        },
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}

fn put_sw_slot(writer: &mut Writer, slot: Option<&(String, u8)>) {
    match slot {
        Some((url, state)) => {
            writer.u8(1);
            writer.str(url);
            writer.u8(*state);
        }
        None => writer.u8(0),
    }
}

fn get_sw_slot(reader: &mut Reader<'_>) -> Result<Option<(String, u8)>, DecodeError> {
    match reader.u8()? {
        0 => Ok(None),
        1 => Ok(Some((reader.string()?, reader.u8()?))),
        _ => Err(DecodeError::InvalidFlag),
    }
}

fn put_sw_reg(writer: &mut Writer, reg: &ServiceWorkerRegistrationWire) {
    writer.str(&reg.scope_url);
    writer.str(&reg.script_url);
    writer.u8(reg.worker_type);
    writer.u8(reg.update_via_cache);
    put_sw_slot(writer, reg.installing.as_ref());
    put_sw_slot(writer, reg.waiting.as_ref());
    put_sw_slot(writer, reg.active.as_ref());
}

fn get_sw_reg(reader: &mut Reader<'_>) -> Result<ServiceWorkerRegistrationWire, DecodeError> {
    Ok(ServiceWorkerRegistrationWire {
        scope_url: reader.string()?,
        script_url: reader.string()?,
        worker_type: reader.u8()?,
        update_via_cache: reader.u8()?,
        installing: get_sw_slot(reader)?,
        waiting: get_sw_slot(reader)?,
        active: get_sw_slot(reader)?,
    })
}

pub(crate) fn put_sw_op(writer: &mut Writer, op: &ServiceWorkerOp) {
    match op {
        ServiceWorkerOp::Register {
            script_url,
            scope_url,
            worker_type,
            update_via_cache,
            script_bytes,
            service_worker_allowed,
        } => {
            writer.u8(0);
            writer.str(script_url);
            writer.opt_str(scope_url.as_deref());
            writer.u8(*worker_type);
            writer.u8(*update_via_cache);
            writer.bytes(script_bytes);
            writer.opt_str(service_worker_allowed.as_deref());
        }
        ServiceWorkerOp::GetRegistration { client_url } => {
            writer.u8(1);
            writer.str(client_url);
        }
        ServiceWorkerOp::GetRegistrations => writer.u8(2),
        ServiceWorkerOp::Update {
            scope_url,
            script_bytes,
        } => {
            writer.u8(3);
            writer.str(scope_url);
            writer.bytes(script_bytes);
        }
        ServiceWorkerOp::Unregister { scope_url } => {
            writer.u8(4);
            writer.str(scope_url);
        }
        ServiceWorkerOp::SetState {
            scope_url,
            slot,
            state,
        } => {
            writer.u8(5);
            writer.str(scope_url);
            writer.u8(*slot);
            writer.u8(*state);
        }
    }
}

pub(crate) fn get_sw_op(reader: &mut Reader<'_>) -> Result<ServiceWorkerOp, DecodeError> {
    Ok(match reader.u8()? {
        0 => ServiceWorkerOp::Register {
            script_url: reader.string()?,
            scope_url: reader.opt_string()?,
            worker_type: reader.u8()?,
            update_via_cache: reader.u8()?,
            script_bytes: reader.bytes()?,
            service_worker_allowed: reader.opt_string()?,
        },
        1 => ServiceWorkerOp::GetRegistration {
            client_url: reader.string()?,
        },
        2 => ServiceWorkerOp::GetRegistrations,
        3 => ServiceWorkerOp::Update {
            scope_url: reader.string()?,
            script_bytes: reader.bytes()?,
        },
        4 => ServiceWorkerOp::Unregister {
            scope_url: reader.string()?,
        },
        5 => ServiceWorkerOp::SetState {
            scope_url: reader.string()?,
            slot: reader.u8()?,
            state: reader.u8()?,
        },
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}

pub(crate) fn put_sw_reply(writer: &mut Writer, reply: &ServiceWorkerReply) {
    match reply {
        ServiceWorkerReply::Bool(v) => {
            writer.u8(0);
            writer.bool(*v);
        }
        ServiceWorkerReply::Registration(reg) => {
            writer.u8(1);
            match reg {
                Some(r) => {
                    writer.u8(1);
                    put_sw_reg(writer, r);
                }
                None => writer.u8(0),
            }
        }
        ServiceWorkerReply::Registrations(regs) => {
            writer.u8(2);
            writer.u32(u32::try_from(regs.len()).unwrap_or(u32::MAX));
            for reg in regs {
                put_sw_reg(writer, reg);
            }
        }
        ServiceWorkerReply::Error { name, message } => {
            writer.u8(3);
            writer.str(name);
            writer.str(message);
        }
    }
}

pub(crate) fn get_sw_reply(reader: &mut Reader<'_>) -> Result<ServiceWorkerReply, DecodeError> {
    Ok(match reader.u8()? {
        0 => ServiceWorkerReply::Bool(reader.bool()?),
        1 => ServiceWorkerReply::Registration(match reader.u8()? {
            0 => None,
            1 => Some(get_sw_reg(reader)?),
            _ => return Err(DecodeError::InvalidFlag),
        }),
        2 => {
            let count = reader.u32()? as usize;
            if count > MAX_SW_REGISTRATIONS {
                return Err(DecodeError::OutOfRange);
            }
            let mut out = Vec::with_capacity(count.min(32));
            for _ in 0..count {
                out.push(get_sw_reg(reader)?);
            }
            ServiceWorkerReply::Registrations(out)
        }
        3 => ServiceWorkerReply::Error {
            name: reader.string()?,
            message: reader.string()?,
        },
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}

pub(crate) fn put_quota_op(writer: &mut Writer, op: QuotaOp) {
    writer.u8(match op {
        QuotaOp::Estimate => 0,
        QuotaOp::Persist => 1,
        QuotaOp::Persisted => 2,
    });
}

pub(crate) fn get_quota_op(reader: &mut Reader<'_>) -> Result<QuotaOp, DecodeError> {
    Ok(match reader.u8()? {
        0 => QuotaOp::Estimate,
        1 => QuotaOp::Persist,
        2 => QuotaOp::Persisted,
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}

pub(crate) fn put_quota_reply(writer: &mut Writer, reply: &QuotaReply) {
    match reply {
        QuotaReply::Estimate {
            usage,
            quota,
            local_storage,
            indexed_db,
            caches,
            service_workers,
        } => {
            writer.u8(0);
            writer.u64(*usage);
            writer.u64(*quota);
            writer.u64(*local_storage);
            writer.u64(*indexed_db);
            writer.u64(*caches);
            writer.u64(*service_workers);
        }
        QuotaReply::Bool(v) => {
            writer.u8(1);
            writer.bool(*v);
        }
        QuotaReply::Error { name, message } => {
            writer.u8(2);
            writer.str(name);
            writer.str(message);
        }
    }
}

pub(crate) fn get_quota_reply(reader: &mut Reader<'_>) -> Result<QuotaReply, DecodeError> {
    Ok(match reader.u8()? {
        0 => QuotaReply::Estimate {
            usage: reader.u64()?,
            quota: reader.u64()?,
            local_storage: reader.u64()?,
            indexed_db: reader.u64()?,
            caches: reader.u64()?,
            service_workers: reader.u64()?,
        },
        1 => QuotaReply::Bool(reader.bool()?),
        2 => QuotaReply::Error {
            name: reader.string()?,
            message: reader.string()?,
        },
        tag => return Err(DecodeError::UnknownTag(u16::from(tag))),
    })
}
