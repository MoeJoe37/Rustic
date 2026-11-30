//! IndexedDB 3.0 database, object store, and index schema types and codecs.

use std::collections::BTreeMap;

use crate::file::{FileError, Reader, put_bool, put_u8, put_u32, put_u64, put_utf16};

use super::keypath::KeyPath;

/// Options for creating an object store (`IDBObjectStoreParameters`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObjectStoreOptions {
    /// Optional in-line key path.
    pub key_path: Option<KeyPath>,
    /// Whether the store maintains a key generator.
    pub auto_increment: bool,
}

/// Options for creating an index (`IDBIndexParameters`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IndexOptions {
    /// Whether duplicate index keys across distinct records are rejected.
    pub unique: bool,
    /// Whether array index-key values generate one index entry per element.
    pub multi_entry: bool,
}

/// Metadata for one index on an object store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexSchema {
    /// Stable numeric identifier unique within its object store.
    pub id: u64,
    /// Index name (UTF-16 code units).
    pub name: Vec<u16>,
    /// Key path evaluated on stored values.
    pub key_path: KeyPath,
    /// Enforce unique index keys.
    pub unique: bool,
    /// Expand array index keys into multiple entries.
    pub multi_entry: bool,
}

/// Metadata for one object store in a database.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjectStoreSchema {
    /// Stable numeric identifier unique within its database.
    pub id: u64,
    /// Object store name (UTF-16 code units).
    pub name: Vec<u16>,
    /// Optional in-line key path.
    pub key_path: Option<KeyPath>,
    /// Whether this store has an active key generator.
    pub auto_increment: bool,
    /// Current key generator value (starts at 1; overflows past `2^53`).
    pub key_generator: u64,
    /// Next numeric identifier to assign to a newly created index.
    pub next_index_id: u64,
    /// Indexes keyed by their UTF-16 name.
    pub indexes: BTreeMap<Vec<u16>, IndexSchema>,
}

/// Metadata for one IndexedDB database.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatabaseSchema {
    /// Database name (UTF-16 code units).
    pub name: Vec<u16>,
    /// Current committed schema version (`0` only transiently before first upgrade commits).
    pub version: u64,
    /// Next numeric identifier to assign to a newly created object store.
    pub next_store_id: u64,
    /// Object stores keyed by their UTF-16 name.
    pub stores: BTreeMap<Vec<u16>, ObjectStoreSchema>,
}

impl DatabaseSchema {
    /// Create a brand-new empty schema with the given name and version.
    pub(crate) fn new(name: Vec<u16>, version: u64) -> Self {
        Self {
            name,
            version,
            next_store_id: 1,
            stores: BTreeMap::new(),
        }
    }
}

pub(crate) fn encode_key_path(out: &mut Vec<u8>, key_path: &KeyPath) {
    match key_path {
        KeyPath::Single(units) => {
            put_u8(out, 1);
            put_utf16(out, units);
        }
        KeyPath::Array(paths) => {
            put_u8(out, 2);
            put_u32(out, paths.len());
            for path in paths {
                put_utf16(out, path);
            }
        }
    }
}

pub(crate) fn decode_key_path(reader: &mut Reader<'_>) -> Result<KeyPath, FileError> {
    match reader.u8()? {
        1 => KeyPath::single(reader.utf16()?).map_err(|_| FileError::Corrupt),
        2 => {
            let count = reader.count(4)?;
            let mut paths = Vec::with_capacity(count);
            for _ in 0..count {
                paths.push(reader.utf16()?);
            }
            KeyPath::array(paths).map_err(|_| FileError::Corrupt)
        }
        _ => Err(FileError::Corrupt),
    }
}

pub(crate) fn encode_index_schema(out: &mut Vec<u8>, index: &IndexSchema) {
    put_u64(out, index.id);
    put_utf16(out, &index.name);
    encode_key_path(out, &index.key_path);
    put_bool(out, index.unique);
    put_bool(out, index.multi_entry);
}

pub(crate) fn decode_index_schema(reader: &mut Reader<'_>) -> Result<IndexSchema, FileError> {
    let id = reader.u64()?;
    let name = reader.utf16()?;
    let key_path = decode_key_path(reader)?;
    let unique = reader.bool()?;
    let multi_entry = reader.bool()?;
    if multi_entry && key_path.is_array() {
        return Err(FileError::Corrupt);
    }
    Ok(IndexSchema {
        id,
        name,
        key_path,
        unique,
        multi_entry,
    })
}

pub(crate) fn encode_store_schema(out: &mut Vec<u8>, store: &ObjectStoreSchema) {
    put_u64(out, store.id);
    put_utf16(out, &store.name);
    match &store.key_path {
        None => put_u8(out, 0),
        Some(kp) => encode_key_path(out, kp),
    }
    put_bool(out, store.auto_increment);
    put_u64(out, store.key_generator);
    put_u64(out, store.next_index_id);
    put_u32(out, store.indexes.len());
    for index in store.indexes.values() {
        encode_index_schema(out, index);
    }
}

pub(crate) fn decode_store_schema(reader: &mut Reader<'_>) -> Result<ObjectStoreSchema, FileError> {
    let id = reader.u64()?;
    let name = reader.utf16()?;
    let key_path = match reader.u8()? {
        0 => None,
        1 => Some(KeyPath::single(reader.utf16()?).map_err(|_| FileError::Corrupt)?),
        2 => {
            let count = reader.count(4)?;
            let mut paths = Vec::with_capacity(count);
            for _ in 0..count {
                paths.push(reader.utf16()?);
            }
            Some(KeyPath::array(paths).map_err(|_| FileError::Corrupt)?)
        }
        _ => return Err(FileError::Corrupt),
    };
    let auto_increment = reader.bool()?;
    if auto_increment {
        if let Some(kp) = &key_path {
            if kp.is_empty_single() || kp.is_array() {
                return Err(FileError::Corrupt);
            }
        }
    }
    let key_generator = reader.u64()?;
    let next_index_id = reader.u64()?;
    let index_count = reader.count(15)?;
    let mut indexes = BTreeMap::new();
    for _ in 0..index_count {
        let index = decode_index_schema(reader)?;
        if indexes.insert(index.name.clone(), index).is_some() {
            return Err(FileError::Corrupt);
        }
    }
    Ok(ObjectStoreSchema {
        id,
        name,
        key_path,
        auto_increment,
        key_generator,
        next_index_id,
        indexes,
    })
}

pub(crate) fn encode_database_schema(out: &mut Vec<u8>, schema: &DatabaseSchema) {
    put_utf16(out, &schema.name);
    put_u64(out, schema.version);
    put_u64(out, schema.next_store_id);
    put_u32(out, schema.stores.len());
    for store in schema.stores.values() {
        encode_store_schema(out, store);
    }
}

pub(crate) fn decode_database_schema(reader: &mut Reader<'_>) -> Result<DatabaseSchema, FileError> {
    let name = reader.utf16()?;
    let version = reader.u64()?;
    let next_store_id = reader.u64()?;
    let store_count = reader.count(24)?;
    let mut stores = BTreeMap::new();
    for _ in 0..store_count {
        let store = decode_store_schema(reader)?;
        if stores.insert(store.name.clone(), store).is_some() {
            return Err(FileError::Corrupt);
        }
    }
    Ok(DatabaseSchema {
        name,
        version,
        next_store_id,
        stores,
    })
}
