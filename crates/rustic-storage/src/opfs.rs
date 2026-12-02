//! Origin-Private File System (OPFS) and Storage Buckets (`storage.filesystem`).
//!
//! Implements the WHATWG File System Standard storage model and the WICG
//! Storage Buckets API in bounded, safe Rust:
//! - Partitioned by [`StorageKey`] (origin + top-level site) and optional
//!   named storage bucket.
//! - Hierarchical directories and files with non-recursive, bounded traversals
//!   and strict entry-name validation (no path traversal, control characters,
//!   path separators, or `.` / `..`).
//! - [`FileSystemWritableFileStream`] backed by an atomic staging buffer so
//!   aborted or quota-exceeded writes preserve the original committed file.
//! - [`FileSystemSyncAccessHandle`] enforcing an exclusive per-file lock and
//!   checked random-access read/write/truncate operations.
//! - [`StorageBucketManager`] providing isolated per-bucket filesystems,
//!   durability/persistence metadata, per-bucket quotas, and expiration.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::StorageKey;

/// Maximum UTF-8 length of a Storage Bucket name (WICG Storage Buckets §4).
pub const MAX_BUCKET_NAME_BYTES: usize = 64;

/// Explicit resource bounds for an [`OpfsStore`] and its [`StorageBucketManager`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpfsLimits {
    /// Maximum directory nesting depth (root directory is depth `0`).
    pub max_depth: usize,
    /// Maximum total entries (directories + files, excluding root) per origin or bucket.
    pub max_entries_per_origin: usize,
    /// Maximum size in bytes of a single file.
    pub max_bytes_per_file: u64,
    /// Maximum total bytes across all files in a single origin or bucket.
    pub max_bytes_per_origin: u64,
    /// Maximum UTF-8 byte length of a single file or directory name.
    pub max_name_bytes: usize,
    /// Maximum number of named storage buckets per origin.
    pub max_buckets_per_origin: usize,
    /// Maximum number of concurrently open writable streams per origin or bucket.
    pub max_open_writables: usize,
}

impl Default for OpfsLimits {
    fn default() -> Self {
        Self {
            max_depth: 64,
            max_entries_per_origin: 4096,
            max_bytes_per_file: 16 * 1024 * 1024,
            max_bytes_per_origin: 64 * 1024 * 1024,
            max_name_bytes: 255,
            max_buckets_per_origin: 64,
            max_open_writables: 64,
        }
    }
}

/// Errors produced by OPFS and Storage Buckets operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OpfsError {
    /// Entry or bucket name violates validation rules (empty, `.`, `..`,
    /// separators, NUL, control characters, or too long).
    InvalidName(String),
    /// The requested file, directory, or bucket does not exist.
    NotFound(String),
    /// Entry exists with a different kind (file vs. directory).
    TypeMismatch(String),
    /// Operation is disallowed for the target's state (e.g. removing a
    /// non-empty directory without `recursive: true`).
    InvalidModification(String),
    /// Exclusive lock conflict (e.g. opening a sync access handle while
    /// another sync handle or writable stream is active, or removing a locked file).
    NoModificationAllowed(String),
    /// Stream or sync handle is already closed/aborted, or offset/size is invalid.
    InvalidState(String),
    /// File size, origin/bucket byte quota, entry count, depth, or bucket limit exceeded.
    QuotaExceeded,
    /// Operation rejected for security or origin-isolation reasons.
    SecurityError(String),
}

impl fmt::Display for OpfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(msg) => write!(f, "invalid name: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::TypeMismatch(msg) => write!(f, "type mismatch: {msg}"),
            Self::InvalidModification(msg) => write!(f, "invalid modification: {msg}"),
            Self::NoModificationAllowed(msg) => write!(f, "no modification allowed: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid state: {msg}"),
            Self::QuotaExceeded => f.write_str("storage quota exceeded"),
            Self::SecurityError(msg) => write!(f, "security error: {msg}"),
        }
    }
}

impl std::error::Error for OpfsError {}

/// Validate a single OPFS file or directory entry name.
///
/// Rejects empty names, `.`, `..`, `/`, `\`, NUL (`\0`), any Unicode control
/// character, and names exceeding `max_name_bytes`.
pub fn validate_entry_name(name: &str, max_name_bytes: usize) -> Result<(), OpfsError> {
    if name.is_empty() {
        return Err(OpfsError::InvalidName("entry name cannot be empty".into()));
    }
    if name == "." || name == ".." {
        return Err(OpfsError::InvalidName(
            "entry name cannot be '.' or '..'".into(),
        ));
    }
    if name.len() > max_name_bytes {
        return Err(OpfsError::InvalidName(
            "entry name exceeds maximum length".into(),
        ));
    }
    for ch in name.chars() {
        if ch == '/' || ch == '\\' || ch == '\0' || ch.is_control() {
            return Err(OpfsError::InvalidName(
                "entry name contains forbidden separator or control character".into(),
            ));
        }
    }
    Ok(())
}

