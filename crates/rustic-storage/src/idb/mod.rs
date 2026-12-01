//! IndexedDB 3.0 persistence, transaction, and crash-recovery engine.

mod error;
mod key;
mod keypath;
mod schema;
mod tx;
mod wal;

pub use error::IdbError;
pub use key::{IdbKey, IdbKeyRange, MAX_KEY_DEPTH, decode_key, encode_key};
pub use keypath::{
    IdbValue, KeyPath, MAX_KEY_GENERATOR, check_key_could_be_injected, convert_value_to_key,
    evaluate_key_path, extract_index_keys, inject_key_into_value, is_valid_single_key_path,
    next_generated_key, parse_key_path_segments, update_key_generator,
};
pub use schema::{
    DatabaseSchema, IndexOptions, IndexSchema, ObjectStoreOptions, ObjectStoreSchema,
};
pub use tx::{
    ConnectionId, CursorDirection, CursorId, CursorRecord, DeleteDatabaseResult, IdbEngine,
    LifecycleEvent, OpenDatabaseResult, PendingRequestId, QuotaBudget, TransactionDurability,
    TransactionId, TransactionMode, TransactionOptions,
};
pub use wal::{DEFAULT_WAL_CHECKPOINT_BYTES, DEFAULT_WAL_CHECKPOINT_COMMITS};