/// Validate a Storage Bucket name (`[a-z0-9_-]`, 1..=64 bytes).
pub fn validate_bucket_name(name: &str) -> Result<(), OpfsError> {
    if name.is_empty() || name.len() > MAX_BUCKET_NAME_BYTES {
        return Err(OpfsError::InvalidName(
            "bucket name must be between 1 and 64 ASCII characters".into(),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(OpfsError::InvalidName(
            "bucket name may only contain lowercase ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    Ok(())
}

/// Whether a handle refers to a file or directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileSystemHandleKind {
    /// A regular byte file.
    File,
    /// A directory containing child entries.
    Directory,
}

/// Unique entry identifier within a single origin/bucket filesystem.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EntryId(u64);

const ROOT_ENTRY_ID: EntryId = EntryId(0);

/// Handle to a directory in an [`OpfsStore`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileSystemDirectoryHandle {
    key: StorageKey,
    bucket: Option<String>,
    id: EntryId,
    name: String,
}

impl FileSystemDirectoryHandle {
    /// The owning [`StorageKey`].
    pub fn storage_key(&self) -> &StorageKey {
        &self.key
    }

    /// The named storage bucket, or `None` for the default OPFS bucket.
    pub fn bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    /// Stable entry identifier within the origin/bucket.
    pub fn entry_id(&self) -> EntryId {
        self.id
    }

    /// The directory name (`""` for the root directory).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Always [`FileSystemHandleKind::Directory`].
    pub fn kind(&self) -> FileSystemHandleKind {
        FileSystemHandleKind::Directory
    }
}

/// Handle to a file in an [`OpfsStore`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileSystemFileHandle {
    key: StorageKey,
    bucket: Option<String>,
    id: EntryId,
    name: String,
}

impl FileSystemFileHandle {
    /// The owning [`StorageKey`].
    pub fn storage_key(&self) -> &StorageKey {
        &self.key
    }

    /// The named storage bucket, or `None` for the default OPFS bucket.
    pub fn bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    /// Stable entry identifier within the origin/bucket.
    pub fn entry_id(&self) -> EntryId {
        self.id
    }

    /// The file name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Always [`FileSystemHandleKind::File`].
    pub fn kind(&self) -> FileSystemHandleKind {
        FileSystemHandleKind::File
    }
}

/// Either a file handle or a directory handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileSystemEntry {
    /// A file handle.
    File(FileSystemFileHandle),
    /// A directory handle.
    Directory(FileSystemDirectoryHandle),
}

impl FileSystemEntry {
    /// The entry's name.
    pub fn name(&self) -> &str {
        match self {
            Self::File(h) => h.name(),
            Self::Directory(h) => h.name(),
        }
    }

    /// The entry's kind.
    pub fn kind(&self) -> FileSystemHandleKind {
        match self {
            Self::File(_) => FileSystemHandleKind::File,
            Self::Directory(_) => FileSystemHandleKind::Directory,
        }
    }

    fn storage_key(&self) -> &StorageKey {
        match self {
            Self::File(h) => &h.key,
            Self::Directory(h) => &h.key,
        }
    }

    fn bucket(&self) -> Option<&str> {
        match self {
            Self::File(h) => h.bucket.as_deref(),
            Self::Directory(h) => h.bucket.as_deref(),
        }
    }

    fn entry_id(&self) -> EntryId {
        match self {
            Self::File(h) => h.id,
            Self::Directory(h) => h.id,
        }
    }
}

/// Immutable snapshot of a file's contents and metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileSnapshot {
    /// File name.
    pub name: String,
    /// Committed file bytes.
    pub bytes: Vec<u8>,
    /// Last-modified timestamp in milliseconds since Unix epoch.
    pub last_modified_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamState {
    Open,
    Closed,
    Aborted,
}

/// Buffered writable stream over an OPFS file.
///
/// All mutations are staged in an in-memory buffer and only committed to the
/// underlying file on [`FileSystemWritableFileStream::close`]. If `close`
/// fails (e.g. quota exceeded) or [`FileSystemWritableFileStream::abort`] is
/// called, the original file contents remain completely unchanged.
#[derive(Debug)]
pub struct FileSystemWritableFileStream {
    key: StorageKey,
    bucket: Option<String>,
    id: EntryId,
    staging: Vec<u8>,
    cursor: u64,
    max_bytes_per_file: u64,
    state: StreamState,
}

impl FileSystemWritableFileStream {
    fn ensure_open(&self) -> Result<(), OpfsError> {
        match self.state {
            StreamState::Open => Ok(()),
            StreamState::Closed => Err(OpfsError::InvalidState(
                "writable stream is already closed".into(),
            )),
            StreamState::Aborted => Err(OpfsError::InvalidState(
                "writable stream has been aborted".into(),
            )),
        }
    }

    /// Current write cursor position in bytes.
    pub fn position(&self) -> u64 {
        self.cursor
    }

    /// Current staged buffer length in bytes.
    pub fn staged_len(&self) -> u64 {
        self.staging.len() as u64
    }

    /// Write `data` at the current cursor position and advance the cursor.
    ///
    /// If the cursor is beyond the end of the staged buffer, the gap is
    /// zero-filled. Fails atomically without modifying the staging buffer if
    /// the resulting file size would exceed `max_bytes_per_file`.
    pub fn write(&mut self, data: &[u8]) -> Result<(), OpfsError> {
        self.ensure_open()?;
        let data_len = u64::try_from(data.len()).map_err(|_| OpfsError::QuotaExceeded)?;
        let end = self
            .cursor
            .checked_add(data_len)
            .ok_or(OpfsError::QuotaExceeded)?;
        if end > self.max_bytes_per_file {
            return Err(OpfsError::QuotaExceeded);
        }
        let end_usize = usize::try_from(end).map_err(|_| OpfsError::QuotaExceeded)?;
        let start_usize = usize::try_from(self.cursor).map_err(|_| OpfsError::QuotaExceeded)?;
        if end_usize > self.staging.len() {
            self.staging
                .try_reserve(end_usize - self.staging.len())
                .map_err(|_| OpfsError::QuotaExceeded)?;
            self.staging.resize(end_usize, 0);
        }
        self.staging[start_usize..end_usize].copy_from_slice(data);
        self.cursor = end;
        Ok(())
    }

    /// Move the write cursor to `position`.
    pub fn seek(&mut self, position: u64) -> Result<(), OpfsError> {
        self.ensure_open()?;
        if position > self.max_bytes_per_file {
            return Err(OpfsError::QuotaExceeded);
        }
        self.cursor = position;
        Ok(())
    }

    /// Resize the staged buffer to `size` bytes (truncating or zero-filling),
    /// clamping the cursor if it would lie past the new end.
    pub fn truncate(&mut self, size: u64) -> Result<(), OpfsError> {
        self.ensure_open()?;
        if size > self.max_bytes_per_file {
            return Err(OpfsError::QuotaExceeded);
        }
        let new_len = usize::try_from(size).map_err(|_| OpfsError::QuotaExceeded)?;
        if new_len > self.staging.len() {
            self.staging
                .try_reserve(new_len - self.staging.len())
                .map_err(|_| OpfsError::QuotaExceeded)?;
        }
        self.staging.resize(new_len, 0);
        if self.cursor > size {
            self.cursor = size;
        }
        Ok(())
    }

    /// Atomically commit the staged buffer to the file in `store`.
    ///
    /// On quota failure or missing/locked file, the stream is closed and the
    /// original file contents in `store` are preserved unchanged.
    pub fn close(&mut self, store: &mut OpfsStore) -> Result<(), OpfsError> {
        self.ensure_open()?;
        self.state = StreamState::Closed;
        let staging = std::mem::take(&mut self.staging);
        let result = store.commit_writable(&self.key, self.bucket.as_deref(), self.id, staging);
        if result.is_err() {
            // Release accounting even when commit fails.
            store.release_writable(&self.key, self.bucket.as_deref(), self.id);
        }
        result
    }

    /// Abort the stream, discarding all staged changes and preserving the
    /// original file contents in `store`.
    pub fn abort(&mut self, store: &mut OpfsStore) -> Result<(), OpfsError> {
        self.ensure_open()?;
        self.state = StreamState::Aborted;
        self.staging.clear();
        store.release_writable(&self.key, self.bucket.as_deref(), self.id);
        Ok(())
    }
}

/// Exclusive synchronous access handle to an OPFS file.
///
/// While open, no other sync access handle or writable stream can be opened on
/// the same file, and the file cannot be removed.
#[derive(Debug)]
pub struct FileSystemSyncAccessHandle {
    key: StorageKey,
    bucket: Option<String>,
    id: EntryId,
    closed: bool,
}

impl FileSystemSyncAccessHandle {
    fn ensure_open(&self) -> Result<(), OpfsError> {
        if self.closed {
            return Err(OpfsError::InvalidState(
                "sync access handle is closed".into(),
            ));
        }
        Ok(())
    }

    /// Read bytes starting at offset `at` into `buf`. Returns the number of
    /// bytes actually read.
    pub fn read(&self, store: &OpfsStore, buf: &mut [u8], at: u64) -> Result<usize, OpfsError> {
        self.ensure_open()?;
        let fs = store
            .fs_ref(&self.key, self.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("storage bucket no longer exists".into()))?;
        let data = fs.file_bytes(self.id)?;
        let Ok(start) = usize::try_from(at) else {
            return Ok(0);
        };
        if start >= data.len() || buf.is_empty() {
            return Ok(0);
        }
        let avail = data.len() - start;
        let count = avail.min(buf.len());
        buf[..count].copy_from_slice(&data[start..start + count]);
        Ok(count)
    }

    /// Write `data` starting at offset `at`. Returns the number of bytes
    /// written. Fails atomically on quota overflow without modifying the file.
    pub fn write(
        &mut self,
        store: &mut OpfsStore,
        data: &[u8],
        at: u64,
    ) -> Result<usize, OpfsError> {
        self.ensure_open()?;
        let fs = store
            .fs_mut_existing(&self.key, self.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("storage bucket no longer exists".into()))?;
        fs.sync_write(self.id, data, at)?;
        Ok(data.len())
    }

    /// Resize the file to `new_size` bytes. Fails atomically on quota overflow.
    pub fn truncate(&mut self, store: &mut OpfsStore, new_size: u64) -> Result<(), OpfsError> {
        self.ensure_open()?;
        let fs = store
            .fs_mut_existing(&self.key, self.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("storage bucket no longer exists".into()))?;
        fs.sync_truncate(self.id, new_size)
    }

    /// Return the current file size in bytes.
    pub fn get_size(&self, store: &OpfsStore) -> Result<u64, OpfsError> {
        self.ensure_open()?;
        let fs = store
            .fs_ref(&self.key, self.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("storage bucket no longer exists".into()))?;
        let data = fs.file_bytes(self.id)?;
        Ok(data.len() as u64)
    }

    /// Flush buffered changes to the backing store (updates modification time).
    pub fn flush(&mut self, store: &mut OpfsStore) -> Result<(), OpfsError> {
        self.ensure_open()?;
        let fs = store
            .fs_mut_existing(&self.key, self.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("storage bucket no longer exists".into()))?;
        fs.sync_flush(self.id)
    }

    /// Close the handle and release the exclusive lock on the file.
    pub fn close(&mut self, store: &mut OpfsStore) -> Result<(), OpfsError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        if let Some(fs) = store.fs_mut_existing(&self.key, self.bucket.as_deref()) {
            fs.release_sync_lock(self.id);
        }
        Ok(())
    }
}

/// Durability hint for a Storage Bucket (WICG Storage Buckets §4).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StorageBucketDurability {
    /// Prefer durability over throughput.
    Strict,
    /// Prefer throughput over strict crash durability (default).
    #[default]
    Relaxed,
}

impl StorageBucketDurability {
    /// Canonical lowercase Web IDL enum string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Relaxed => "relaxed",
        }
    }
}

/// Options supplied when opening a named Storage Bucket.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StorageBucketOptions {
    /// Whether the bucket requests persistent (non-evictable) storage.
    pub persisted: bool,
    /// Durability policy (`"strict"` or `"relaxed"`).
    pub durability: StorageBucketDurability,
    /// Optional byte quota override (clamped to `OpfsLimits::max_bytes_per_origin`).
    pub quota: Option<u64>,
    /// Optional expiration timestamp in milliseconds since Unix epoch.
    pub expires: Option<u64>,
}

/// Metadata handle returned when opening a named Storage Bucket.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageBucketHandle {
    key: StorageKey,
    name: String,
    persisted: bool,
    durability: StorageBucketDurability,
    quota: u64,
    expires: Option<u64>,
}

impl StorageBucketHandle {
    /// The owning [`StorageKey`].
    pub fn storage_key(&self) -> &StorageKey {
        &self.key
    }

    /// The bucket name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the bucket is marked persistent.
    pub fn persisted(&self) -> bool {
        self.persisted
    }

    /// Bucket durability mode.
    pub fn durability(&self) -> StorageBucketDurability {
        self.durability
    }

    /// Effective byte quota for this bucket.
    pub fn quota(&self) -> u64 {
        self.quota
    }

    /// Expiration timestamp in milliseconds since Unix epoch, if set.
    pub fn expires(&self) -> Option<u64> {
        self.expires
    }

    /// Root directory handle for this bucket's isolated OPFS tree.
    pub fn root_directory(&self) -> FileSystemDirectoryHandle {
        FileSystemDirectoryHandle {
            key: self.key.clone(),
            bucket: Some(self.name.clone()),
            id: ROOT_ENTRY_ID,
            name: String::new(),
        }
    }
}

#[derive(Clone, Debug)]
enum FsNodeKind {
    Directory {
        children: BTreeMap<String, EntryId>,
    },
    File {
        data: Vec<u8>,
        last_modified_ms: u64,
        sync_locked: bool,
        writable_count: usize,
    },
}

#[derive(Clone, Debug)]
struct FsNode {
    parent: Option<EntryId>,
    name: String,
    depth: usize,
    kind: FsNodeKind,
}

#[derive(Clone, Debug)]
struct OriginFs {
    limits: OpfsLimits,
    next_id: u64,
    nodes: BTreeMap<EntryId, FsNode>,
    total_bytes: u64,
    open_writables: usize,
}

impl OriginFs {
    fn new(limits: OpfsLimits) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            ROOT_ENTRY_ID,
            FsNode {
                parent: None,
                name: String::new(),
                depth: 0,
                kind: FsNodeKind::Directory {
                    children: BTreeMap::new(),
                },
            },
        );
        Self {
            limits,
            next_id: 1,
            nodes,
            total_bytes: 0,
            open_writables: 0,
        }
    }

    fn alloc_id(&mut self) -> Result<EntryId, OpfsError> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(OpfsError::QuotaExceeded)?;
        Ok(EntryId(id))
    }

    fn entry_count(&self) -> usize {
        // Exclude root node.
        self.nodes.len().saturating_sub(1)
    }

    fn get_dir_depth(&self, dir_id: EntryId) -> Result<usize, OpfsError> {
        let node = self
            .nodes
            .get(&dir_id)
            .ok_or_else(|| OpfsError::NotFound("directory no longer exists".into()))?;
        match node.kind {
            FsNodeKind::Directory { .. } => Ok(node.depth),
            FsNodeKind::File { .. } => Err(OpfsError::TypeMismatch(
                "target handle is a file, not a directory".into(),
            )),
        }
    }

    fn get_child(&self, dir_id: EntryId, name: &str) -> Result<Option<EntryId>, OpfsError> {
        let node = self
            .nodes
            .get(&dir_id)
            .ok_or_else(|| OpfsError::NotFound("directory no longer exists".into()))?;
        match &node.kind {
            FsNodeKind::Directory { children } => Ok(children.get(name).copied()),
            FsNodeKind::File { .. } => Err(OpfsError::TypeMismatch(
                "target handle is a file, not a directory".into(),
            )),
        }
    }

    fn get_or_create_dir(
        &mut self,
        dir_id: EntryId,
        name: &str,
        create: bool,
    ) -> Result<EntryId, OpfsError> {
        validate_entry_name(name, self.limits.max_name_bytes)?;
        let parent_depth = self.get_dir_depth(dir_id)?;
        if let Some(child_id) = self.get_child(dir_id, name)? {
            let child = self
                .nodes
                .get(&child_id)
                .ok_or_else(|| OpfsError::NotFound("entry missing".into()))?;
            return match child.kind {
                FsNodeKind::Directory { .. } => Ok(child_id),
                FsNodeKind::File { .. } => Err(OpfsError::TypeMismatch(format!(
                    "'{name}' is a file, not a directory"
                ))),
            };
        }
        if !create {
            return Err(OpfsError::NotFound(format!("directory '{name}' not found")));
        }
        let child_depth = parent_depth
            .checked_add(1)
            .ok_or(OpfsError::QuotaExceeded)?;
        if child_depth > self.limits.max_depth {
            return Err(OpfsError::QuotaExceeded);
        }
        if self.entry_count() >= self.limits.max_entries_per_origin {
            return Err(OpfsError::QuotaExceeded);
        }
        let new_id = self.alloc_id()?;
        self.nodes.insert(
            new_id,
            FsNode {
                parent: Some(dir_id),
                name: name.to_owned(),
                depth: child_depth,
                kind: FsNodeKind::Directory {
                    children: BTreeMap::new(),
                },
            },
        );
        if let Some(FsNode {
            kind: FsNodeKind::Directory { children },
            ..
        }) = self.nodes.get_mut(&dir_id)
        {
            children.insert(name.to_owned(), new_id);
        }
        Ok(new_id)
    }

    fn get_or_create_file(
        &mut self,
        dir_id: EntryId,
        name: &str,
        create: bool,
    ) -> Result<EntryId, OpfsError> {
        validate_entry_name(name, self.limits.max_name_bytes)?;
        let parent_depth = self.get_dir_depth(dir_id)?;
        if let Some(child_id) = self.get_child(dir_id, name)? {
            let child = self
                .nodes
                .get(&child_id)
                .ok_or_else(|| OpfsError::NotFound("entry missing".into()))?;
            return match child.kind {
                FsNodeKind::File { .. } => Ok(child_id),
                FsNodeKind::Directory { .. } => Err(OpfsError::TypeMismatch(format!(
                    "'{name}' is a directory, not a file"
                ))),
            };
        }
        if !create {
            return Err(OpfsError::NotFound(format!("file '{name}' not found")));
        }
        let child_depth = parent_depth
            .checked_add(1)
            .ok_or(OpfsError::QuotaExceeded)?;
        if child_depth > self.limits.max_depth {
            return Err(OpfsError::QuotaExceeded);
        }
        if self.entry_count() >= self.limits.max_entries_per_origin {
            return Err(OpfsError::QuotaExceeded);
        }
        let new_id = self.alloc_id()?;
        self.nodes.insert(
            new_id,
            FsNode {
                parent: Some(dir_id),
                name: name.to_owned(),
                depth: child_depth,
                kind: FsNodeKind::File {
                    data: Vec::new(),
                    last_modified_ms: now_unix_ms(),
                    sync_locked: false,
                    writable_count: 0,
                },
            },
        );
        if let Some(FsNode {
            kind: FsNodeKind::Directory { children },
            ..
        }) = self.nodes.get_mut(&dir_id)
        {
            children.insert(name.to_owned(), new_id);
        }
        Ok(new_id)
    }

    fn remove_entry(
        &mut self,
        dir_id: EntryId,
        name: &str,
        recursive: bool,
    ) -> Result<(), OpfsError> {
        validate_entry_name(name, self.limits.max_name_bytes)?;
        let Some(target_id) = self.get_child(dir_id, name)? else {
            return Err(OpfsError::NotFound(format!("entry '{name}' not found")));
        };
        // Validate the entire subtree iteratively before mutating anything.
        let mut to_remove = Vec::new();
        let mut stack = vec![target_id];
        let mut bytes_freed: u64 = 0;

        while let Some(id) = stack.pop() {
            let node = self
                .nodes
                .get(&id)
                .ok_or_else(|| OpfsError::NotFound("entry missing".into()))?;
            match &node.kind {
                FsNodeKind::File {
                    data,
                    sync_locked,
                    writable_count,
                    ..
                } => {
                    if *sync_locked || *writable_count > 0 {
                        return Err(OpfsError::NoModificationAllowed(
                            "cannot remove a file with an active lock or writable stream".into(),
                        ));
                    }
                    bytes_freed = bytes_freed.saturating_add(data.len() as u64);
                    to_remove.push(id);
                }
                FsNodeKind::Directory { children } => {
                    if !children.is_empty() && !recursive {
                        return Err(OpfsError::InvalidModification(format!(
                            "directory '{name}' is not empty"
                        )));
                    }
                    for &child_id in children.values() {
                        stack.push(child_id);
                    }
                    to_remove.push(id);
                }
            }
        }

        // All checks passed; commit removal atomically.
        if let Some(FsNode {
            kind: FsNodeKind::Directory { children },
            ..
        }) = self.nodes.get_mut(&dir_id)
        {
            children.remove(name);
        }
        for id in to_remove {
            self.nodes.remove(&id);
        }
        self.total_bytes = self.total_bytes.saturating_sub(bytes_freed);
        Ok(())
    }

    fn file_bytes(&self, id: EntryId) -> Result<&[u8], OpfsError> {
        let node = self
            .nodes
            .get(&id)
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        match &node.kind {
            FsNodeKind::File { data, .. } => Ok(data.as_slice()),
            FsNodeKind::Directory { .. } => Err(OpfsError::TypeMismatch(
                "target handle is a directory, not a file".into(),
            )),
        }
    }

    fn read_snapshot(&self, id: EntryId) -> Result<FileSnapshot, OpfsError> {
        let node = self
            .nodes
            .get(&id)
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        match &node.kind {
            FsNodeKind::File {
                data,
                last_modified_ms,
                ..
            } => Ok(FileSnapshot {
                name: node.name.clone(),
                bytes: data.clone(),
                last_modified_ms: *last_modified_ms,
            }),
            FsNodeKind::Directory { .. } => Err(OpfsError::TypeMismatch(
                "target handle is a directory, not a file".into(),
            )),
        }
    }

    fn begin_writable(&mut self, id: EntryId, keep_existing: bool) -> Result<Vec<u8>, OpfsError> {
        if self.open_writables >= self.limits.max_open_writables {
            return Err(OpfsError::QuotaExceeded);
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        match &mut node.kind {
            FsNodeKind::File {
                data,
                sync_locked,
                writable_count,
                ..
            } => {
                if *sync_locked {
                    return Err(OpfsError::NoModificationAllowed(
                        "file is locked by an open FileSystemSyncAccessHandle".into(),
                    ));
                }
                let staging = if keep_existing {
                    data.clone()
                } else {
                    Vec::new()
                };
                *writable_count = writable_count
                    .checked_add(1)
                    .ok_or(OpfsError::QuotaExceeded)?;
                self.open_writables += 1;
                Ok(staging)
            }
            FsNodeKind::Directory { .. } => Err(OpfsError::TypeMismatch(
                "cannot create writable stream for a directory".into(),
            )),
        }
    }

    fn commit_writable(&mut self, id: EntryId, staging: Vec<u8>) -> Result<(), OpfsError> {
        let new_len = u64::try_from(staging.len()).map_err(|_| OpfsError::QuotaExceeded)?;
        if new_len > self.limits.max_bytes_per_file {
            return Err(OpfsError::QuotaExceeded);
        }
        let old_len = {
            let node = self
                .nodes
                .get(&id)
                .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
            match &node.kind {
                FsNodeKind::File {
                    data, sync_locked, ..
                } => {
                    if *sync_locked {
                        return Err(OpfsError::NoModificationAllowed(
                            "file is locked by an open FileSystemSyncAccessHandle".into(),
                        ));
                    }
                    data.len() as u64
                }
                FsNodeKind::Directory { .. } => {
                    return Err(OpfsError::TypeMismatch(
                        "target handle is a directory, not a file".into(),
                    ));
                }
            }
        };

        let new_total = self
            .total_bytes
            .checked_sub(old_len)
            .and_then(|base| base.checked_add(new_len))
            .ok_or(OpfsError::QuotaExceeded)?;
        if new_total > self.limits.max_bytes_per_origin {
            return Err(OpfsError::QuotaExceeded);
        }

        // All checks succeeded; commit atomically.
        if let Some(FsNode {
            kind:
                FsNodeKind::File {
                    data,
                    last_modified_ms,
                    writable_count,
                    ..
                },
            ..
        }) = self.nodes.get_mut(&id)
        {
            *data = staging;
            *last_modified_ms = now_unix_ms();
            *writable_count = writable_count.saturating_sub(1);
        }
        self.open_writables = self.open_writables.saturating_sub(1);
        self.total_bytes = new_total;
        Ok(())
    }

    fn release_writable(&mut self, id: EntryId) {
        if let Some(FsNode {
            kind: FsNodeKind::File { writable_count, .. },
            ..
        }) = self.nodes.get_mut(&id)
        {
            *writable_count = writable_count.saturating_sub(1);
        }
        self.open_writables = self.open_writables.saturating_sub(1);
    }

    fn acquire_sync_lock(&mut self, id: EntryId) -> Result<(), OpfsError> {
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        match &mut node.kind {
            FsNodeKind::File {
                sync_locked,
                writable_count,
                ..
            } => {
                if *sync_locked || *writable_count > 0 {
                    return Err(OpfsError::NoModificationAllowed(
                        "file already has an exclusive lock or active writable stream".into(),
                    ));
                }
                *sync_locked = true;
                Ok(())
            }
            FsNodeKind::Directory { .. } => Err(OpfsError::TypeMismatch(
                "cannot create sync access handle for a directory".into(),
            )),
        }
    }

    fn release_sync_lock(&mut self, id: EntryId) {
        if let Some(FsNode {
            kind: FsNodeKind::File { sync_locked, .. },
            ..
        }) = self.nodes.get_mut(&id)
        {
            *sync_locked = false;
        }
    }

    fn sync_write(&mut self, id: EntryId, data: &[u8], at: u64) -> Result<(), OpfsError> {
        let data_len = u64::try_from(data.len()).map_err(|_| OpfsError::QuotaExceeded)?;
        let end = at.checked_add(data_len).ok_or(OpfsError::QuotaExceeded)?;
        if end > self.limits.max_bytes_per_file {
            return Err(OpfsError::QuotaExceeded);
        }
        let end_usize = usize::try_from(end).map_err(|_| OpfsError::QuotaExceeded)?;
        let start_usize = usize::try_from(at).map_err(|_| OpfsError::QuotaExceeded)?;

        let old_len = self.file_bytes(id)?.len() as u64;
        let new_len = old_len.max(end);
        let new_total = self
            .total_bytes
            .checked_sub(old_len)
            .and_then(|base| base.checked_add(new_len))
            .ok_or(OpfsError::QuotaExceeded)?;
        if new_total > self.limits.max_bytes_per_origin {
            return Err(OpfsError::QuotaExceeded);
        }

        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        if let FsNodeKind::File {
            data: file_data,
            last_modified_ms,
            ..
        } = &mut node.kind
        {
            if end_usize > file_data.len() {
                file_data
                    .try_reserve(end_usize - file_data.len())
                    .map_err(|_| OpfsError::QuotaExceeded)?;
                file_data.resize(end_usize, 0);
            }
            file_data[start_usize..end_usize].copy_from_slice(data);
            *last_modified_ms = now_unix_ms();
        }
        self.total_bytes = new_total;
        Ok(())
    }

    fn sync_truncate(&mut self, id: EntryId, new_size: u64) -> Result<(), OpfsError> {
        if new_size > self.limits.max_bytes_per_file {
            return Err(OpfsError::QuotaExceeded);
        }
        let new_len_usize = usize::try_from(new_size).map_err(|_| OpfsError::QuotaExceeded)?;
        let old_len = self.file_bytes(id)?.len() as u64;
        let new_total = self
            .total_bytes
            .checked_sub(old_len)
            .and_then(|base| base.checked_add(new_size))
            .ok_or(OpfsError::QuotaExceeded)?;
        if new_total > self.limits.max_bytes_per_origin {
            return Err(OpfsError::QuotaExceeded);
        }

        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        if let FsNodeKind::File {
            data,
            last_modified_ms,
            ..
        } = &mut node.kind
        {
            if new_len_usize > data.len() {
                data.try_reserve(new_len_usize - data.len())
                    .map_err(|_| OpfsError::QuotaExceeded)?;
            }
            data.resize(new_len_usize, 0);
            *last_modified_ms = now_unix_ms();
        }
        self.total_bytes = new_total;
        Ok(())
    }

    fn sync_flush(&mut self, id: EntryId) -> Result<(), OpfsError> {
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        match &mut node.kind {
            FsNodeKind::File {
                last_modified_ms, ..
            } => {
                *last_modified_ms = now_unix_ms();
                Ok(())
            }
            FsNodeKind::Directory { .. } => Err(OpfsError::TypeMismatch(
                "target handle is a directory, not a file".into(),
            )),
        }
    }

    fn resolve(
        &self,
        ancestor_id: EntryId,
        descendant_id: EntryId,
    ) -> Result<Option<Vec<String>>, OpfsError> {
        if !self.nodes.contains_key(&ancestor_id) {
            return Err(OpfsError::NotFound("directory no longer exists".into()));
        }
        if !self.nodes.contains_key(&descendant_id) {
            return Ok(None);
        }
        if ancestor_id == descendant_id {
            return Ok(Some(Vec::new()));
        }
        let mut segments = Vec::new();
        let mut current = descendant_id;
        // Bounded iterative walk up parent pointers.
        let max_steps = self.limits.max_depth.saturating_add(2);
        for _ in 0..max_steps {
            let Some(node) = self.nodes.get(&current) else {
                return Ok(None);
            };
            segments.push(node.name.clone());
            let Some(parent) = node.parent else {
                return Ok(None);
            };
            if parent == ancestor_id {
                segments.reverse();
                return Ok(Some(segments));
            }
            current = parent;
        }
        Ok(None)
    }
}

#[derive(Clone, Debug)]
struct BucketRecord {
    persisted: bool,
    durability: StorageBucketDurability,
    quota: u64,
    expires: Option<u64>,
    fs: OriginFs,
}

impl BucketRecord {
    fn is_expired(&self, now_ms: u64) -> bool {
        self.expires.is_some_and(|exp| now_ms >= exp)
    }
}

/// Manages named Storage Buckets per [`StorageKey`].
///
/// Each bucket owns an isolated OPFS directory tree, independent quota,
/// durability/persistence metadata, and optional expiration timestamp.
#[derive(Clone, Debug, Default)]
pub struct StorageBucketManager {
    limits: OpfsLimits,
    buckets: BTreeMap<(StorageKey, String), BucketRecord>,
}

impl StorageBucketManager {
    /// Create a new bucket manager with explicit [`OpfsLimits`].
    pub fn new(limits: OpfsLimits) -> Self {
        Self {
            limits,
            buckets: BTreeMap::new(),
        }
    }

    /// Configured limits.
    pub fn limits(&self) -> OpfsLimits {
        self.limits
    }

    /// Remove all buckets for `key` whose expiration timestamp is `<= now_ms`.
    pub fn prune_expired(&mut self, key: &StorageKey, now_ms: u64) {
        self.buckets
            .retain(|(k, _), record| k != key || !record.is_expired(now_ms));
    }

    /// Open an existing non-expired bucket or create a new one with `options`.
    pub fn open(
        &mut self,
        key: &StorageKey,
        name: &str,
        options: StorageBucketOptions,
        now_ms: u64,
    ) -> Result<StorageBucketHandle, OpfsError> {
        validate_bucket_name(name)?;
        self.prune_expired(key, now_ms);

        let map_key = (key.clone(), name.to_owned());
        if let Some(existing) = self.buckets.get(&map_key) {
            return Ok(StorageBucketHandle {
                key: key.clone(),
                name: name.to_owned(),
                persisted: existing.persisted,
                durability: existing.durability,
                quota: existing.quota,
                expires: existing.expires,
            });
        }

        let origin_bucket_count = self.buckets.keys().filter(|(k, _)| k == key).count();
        if origin_bucket_count >= self.limits.max_buckets_per_origin {
            return Err(OpfsError::QuotaExceeded);
        }

        let effective_quota = options.quota.map_or(self.limits.max_bytes_per_origin, |q| {
            q.min(self.limits.max_bytes_per_origin)
        });
        let mut bucket_limits = self.limits;
        bucket_limits.max_bytes_per_origin = effective_quota;
        bucket_limits.max_bytes_per_file = bucket_limits.max_bytes_per_file.min(effective_quota);

        let record = BucketRecord {
            persisted: options.persisted,
            durability: options.durability,
            quota: effective_quota,
            expires: options.expires,
            fs: OriginFs::new(bucket_limits),
        };
        let handle = StorageBucketHandle {
            key: key.clone(),
            name: name.to_owned(),
            persisted: record.persisted,
            durability: record.durability,
            quota: record.quota,
            expires: record.expires,
        };
        self.buckets.insert(map_key, record);
        Ok(handle)
    }

    /// Return the sorted names of all non-expired buckets for `key`.
    pub fn keys(&mut self, key: &StorageKey, now_ms: u64) -> Vec<String> {
        self.prune_expired(key, now_ms);
        self.buckets
            .keys()
            .filter(|(k, _)| k == key)
            .map(|(_, name)| name.clone())
            .collect()
    }

    /// Delete a named bucket and all of its stored files. Returns `true` if
    /// the bucket existed.
    pub fn delete(&mut self, key: &StorageKey, name: &str) -> Result<bool, OpfsError> {
        validate_bucket_name(name)?;
        Ok(self
            .buckets
            .remove(&(key.clone(), name.to_owned()))
            .is_some())
    }

    /// Return `(usage_bytes, quota_bytes)` for an existing non-expired bucket.
    pub fn estimate(
        &mut self,
        key: &StorageKey,
        name: &str,
        now_ms: u64,
    ) -> Result<(u64, u64), OpfsError> {
        validate_bucket_name(name)?;
        self.prune_expired(key, now_ms);
        let record = self
            .buckets
            .get(&(key.clone(), name.to_owned()))
            .ok_or_else(|| OpfsError::NotFound(format!("bucket '{name}' not found")))?;
        Ok((record.fs.total_bytes, record.quota))
    }

    /// Return whether an existing non-expired bucket is persisted.
    pub fn persisted(
        &mut self,
        key: &StorageKey,
        name: &str,
        now_ms: u64,
    ) -> Result<bool, OpfsError> {
        validate_bucket_name(name)?;
        self.prune_expired(key, now_ms);
        let record = self
            .buckets
            .get(&(key.clone(), name.to_owned()))
            .ok_or_else(|| OpfsError::NotFound(format!("bucket '{name}' not found")))?;
        Ok(record.persisted)
    }

    /// Return the durability policy of an existing non-expired bucket.
    pub fn durability(
        &mut self,
        key: &StorageKey,
        name: &str,
        now_ms: u64,
    ) -> Result<StorageBucketDurability, OpfsError> {
        validate_bucket_name(name)?;
        self.prune_expired(key, now_ms);
        let record = self
            .buckets
            .get(&(key.clone(), name.to_owned()))
            .ok_or_else(|| OpfsError::NotFound(format!("bucket '{name}' not found")))?;
        Ok(record.durability)
    }

    /// Return the expiration timestamp of an existing non-expired bucket.
    pub fn expires(
        &mut self,
        key: &StorageKey,
        name: &str,
        now_ms: u64,
    ) -> Result<Option<u64>, OpfsError> {
        validate_bucket_name(name)?;
        self.prune_expired(key, now_ms);
        let record = self
            .buckets
            .get(&(key.clone(), name.to_owned()))
            .ok_or_else(|| OpfsError::NotFound(format!("bucket '{name}' not found")))?;
        Ok(record.expires)
    }

    /// Return the root directory handle of an existing non-expired bucket.
    pub fn get_directory(
        &mut self,
        key: &StorageKey,
        name: &str,
        now_ms: u64,
    ) -> Result<FileSystemDirectoryHandle, OpfsError> {
        validate_bucket_name(name)?;
        self.prune_expired(key, now_ms);
        if !self.buckets.contains_key(&(key.clone(), name.to_owned())) {
            return Err(OpfsError::NotFound(format!("bucket '{name}' not found")));
        }
        Ok(FileSystemDirectoryHandle {
            key: key.clone(),
            bucket: Some(name.to_owned()),
            id: ROOT_ENTRY_ID,
            name: String::new(),
        })
    }

    fn fs_ref(&self, key: &StorageKey, name: &str) -> Option<&OriginFs> {
        self.buckets
            .get(&(key.clone(), name.to_owned()))
            .map(|record| &record.fs)
    }

    fn fs_mut(&mut self, key: &StorageKey, name: &str) -> Option<&mut OriginFs> {
        self.buckets
            .get_mut(&(key.clone(), name.to_owned()))
            .map(|record| &mut record.fs)
    }
}

/// Partitioned Origin-Private File System store, including named Storage Buckets.
#[derive(Clone, Debug, Default)]
pub struct OpfsStore {
    limits: OpfsLimits,
    origins: BTreeMap<StorageKey, OriginFs>,
    buckets: StorageBucketManager,
}

impl OpfsStore {
    /// Create a new OPFS store with explicit resource limits.
    pub fn new(limits: OpfsLimits) -> Self {
        Self {
            limits,
            origins: BTreeMap::new(),
            buckets: StorageBucketManager::new(limits),
        }
    }

    /// Configured limits.
    pub fn limits(&self) -> OpfsLimits {
        self.limits
    }

    /// Access the named [`StorageBucketManager`].
    pub fn buckets(&self) -> &StorageBucketManager {
        &self.buckets
    }

    /// Mutably access the named [`StorageBucketManager`].
    pub fn buckets_mut(&mut self) -> &mut StorageBucketManager {
        &mut self.buckets
    }

    /// Return the root directory handle for `key`'s default OPFS bucket.
    pub fn root_directory(&mut self, key: &StorageKey) -> FileSystemDirectoryHandle {
        self.origins
            .entry(key.clone())
            .or_insert_with(|| OriginFs::new(self.limits));
        FileSystemDirectoryHandle {
            key: key.clone(),
            bucket: None,
            id: ROOT_ENTRY_ID,
            name: String::new(),
        }
    }

    /// Total committed bytes stored in `key`'s default OPFS bucket.
    pub fn usage_bytes(&self, key: &StorageKey) -> u64 {
        self.origins.get(key).map_or(0, |fs| fs.total_bytes)
    }

    fn fs_ref(&self, key: &StorageKey, bucket: Option<&str>) -> Option<&OriginFs> {
        match bucket {
            None => self.origins.get(key),
            Some(name) => self.buckets.fs_ref(key, name),
        }
    }

    fn fs_mut_existing(&mut self, key: &StorageKey, bucket: Option<&str>) -> Option<&mut OriginFs> {
        match bucket {
            None => self.origins.get_mut(key),
            Some(name) => self.buckets.fs_mut(key, name),
        }
    }

    fn fs_mut_for_dir(
        &mut self,
        dir: &FileSystemDirectoryHandle,
    ) -> Result<&mut OriginFs, OpfsError> {
        match dir.bucket.as_deref() {
            None => Ok(self
                .origins
                .entry(dir.key.clone())
                .or_insert_with(|| OriginFs::new(self.limits))),
            Some(name) => self
                .buckets
                .fs_mut(&dir.key, name)
                .ok_or_else(|| OpfsError::NotFound(format!("bucket '{name}' not found"))),
        }
    }

    /// Get or create a child directory handle inside `dir`.
    pub fn get_directory_handle(
        &mut self,
        dir: &FileSystemDirectoryHandle,
        name: &str,
        create: bool,
    ) -> Result<FileSystemDirectoryHandle, OpfsError> {
        let fs = self.fs_mut_for_dir(dir)?;
        let id = fs.get_or_create_dir(dir.id, name, create)?;
        Ok(FileSystemDirectoryHandle {
            key: dir.key.clone(),
            bucket: dir.bucket.clone(),
            id,
            name: name.to_owned(),
        })
    }

    /// Get or create a child file handle inside `dir`.
    pub fn get_file_handle(
        &mut self,
        dir: &FileSystemDirectoryHandle,
        name: &str,
        create: bool,
    ) -> Result<FileSystemFileHandle, OpfsError> {
        let fs = self.fs_mut_for_dir(dir)?;
        let id = fs.get_or_create_file(dir.id, name, create)?;
        Ok(FileSystemFileHandle {
            key: dir.key.clone(),
            bucket: dir.bucket.clone(),
            id,
            name: name.to_owned(),
        })
    }

    /// Remove a child file or directory from `dir`.
    pub fn remove_entry(
        &mut self,
        dir: &FileSystemDirectoryHandle,
        name: &str,
        recursive: bool,
    ) -> Result<(), OpfsError> {
        let fs = self.fs_mut_for_dir(dir)?;
        fs.remove_entry(dir.id, name, recursive)
    }

    /// List direct children of `dir` in deterministic name order.
    pub fn entries(
        &self,
        dir: &FileSystemDirectoryHandle,
    ) -> Result<Vec<(String, FileSystemEntry)>, OpfsError> {
        let fs = self
            .fs_ref(&dir.key, dir.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("directory no longer exists".into()))?;
        let node = fs
            .nodes
            .get(&dir.id)
            .ok_or_else(|| OpfsError::NotFound("directory no longer exists".into()))?;
        let FsNodeKind::Directory { children } = &node.kind else {
            return Err(OpfsError::TypeMismatch(
                "target handle is a file, not a directory".into(),
            ));
        };
        let mut out = Vec::with_capacity(children.len());
        for (name, &child_id) in children {
            if let Some(child_node) = fs.nodes.get(&child_id) {
                let entry = match child_node.kind {
                    FsNodeKind::File { .. } => FileSystemEntry::File(FileSystemFileHandle {
                        key: dir.key.clone(),
                        bucket: dir.bucket.clone(),
                        id: child_id,
                        name: name.clone(),
                    }),
                    FsNodeKind::Directory { .. } => {
                        FileSystemEntry::Directory(FileSystemDirectoryHandle {
                            key: dir.key.clone(),
                            bucket: dir.bucket.clone(),
                            id: child_id,
                            name: name.clone(),
                        })
                    }
                };
                out.push((name.clone(), entry));
            }
        }
        Ok(out)
    }

    /// Resolve the relative path segments from `dir` to `possible_descendant`,
    /// or `Ok(None)` if it is not inside `dir` (or belongs to another origin/bucket).
    pub fn resolve(
        &self,
        dir: &FileSystemDirectoryHandle,
        possible_descendant: &FileSystemEntry,
    ) -> Result<Option<Vec<String>>, OpfsError> {
        if &dir.key != possible_descendant.storage_key()
            || dir.bucket.as_deref() != possible_descendant.bucket()
        {
            return Ok(None);
        }
        let fs = self
            .fs_ref(&dir.key, dir.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("directory no longer exists".into()))?;
        fs.resolve(dir.id, possible_descendant.entry_id())
    }

    /// Return whether two handles refer to the exact same filesystem entry.
    pub fn is_same_entry(&self, a: &FileSystemEntry, b: &FileSystemEntry) -> bool {
        a.storage_key() == b.storage_key()
            && a.bucket() == b.bucket()
            && a.entry_id() == b.entry_id()
            && a.kind() == b.kind()
    }

    /// Read an immutable snapshot of a file's committed bytes and metadata.
    pub fn read_file(&self, file: &FileSystemFileHandle) -> Result<FileSnapshot, OpfsError> {
        let fs = self
            .fs_ref(&file.key, file.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        fs.read_snapshot(file.id)
    }

    /// Open a buffered [`FileSystemWritableFileStream`] on `file`.
    pub fn create_writable(
        &mut self,
        file: &FileSystemFileHandle,
        keep_existing_data: bool,
    ) -> Result<FileSystemWritableFileStream, OpfsError> {
        let fs = self
            .fs_mut_existing(&file.key, file.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        let max_bytes_per_file = fs.limits.max_bytes_per_file;
        let staging = fs.begin_writable(file.id, keep_existing_data)?;
        Ok(FileSystemWritableFileStream {
            key: file.key.clone(),
            bucket: file.bucket.clone(),
            id: file.id,
            staging,
            cursor: 0,
            max_bytes_per_file,
            state: StreamState::Open,
        })
    }

    /// Open an exclusive [`FileSystemSyncAccessHandle`] on `file`.
    pub fn create_sync_access_handle(
        &mut self,
        file: &FileSystemFileHandle,
    ) -> Result<FileSystemSyncAccessHandle, OpfsError> {
        let fs = self
            .fs_mut_existing(&file.key, file.bucket.as_deref())
            .ok_or_else(|| OpfsError::NotFound("file no longer exists".into()))?;
        fs.acquire_sync_lock(file.id)?;
        Ok(FileSystemSyncAccessHandle {
            key: file.key.clone(),
            bucket: file.bucket.clone(),
            id: file.id,
            closed: false,
        })
    }

    fn commit_writable(
        &mut self,
        key: &StorageKey,
        bucket: Option<&str>,
        id: EntryId,
        staging: Vec<u8>,
    ) -> Result<(), OpfsError> {
        let fs = self
            .fs_mut_existing(key, bucket)
            .ok_or_else(|| OpfsError::NotFound("storage bucket no longer exists".into()))?;
        fs.commit_writable(id, staging)
    }

    fn release_writable(&mut self, key: &StorageKey, bucket: Option<&str>, id: EntryId) {
        if let Some(fs) = self.fs_mut_existing(key, bucket) {
            fs.release_writable(id);
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(origin: &str) -> StorageKey {
        StorageKey::new(origin, origin).expect("valid key")
    }

    #[test]
    fn hierarchical_dirs_files_resolve_entries_and_same_entry() {
        let mut store = OpfsStore::default();
        let k = key("https://app.example");
        let root = store.root_directory(&k);
        assert_eq!(root.kind(), FileSystemHandleKind::Directory);
        assert_eq!(root.name(), "");

        let docs = store.get_directory_handle(&root, "docs", true).unwrap();
        let sub = store.get_directory_handle(&docs, "notes", true).unwrap();
        let file = store.get_file_handle(&sub, "todo.txt", true).unwrap();
        assert_eq!(file.kind(), FileSystemHandleKind::File);
        assert_eq!(file.name(), "todo.txt");

        let file_again = store.get_file_handle(&sub, "todo.txt", false).unwrap();
        assert!(store.is_same_entry(
            &FileSystemEntry::File(file.clone()),
            &FileSystemEntry::File(file_again),
        ));
        assert!(!store.is_same_entry(
            &FileSystemEntry::File(file.clone()),
            &FileSystemEntry::Directory(sub.clone()),
        ));

        let path = store
            .resolve(&root, &FileSystemEntry::File(file.clone()))
            .unwrap();
        assert_eq!(
            path,
            Some(vec![
                "docs".to_string(),
                "notes".to_string(),
                "todo.txt".to_string()
            ])
        );
        assert_eq!(
            store
                .resolve(&root, &FileSystemEntry::Directory(root.clone()))
                .unwrap(),
            Some(Vec::new())
        );

        let root_entries = store.entries(&root).unwrap();
        assert_eq!(root_entries.len(), 1);
        assert_eq!(root_entries[0].0, "docs");

        // Type mismatch when requesting file with directory name or vice versa.
        assert!(matches!(
            store.get_file_handle(&root, "docs", false),
            Err(OpfsError::TypeMismatch(_))
        ));
        assert!(matches!(
            store.get_directory_handle(&sub, "todo.txt", false),
            Err(OpfsError::TypeMismatch(_))
        ));

        // Non-empty directory removal requires recursive=true.
        assert!(matches!(
            store.remove_entry(&root, "docs", false),
            Err(OpfsError::InvalidModification(_))
        ));
        store.remove_entry(&root, "docs", true).unwrap();
        assert!(store.entries(&root).unwrap().is_empty());
        assert!(matches!(
            store.read_file(&file),
            Err(OpfsError::NotFound(_))
        ));
    }

    #[test]
    fn path_traversal_and_invalid_names_rejected() {
        let mut store = OpfsStore::default();
        let k = key("https://app.example");
        let root = store.root_directory(&k);

        for bad in [
            "",
            ".",
            "..",
            "../secret",
            "a/b",
            "a\\b",
            "bad\0name",
            "line\nbreak",
            "tab\there",
        ] {
            assert!(
                matches!(
                    store.get_file_handle(&root, bad, true),
                    Err(OpfsError::InvalidName(_))
                ),
                "expected InvalidName for {bad:?}"
            );
            assert!(
                matches!(
                    store.get_directory_handle(&root, bad, true),
                    Err(OpfsError::InvalidName(_))
                ),
                "expected InvalidName for {bad:?}"
            );
            assert!(
                matches!(
                    store.remove_entry(&root, bad, false),
                    Err(OpfsError::InvalidName(_))
                ),
                "expected InvalidName for {bad:?}"
            );
        }
    }

    #[test]
    fn writable_stream_atomic_staging_abort_and_quota_rollback() {
        let limits = OpfsLimits {
            max_bytes_per_file: 16,
            max_bytes_per_origin: 20,
            ..OpfsLimits::default()
        };
        let mut store = OpfsStore::new(limits);
        let k = key("https://app.example");
        let root = store.root_directory(&k);

        let f1 = store.get_file_handle(&root, "a.bin", true).unwrap();
        let f2 = store.get_file_handle(&root, "b.bin", true).unwrap();

        // Commit 10 bytes to a.bin.
        let mut w1 = store.create_writable(&f1, false).unwrap();
        w1.write(b"0123456789").unwrap();
        w1.close(&mut store).unwrap();
        assert_eq!(store.read_file(&f1).unwrap().bytes, b"0123456789");
        assert_eq!(store.usage_bytes(&k), 10);

        // Write + seek + truncate + abort preserves original bytes.
        let mut w_abort = store.create_writable(&f1, true).unwrap();
        w_abort.seek(2).unwrap();
        w_abort.write(b"XXXX").unwrap();
        w_abort.truncate(6).unwrap();
        w_abort.abort(&mut store).unwrap();
        assert_eq!(store.read_file(&f1).unwrap().bytes, b"0123456789");

        // Commit 8 bytes to b.bin (total = 18 / 20).
        let mut w2 = store.create_writable(&f2, false).unwrap();
        w2.write(b"abcdefgh").unwrap();
        w2.close(&mut store).unwrap();
        assert_eq!(store.usage_bytes(&k), 18);

        // Attempt to overwrite b.bin with 12 bytes (would bring total to 22 > 20).
        // Staging succeeds (12 <= max_bytes_per_file 16), but close() must fail
        // with QuotaExceeded AND preserve b.bin's original 8 bytes.
        let mut w_over = store.create_writable(&f2, false).unwrap();
        w_over.write(b"0123456789ab").unwrap();
        assert_eq!(w_over.close(&mut store), Err(OpfsError::QuotaExceeded));
        assert_eq!(store.read_file(&f2).unwrap().bytes, b"abcdefgh");
        assert_eq!(store.usage_bytes(&k), 18);
    }

    #[test]
    fn sync_access_handle_exclusive_lock_and_io() {
        let limits = OpfsLimits {
            max_bytes_per_file: 32,
            max_bytes_per_origin: 32,
            ..OpfsLimits::default()
        };
        let mut store = OpfsStore::new(limits);
        let k = key("https://worker.example");
        let root = store.root_directory(&k);
        let file = store.get_file_handle(&root, "data.bin", true).unwrap();

        let mut h1 = store.create_sync_access_handle(&file).unwrap();

        // Second sync handle or writable stream or removal must fail with NoModificationAllowed.
        assert!(matches!(
            store.create_sync_access_handle(&file),
            Err(OpfsError::NoModificationAllowed(_))
        ));
        assert!(matches!(
            store.create_writable(&file, false),
            Err(OpfsError::NoModificationAllowed(_))
        ));
        assert!(matches!(
            store.remove_entry(&root, "data.bin", false),
            Err(OpfsError::NoModificationAllowed(_))
        ));

        assert_eq!(h1.write(&mut store, b"hello world", 0).unwrap(), 11);
        assert_eq!(h1.get_size(&store).unwrap(), 11);

        let mut buf = [0u8; 5];
        assert_eq!(h1.read(&store, &mut buf, 6).unwrap(), 5);
        assert_eq!(&buf, b"world");

        // Quota overflow on write preserves existing contents.
        assert_eq!(
            h1.write(&mut store, &[1u8; 30], 10),
            Err(OpfsError::QuotaExceeded)
        );
        assert_eq!(h1.get_size(&store).unwrap(), 11);

        h1.truncate(&mut store, 5).unwrap();
        assert_eq!(h1.get_size(&store).unwrap(), 5);
        h1.flush(&mut store).unwrap();
        h1.close(&mut store).unwrap();

        // Using closed handle fails with InvalidState.
        assert!(matches!(
            h1.get_size(&store),
            Err(OpfsError::InvalidState(_))
        ));

        // Lock released: another handle can now open.
        let mut h2 = store.create_sync_access_handle(&file).unwrap();
        let mut out = [0u8; 5];
        assert_eq!(h2.read(&store, &mut out, 0).unwrap(), 5);
        assert_eq!(&out, b"hello");
        h2.close(&mut store).unwrap();
    }

    #[test]
    fn storage_buckets_isolation_quota_expiration_and_deletion() {
        let mut store = OpfsStore::new(OpfsLimits::default());
        let k1 = key("https://one.example");
        let k2 = key("https://two.example");

        let b1 = store
            .buckets_mut()
            .open(
                &k1,
                "cache_v1",
                StorageBucketOptions {
                    persisted: true,
                    durability: StorageBucketDurability::Strict,
                    quota: Some(16),
                    expires: Some(10_000),
                },
                1_000,
            )
            .unwrap();
        assert!(b1.persisted());
        assert_eq!(b1.durability(), StorageBucketDurability::Strict);
        assert_eq!(b1.quota(), 16);
        assert_eq!(b1.expires(), Some(10_000));

        // Write a file inside bucket `cache_v1`.
        let dir1 = b1.root_directory();
        let f1 = store.get_file_handle(&dir1, "item.txt", true).unwrap();
        let mut w = store.create_writable(&f1, false).unwrap();
        w.write(b"bucket-data").unwrap();
        w.close(&mut store).unwrap();

        // Default OPFS for k1 is isolated from bucket `cache_v1`.
        let default_root = store.root_directory(&k1);
        assert!(store.entries(&default_root).unwrap().is_empty());

        // Origin k2 cannot see k1's bucket.
        assert!(store.buckets_mut().keys(&k2, 1_000).is_empty());
        assert_eq!(store.buckets_mut().keys(&k1, 1_000), vec!["cache_v1"]);
        assert_eq!(
            store
                .buckets_mut()
                .estimate(&k1, "cache_v1", 1_000)
                .unwrap(),
            (11, 16)
        );

        // Bucket quota enforced independently.
        let f2 = store.get_file_handle(&dir1, "big.txt", true).unwrap();
        let mut w2 = store.create_writable(&f2, false).unwrap();
        w2.write(b"1234567890").unwrap();
        assert_eq!(w2.close(&mut store), Err(OpfsError::QuotaExceeded));

        // Expiration prunes the bucket once now_ms >= expires.
        assert!(store.buckets_mut().keys(&k1, 10_000).is_empty());
        assert!(matches!(
            store.buckets_mut().estimate(&k1, "cache_v1", 10_000),
            Err(OpfsError::NotFound(_))
        ));

        // Explicit deletion and invalid bucket name checks.
        let _ = store
            .buckets_mut()
            .open(&k1, "temp-bucket", StorageBucketOptions::default(), 10_000)
            .unwrap();
        assert!(store.buckets_mut().delete(&k1, "temp-bucket").unwrap());
        assert!(!store.buckets_mut().delete(&k1, "temp-bucket").unwrap());
        assert!(matches!(
            store
                .buckets_mut()
                .open(&k1, "INVALID/NAME", StorageBucketOptions::default(), 10_000),
            Err(OpfsError::InvalidName(_))
        ));
    }

    #[test]
    fn depth_and_entry_limits_enforced() {
        let limits = OpfsLimits {
            max_depth: 2,
            max_entries_per_origin: 3,
            ..OpfsLimits::default()
        };
        let mut store = OpfsStore::new(limits);
        let k = key("https://limits.example");
        let root = store.root_directory(&k);

        let d1 = store.get_directory_handle(&root, "d1", true).unwrap();
        let d2 = store.get_directory_handle(&d1, "d2", true).unwrap();
        // Depth 3 exceeds max_depth 2.
        assert_eq!(
            store.get_directory_handle(&d2, "d3", true),
            Err(OpfsError::QuotaExceeded)
        );
        // Entry 3 succeeds at depth 1.
        let _f = store.get_file_handle(&root, "f1", true).unwrap();
        // Entry 4 exceeds max_entries_per_origin 3.
        assert_eq!(
            store.get_file_handle(&root, "f2", true),
            Err(OpfsError::QuotaExceeded)
        );
    }
}
