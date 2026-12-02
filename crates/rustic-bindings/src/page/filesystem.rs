//! Origin-Private File System (OPFS), Storage Buckets, and File Picker
//! bindings (`storage.filesystem`).
//!
//! Exposes:
//! - `navigator.storage.getDirectory()` -> `Promise<FileSystemDirectoryHandle>`
//! - `FileSystemHandle`, `FileSystemDirectoryHandle`, `FileSystemFileHandle`
//! - `FileSystemWritableFileStream` (atomic staging buffer)
//! - `FileSystemSyncAccessHandle` (exclusive per-file lock)
//! - `navigator.storageBuckets` (`StorageBucketManager`, `StorageBucket`)
//! - `window.showOpenFilePicker`, `showSaveFilePicker`, `showDirectoryPicker`
//!   (gated by transient user activation).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use rustic_js::runtime::{Abrupt, Agent, ErrorKind, HostRoot, JsResult, PropertyDescriptor, Value};
use rustic_storage::StorageKey;
use rustic_storage::opfs::{
    FileSystemDirectoryHandle as OpfsDirHandle, FileSystemEntry as OpfsEntry,
    FileSystemFileHandle as OpfsFileHandle, FileSystemSyncAccessHandle as OpfsSyncHandle,
    FileSystemWritableFileStream as OpfsWritableStream, OpfsError, OpfsLimits, OpfsStore,
    StorageBucketDurability, StorageBucketOptions,
};

use crate::dom_exception;
use crate::webidl::{DomStringConversion, to_dom_string};

use super::events::define_method;
use super::{
    activation, blob, illegal_constructor, install_interface, prototype, required_arg, with_page,
};

const FS_HANDLE: &str = "FileSystemHandle";
const FS_DIR_HANDLE: &str = "FileSystemDirectoryHandle";
const FS_FILE_HANDLE: &str = "FileSystemFileHandle";
const FS_WRITABLE_STREAM: &str = "FileSystemWritableFileStream";
const FS_SYNC_HANDLE: &str = "FileSystemSyncAccessHandle";
const STORAGE_BUCKET_MANAGER: &str = "StorageBucketManager";
const STORAGE_BUCKET: &str = "StorageBucket";
const STORAGE_MANAGER: &str = "StorageManager";

const DIR_ITER_STATE: &str = "FileSystemDirectoryIterator";

/// Per-page OPFS and Storage Buckets binding state.
#[derive(Debug)]
pub(super) struct FilesystemState {
    store: RefCell<Rc<RefCell<OpfsStore>>>,
    storage_key: RefCell<Option<StorageKey>>,
    bucket_manager_obj: RefCell<Option<(Value, HostRoot)>>,
}

impl Default for FilesystemState {
    fn default() -> Self {
        Self {
            store: RefCell::new(Rc::new(RefCell::new(OpfsStore::default()))),
            storage_key: RefCell::new(None),
            bucket_manager_obj: RefCell::new(None),
        }
    }
}

/// Configure custom [`OpfsLimits`] on the active page's OPFS store.
pub fn set_opfs_limits(agent: &mut Agent, limits: OpfsLimits) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.filesystem.store.borrow_mut() = Rc::new(RefCell::new(OpfsStore::new(limits)));
        Ok(())
    })
}

/// Attach a shared [`OpfsStore`] and [`StorageKey`] to the active page.
pub fn attach_opfs(
    agent: &mut Agent,
    store: Rc<RefCell<OpfsStore>>,
    storage_key: StorageKey,
) -> JsResult<()> {
    with_page(agent, |_, page| {
        *page.filesystem.store.borrow_mut() = store;
        *page.filesystem.storage_key.borrow_mut() = Some(storage_key);
        Ok(())
    })
}

struct HandleState {
    entry: OpfsEntry,
}

struct WritableState {
    stream: RefCell<OpfsWritableStream>,
}

struct SyncHandleState {
    handle: RefCell<OpfsSyncHandle>,
}

struct BucketState {
    key: StorageKey,
    name: String,
}

#[derive(Clone, Copy)]
enum DirIterKind {
    Keys,
    Values,
    Entries,
}

struct DirIterState {
    kind: DirIterKind,
    items: Vec<(String, OpfsEntry)>,
    index: RefCell<usize>,
}

/// Install OPFS, Storage Buckets, and File Picker bindings on the realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        FS_HANDLE,
        None,
        illegal_constructor,
        0,
        &[
            ("kind", "get kind", handle_kind),
            ("name", "get name", handle_name),
        ],
        |agent, proto| define_method(agent, proto, "isSameEntry", handle_is_same_entry, 1),
    )?;

    install_interface(
        agent,
        FS_DIR_HANDLE,
        Some(FS_HANDLE),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "getFileHandle", dir_get_file_handle, 1)?;
            define_method(
                agent,
                proto,
                "getDirectoryHandle",
                dir_get_directory_handle,
                1,
            )?;
            define_method(agent, proto, "removeEntry", dir_remove_entry, 1)?;
            define_method(agent, proto, "resolve", dir_resolve, 1)?;
            define_method(agent, proto, "keys", dir_keys, 0)?;
            define_method(agent, proto, "values", dir_values, 0)?;
            define_method(agent, proto, "entries", dir_entries, 0)
        },
    )?;

    install_interface(
        agent,
        FS_FILE_HANDLE,
        Some(FS_HANDLE),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "getFile", file_get_file, 0)?;
            define_method(agent, proto, "createWritable", file_create_writable, 0)?;
            define_method(
                agent,
                proto,
                "createSyncAccessHandle",
                file_create_sync_access_handle,
                0,
            )
        },
    )?;

    install_interface(
        agent,
        FS_WRITABLE_STREAM,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "write", writable_write, 1)?;
            define_method(agent, proto, "seek", writable_seek, 1)?;
            define_method(agent, proto, "truncate", writable_truncate, 1)?;
            define_method(agent, proto, "close", writable_close, 0)?;
            define_method(agent, proto, "abort", writable_abort, 0)
        },
    )?;

    install_interface(
        agent,
        FS_SYNC_HANDLE,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "read", sync_read, 1)?;
            define_method(agent, proto, "write", sync_write, 1)?;
            define_method(agent, proto, "truncate", sync_truncate, 1)?;
            define_method(agent, proto, "getSize", sync_get_size, 0)?;
            define_method(agent, proto, "flush", sync_flush, 0)?;
            define_method(agent, proto, "close", sync_close, 0)
        },
    )?;

    install_interface(
        agent,
        STORAGE_BUCKET,
        None,
        illegal_constructor,
        0,
        &[("name", "get name", bucket_name)],
        |agent, proto| {
            define_method(agent, proto, "getDirectory", bucket_get_directory, 0)?;
            define_method(agent, proto, "persisted", bucket_persisted, 0)?;
            define_method(agent, proto, "durability", bucket_durability, 0)?;
            define_method(agent, proto, "expires", bucket_expires, 0)?;
            define_method(agent, proto, "estimate", bucket_estimate, 0)
        },
    )?;

    install_interface(
        agent,
        STORAGE_BUCKET_MANAGER,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "open", buckets_open, 1)?;
            define_method(agent, proto, "keys", buckets_keys, 0)?;
            define_method(agent, proto, "delete", buckets_delete, 1)
        },
    )?;

    // Wire `navigator.storage.getDirectory()` onto `StorageManager.prototype`.
    if let Some(sm_proto) = agent.host_interface_prototype(STORAGE_MANAGER) {
        define_method(agent, sm_proto, "getDirectory", storage_get_directory, 0)?;
    }

    // Wire `navigator.storageBuckets` onto `Navigator.prototype`.
    if let Some(nav_proto) = agent.host_interface_prototype("Navigator") {
        let get = Value::object(agent.new_native_function(
            navigator_storage_buckets_getter,
            "get storageBuckets",
            0,
        )?);
        let key = agent.heap.key("storageBuckets")?;
        agent.define_property_or_throw(
            nav_proto,
            key,
            PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
        )?;
    }

    Ok(())
}

/// Window `showOpenFilePicker(options?)`.
pub(super) fn show_open_file_picker(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    file_picker_impl(agent, "showOpenFilePicker")
}

/// Window `showSaveFilePicker(options?)`.
pub(super) fn show_save_file_picker(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    file_picker_impl(agent, "showSaveFilePicker")
}

/// Window `showDirectoryPicker(options?)`.
pub(super) fn show_directory_picker(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    file_picker_impl(agent, "showDirectoryPicker")
}

fn file_picker_impl(agent: &mut Agent, api_name: &str) -> JsResult<Value> {
    if !activation::has_transient(agent) {
        let err = dom_exception::new(
            agent,
            "SecurityError",
            &format!("{api_name} requires transient user activation"),
        )?;
        return rejected_promise(agent, err);
    }
    let _ = activation::consume(agent);
    let err = dom_exception::new(
        agent,
        "AbortError",
        &format!("{api_name} was aborted: no host file picker is registered"),
    )?;
    rejected_promise(agent, err)
}

// ---------------------------------------------------------------------------
// navigator.storage.getDirectory() & navigator.storageBuckets
// ---------------------------------------------------------------------------

fn storage_get_directory(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (store, key) = match page_opfs_and_key(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let root = store.borrow_mut().root_directory(&key);
    let wrapped = wrap_dir_handle(agent, root)?;
    resolved_promise(agent, wrapped)
}

fn navigator_storage_buckets_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        if super::privacy::should_gate_secure_context_member(page) {
            return Ok(Value::UNDEFINED);
        }
        if let Some((obj, _)) = page.filesystem.bucket_manager_obj.borrow().as_ref() {
            return Ok(*obj);
        }
        let proto = prototype(agent, STORAGE_BUCKET_MANAGER)?;
        let obj = Value::object(agent.new_object_with(Some(proto))?);
        let root = agent.root(obj)?;
        *page.filesystem.bucket_manager_obj.borrow_mut() = Some((obj, root));
        Ok(obj)
    })
}

fn page_opfs_and_key(agent: &mut Agent) -> JsResult<(Rc<RefCell<OpfsStore>>, StorageKey)> {
    with_page(agent, |_, page| {
        let store = Rc::clone(&page.filesystem.store.borrow());
        if let Some(key) = page.filesystem.storage_key.borrow().clone() {
            return Ok((store, key));
        }
        if let Some((_, key)) = page.profile.borrow().as_ref() {
            return Ok((store, key.clone()));
        }
        let fallback = StorageKey::new("https://rustic.local", "https://rustic.local")
            .expect("static valid key");
        Ok((store, fallback))
    })
}

fn page_now_ms(agent: &mut Agent) -> u64 {
    let host_offset = with_page(agent, |_, page| {
        Ok(u64::try_from(page.now.get().as_millis()).unwrap_or(0))
    })
    .unwrap_or(0);
    let base = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    base.saturating_add(host_offset)
}

// ---------------------------------------------------------------------------
// FileSystemHandle
// ---------------------------------------------------------------------------

fn handle_state(agent: &mut Agent, this: Value) -> JsResult<Rc<HandleState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a FileSystemHandle receiver");
    };
    match agent.host_state::<HandleState>(obj, FS_HANDLE) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a FileSystemHandle receiver"),
    }
}

fn dir_handle_state(agent: &mut Agent, this: Value) -> JsResult<OpfsDirHandle> {
    let state = handle_state(agent, this)?;
    match &state.entry {
        OpfsEntry::Directory(dir) => Ok(dir.clone()),
        OpfsEntry::File(_) => agent.type_error("expected a FileSystemDirectoryHandle receiver"),
    }
}

fn file_handle_state(agent: &mut Agent, this: Value) -> JsResult<OpfsFileHandle> {
    let state = handle_state(agent, this)?;
    match &state.entry {
        OpfsEntry::File(file) => Ok(file.clone()),
        OpfsEntry::Directory(_) => agent.type_error("expected a FileSystemFileHandle receiver"),
    }
}

fn handle_kind(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = handle_state(agent, this)?;
    let s = match state.entry {
        OpfsEntry::File(_) => "file",
        OpfsEntry::Directory(_) => "directory",
    };
    Ok(Value::string(agent.heap.intern_str(s)?))
}

fn handle_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = handle_state(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(state.entry.name())?))
}

fn handle_is_same_entry(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let a = match handle_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let other_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let b = match handle_state(agent, other_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let same = store.borrow().is_same_entry(&a.entry, &b.entry);
    resolved_promise(agent, Value::boolean(same))
}

// ---------------------------------------------------------------------------
// FileSystemDirectoryHandle
// ---------------------------------------------------------------------------

fn dir_get_file_handle(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dir = match dir_handle_state(agent, this) {
        Ok(d) => d,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = match to_lossy(agent, name_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let create = match read_bool_option(agent, args.get(1).copied(), "create") {
        Ok(b) => b,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    match store.borrow_mut().get_file_handle(&dir, &name, create) {
        Ok(file) => {
            let wrapped = wrap_file_handle(agent, file)?;
            resolved_promise(agent, wrapped)
        }
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn dir_get_directory_handle(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dir = match dir_handle_state(agent, this) {
        Ok(d) => d,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = match to_lossy(agent, name_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let create = match read_bool_option(agent, args.get(1).copied(), "create") {
        Ok(b) => b,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    match store.borrow_mut().get_directory_handle(&dir, &name, create) {
        Ok(sub) => {
            let wrapped = wrap_dir_handle(agent, sub)?;
            resolved_promise(agent, wrapped)
        }
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn dir_remove_entry(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dir = match dir_handle_state(agent, this) {
        Ok(d) => d,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = match to_lossy(agent, name_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let recursive = match read_bool_option(agent, args.get(1).copied(), "recursive") {
        Ok(b) => b,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    match store.borrow_mut().remove_entry(&dir, &name, recursive) {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn dir_resolve(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dir = match dir_handle_state(agent, this) {
        Ok(d) => d,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let target_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let target = match handle_state(agent, target_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    match store.borrow().resolve(&dir, &target.entry) {
        Ok(Some(segments)) => {
            let arr = agent.new_array()?;
            for (i, seg) in segments.iter().enumerate() {
                let k = agent.heap.key(&i.to_string())?;
                let v = Value::string(agent.heap.intern_str(seg)?);
                agent.create_data_property_or_throw(arr, k, v)?;
            }
            resolved_promise(agent, Value::object(arr))
        }
        Ok(None) => resolved_promise(agent, Value::NULL),
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn dir_keys(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    create_dir_iterator(agent, this, DirIterKind::Keys)
}

fn dir_values(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    create_dir_iterator(agent, this, DirIterKind::Values)
}

fn dir_entries(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    create_dir_iterator(agent, this, DirIterKind::Entries)
}

fn create_dir_iterator(agent: &mut Agent, this: Value, kind: DirIterKind) -> JsResult<Value> {
    let dir = dir_handle_state(agent, this)?;
    let (store, _) = page_opfs_and_key(agent)?;
    let items = store.borrow().entries(&dir).unwrap_or_default();
    let async_iter_proto = agent.async_iterator_prototype()?;
    let iter_obj = agent.new_host_state(
        DIR_ITER_STATE,
        async_iter_proto,
        DirIterState {
            kind,
            items,
            index: RefCell::new(0),
        },
        0,
    )?;
    define_method(agent, iter_obj, "next", dir_iter_next, 0)?;
    Ok(Value::object(iter_obj))
}

fn dir_iter_next(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a directory iterator receiver");
    };
    let Some(state) = agent.host_state::<DirIterState>(obj, DIR_ITER_STATE) else {
        return agent.type_error("expected a directory iterator receiver");
    };
    let idx = {
        let mut idx_ref = state.index.borrow_mut();
        let current = *idx_ref;
        if current < state.items.len() {
            *idx_ref = current + 1;
        }
        current
    };
    let result_obj = agent.new_object()?;
    let value_k = agent.heap.key("value")?;
    let done_k = agent.heap.key("done")?;
    if idx >= state.items.len() {
        agent.create_data_property_or_throw(result_obj, value_k, Value::UNDEFINED)?;
        agent.create_data_property_or_throw(result_obj, done_k, Value::boolean(true))?;
    } else {
        let (name, entry) = &state.items[idx];
        let val = match state.kind {
            DirIterKind::Keys => Value::string(agent.heap.intern_str(name)?),
            DirIterKind::Values => wrap_entry_handle(agent, entry.clone())?,
            DirIterKind::Entries => {
                let pair = agent.new_array()?;
                let k0 = agent.heap.key("0")?;
                let k1 = agent.heap.key("1")?;
                let name_v = Value::string(agent.heap.intern_str(name)?);
                let handle_v = wrap_entry_handle(agent, entry.clone())?;
                agent.create_data_property_or_throw(pair, k0, name_v)?;
                agent.create_data_property_or_throw(pair, k1, handle_v)?;
                Value::object(pair)
            }
        };
        agent.create_data_property_or_throw(result_obj, value_k, val)?;
        agent.create_data_property_or_throw(result_obj, done_k, Value::boolean(false))?;
    }
    resolved_promise(agent, Value::object(result_obj))
}

// ---------------------------------------------------------------------------
// FileSystemFileHandle
// ---------------------------------------------------------------------------

fn file_get_file(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let file = match file_handle_state(agent, this) {
        Ok(f) => f,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    match store.borrow().read_file(&file) {
        Ok(snapshot) => {
            let file_val = blob::file_from_bytes(
                agent,
                snapshot.bytes,
                String::new(),
                blob::FileInfo {
                    name: snapshot.name,
                    last_modified: snapshot.last_modified_ms as f64,
                },
            )?;
            resolved_promise(agent, file_val)
        }
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn file_create_writable(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let file = match file_handle_state(agent, this) {
        Ok(f) => f,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let keep_existing = match read_bool_option(agent, args.first().copied(), "keepExistingData") {
        Ok(b) => b,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    match store.borrow_mut().create_writable(&file, keep_existing) {
        Ok(stream) => {
            let proto = prototype(agent, FS_WRITABLE_STREAM)?;
            let obj = agent.new_host_state(
                FS_WRITABLE_STREAM,
                proto,
                WritableState {
                    stream: RefCell::new(stream),
                },
                0,
            )?;
            resolved_promise(agent, Value::object(obj))
        }
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn file_create_sync_access_handle(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let file = match file_handle_state(agent, this) {
        Ok(f) => f,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    match store.borrow_mut().create_sync_access_handle(&file) {
        Ok(handle) => {
            let proto = prototype(agent, FS_SYNC_HANDLE)?;
            let obj = agent.new_host_state(
                FS_SYNC_HANDLE,
                proto,
                SyncHandleState {
                    handle: RefCell::new(handle),
                },
                0,
            )?;
            resolved_promise(agent, Value::object(obj))
        }
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

// ---------------------------------------------------------------------------
// FileSystemWritableFileStream
// ---------------------------------------------------------------------------

fn writable_state(agent: &mut Agent, this: Value) -> JsResult<Rc<WritableState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a FileSystemWritableFileStream receiver");
    };
    match agent.host_state::<WritableState>(obj, FS_WRITABLE_STREAM) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a FileSystemWritableFileStream receiver"),
    }
}

fn writable_write(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = match writable_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let arg = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };

    let res = if let Some(b) = blob::find(agent, arg) {
        state.stream.borrow_mut().write(&b.bytes)
    } else if agent.is_web_buffer_source(arg) {
        match agent.web_buffer_source(arg) {
            Ok(src) => {
                let bytes = agent.web_buffer_bytes(src).to_vec();
                state.stream.borrow_mut().write(&bytes)
            }
            Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
            Err(other) => return Err(other),
        }
    } else if let Some(obj) = arg.as_object() {
        // WriteParams dictionary: { type: "write" | "seek" | "truncate", data?, position?, size? }
        let type_k = agent.heap.key("type")?;
        let type_val = match agent.get(obj, type_k) {
            Ok(v) => v,
            Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
            Err(other) => return Err(other),
        };
        let kind = match to_lossy(agent, type_val) {
            Ok(s) => s,
            Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
            Err(other) => return Err(other),
        };
        match kind.as_str() {
            "write" => {
                let pos_k = agent.heap.key("position")?;
                let pos_val = match agent.get(obj, pos_k) {
                    Ok(v) => v,
                    Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                    Err(other) => return Err(other),
                };
                if !pos_val.is_nullish() {
                    let pos = match to_non_neg_u64(agent, pos_val, "position") {
                        Ok(p) => p,
                        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                        Err(other) => return Err(other),
                    };
                    if let Err(err) = state.stream.borrow_mut().seek(pos) {
                        let v = opfs_error_to_js(agent, &err)?;
                        return rejected_promise(agent, v);
                    }
                }
                let data_k = agent.heap.key("data")?;
                let data_val = match agent.get(obj, data_k) {
                    Ok(v) => v,
                    Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                    Err(other) => return Err(other),
                };
                let bytes = match extract_write_bytes(agent, data_val) {
                    Ok(b) => b,
                    Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                    Err(other) => return Err(other),
                };
                state.stream.borrow_mut().write(&bytes)
            }
            "seek" => {
                let pos_k = agent.heap.key("position")?;
                let pos_val = match agent.get(obj, pos_k) {
                    Ok(v) => v,
                    Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                    Err(other) => return Err(other),
                };
                let pos = match to_non_neg_u64(agent, pos_val, "position") {
                    Ok(p) => p,
                    Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                    Err(other) => return Err(other),
                };
                state.stream.borrow_mut().seek(pos)
            }
            "truncate" => {
                let size_k = agent.heap.key("size")?;
                let size_val = match agent.get(obj, size_k) {
                    Ok(v) => v,
                    Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                    Err(other) => return Err(other),
                };
                let size = match to_non_neg_u64(agent, size_val, "size") {
                    Ok(s) => s,
                    Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
                    Err(other) => return Err(other),
                };
                state.stream.borrow_mut().truncate(size)
            }
            _ => {
                let err = match agent.throw(ErrorKind::TypeError, "invalid WriteParams.type") {
                    Abrupt::Throw(v) => v,
                    other => return Err(other),
                };
                return rejected_promise(agent, err);
            }
        }
    } else {
        let text = match to_lossy(agent, arg) {
            Ok(s) => s,
            Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
            Err(other) => return Err(other),
        };
        state.stream.borrow_mut().write(text.as_bytes())
    };

    match res {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn writable_seek(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = match writable_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let pos_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let pos = match to_non_neg_u64(agent, pos_val, "position") {
        Ok(p) => p,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    match state.stream.borrow_mut().seek(pos) {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn writable_truncate(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = match writable_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let size_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let size = match to_non_neg_u64(agent, size_val, "size") {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    match state.stream.borrow_mut().truncate(size) {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn writable_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = match writable_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let mut store_ref = store.borrow_mut();
    match state.stream.borrow_mut().close(&mut store_ref) {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn writable_abort(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = match writable_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let mut store_ref = store.borrow_mut();
    match state.stream.borrow_mut().abort(&mut store_ref) {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

// ---------------------------------------------------------------------------
// FileSystemSyncAccessHandle (synchronous methods)
// ---------------------------------------------------------------------------

fn sync_state(agent: &mut Agent, this: Value) -> JsResult<Rc<SyncHandleState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a FileSystemSyncAccessHandle receiver");
    };
    match agent.host_state::<SyncHandleState>(obj, FS_SYNC_HANDLE) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a FileSystemSyncAccessHandle receiver"),
    }
}

fn sync_read(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = sync_state(agent, this)?;
    let buf_val = required_arg(agent, args, 0)?;
    let at = read_at_option(agent, args.get(1).copied())?;

    let (target_buf, target_offset, max_len) = if let Some(view) = agent.web_view(buf_val) {
        (view.buffer, view.byte_offset, view.byte_length)
    } else if agent.is_array_buffer(buf_val) {
        let obj = buf_val.as_object().expect("ArrayBuffer object");
        (obj, 0, agent.web_buffer_length(obj))
    } else {
        return agent.type_error("read buffer must be an ArrayBuffer or ArrayBufferView");
    };

    let (store, _) = page_opfs_and_key(agent)?;
    let mut scratch = vec![0u8; max_len];
    let read_count = match state
        .handle
        .borrow()
        .read(&store.borrow(), &mut scratch, at)
    {
        Ok(n) => n,
        Err(err) => return Err(Abrupt::Throw(opfs_error_to_js(agent, &err)?)),
    };
    if read_count > 0 {
        let owner = agent.intrinsics.global;
        let tmp_val = agent.new_web_array_buffer(owner, &scratch[..read_count])?;
        let tmp_buf = tmp_val.as_object().expect("ArrayBuffer object");
        agent.copy_web_buffer_bytes(target_buf, target_offset, tmp_buf, 0, read_count)?;
    }
    Ok(Value::number(read_count as f64))
}

fn sync_write(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = sync_state(agent, this)?;
    let buf_val = required_arg(agent, args, 0)?;
    let at = read_at_option(agent, args.get(1).copied())?;
    let source = agent.web_buffer_source(buf_val)?;
    let bytes = agent.web_buffer_bytes(source).to_vec();
    let (store, _) = page_opfs_and_key(agent)?;
    let mut store_ref = store.borrow_mut();
    match state.handle.borrow_mut().write(&mut store_ref, &bytes, at) {
        Ok(written) => Ok(Value::number(written as f64)),
        Err(err) => {
            drop(store_ref);
            Err(Abrupt::Throw(opfs_error_to_js(agent, &err)?))
        }
    }
}

fn sync_truncate(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = sync_state(agent, this)?;
    let size_val = required_arg(agent, args, 0)?;
    let size = to_non_neg_u64(agent, size_val, "newSize")?;
    let (store, _) = page_opfs_and_key(agent)?;
    let mut store_ref = store.borrow_mut();
    match state.handle.borrow_mut().truncate(&mut store_ref, size) {
        Ok(()) => Ok(Value::UNDEFINED),
        Err(err) => {
            drop(store_ref);
            Err(Abrupt::Throw(opfs_error_to_js(agent, &err)?))
        }
    }
}

fn sync_get_size(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = sync_state(agent, this)?;
    let (store, _) = page_opfs_and_key(agent)?;
    match state.handle.borrow().get_size(&store.borrow()) {
        Ok(size) => Ok(Value::number(size as f64)),
        Err(err) => Err(Abrupt::Throw(opfs_error_to_js(agent, &err)?)),
    }
}

fn sync_flush(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = sync_state(agent, this)?;
    let (store, _) = page_opfs_and_key(agent)?;
    let mut store_ref = store.borrow_mut();
    match state.handle.borrow_mut().flush(&mut store_ref) {
        Ok(()) => Ok(Value::UNDEFINED),
        Err(err) => {
            drop(store_ref);
            Err(Abrupt::Throw(opfs_error_to_js(agent, &err)?))
        }
    }
}

fn sync_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = sync_state(agent, this)?;
    let (store, _) = page_opfs_and_key(agent)?;
    let mut store_ref = store.borrow_mut();
    match state.handle.borrow_mut().close(&mut store_ref) {
        Ok(()) => Ok(Value::UNDEFINED),
        Err(err) => {
            drop(store_ref);
            Err(Abrupt::Throw(opfs_error_to_js(agent, &err)?))
        }
    }
}

// ---------------------------------------------------------------------------
// StorageBucketManager & StorageBucket
// ---------------------------------------------------------------------------

fn buckets_open(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = match to_lossy(agent, name_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let options = match parse_bucket_options(agent, args.get(1).copied()) {
        Ok(opts) => opts,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, key) = page_opfs_and_key(agent)?;
    let now = page_now_ms(agent);
    let mut store_ref = store.borrow_mut();
    match store_ref.buckets_mut().open(&key, &name, options, now) {
        Ok(_) => {
            drop(store_ref);
            let proto = prototype(agent, STORAGE_BUCKET)?;
            let obj = agent.new_host_state(STORAGE_BUCKET, proto, BucketState { key, name }, 0)?;
            resolved_promise(agent, Value::object(obj))
        }
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn buckets_keys(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (store, key) = page_opfs_and_key(agent)?;
    let now = page_now_ms(agent);
    let names = store.borrow_mut().buckets_mut().keys(&key, now);
    let arr = agent.new_array()?;
    for (idx, name) in names.iter().enumerate() {
        let k = agent.heap.key(&idx.to_string())?;
        let v = Value::string(agent.heap.intern_str(name)?);
        agent.create_data_property_or_throw(arr, k, v)?;
    }
    resolved_promise(agent, Value::object(arr))
}

fn buckets_delete(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name_val = match required_arg(agent, args, 0) {
        Ok(v) => v,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = match to_lossy(agent, name_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, key) = page_opfs_and_key(agent)?;
    let mut store_ref = store.borrow_mut();
    match store_ref.buckets_mut().delete(&key, &name) {
        Ok(_) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn bucket_state(agent: &mut Agent, this: Value) -> JsResult<Rc<BucketState>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a StorageBucket receiver");
    };
    match agent.host_state::<BucketState>(obj, STORAGE_BUCKET) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a StorageBucket receiver"),
    }
}

fn bucket_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = bucket_state(agent, this)?;
    Ok(Value::string(agent.heap.intern_str(&b.name)?))
}

fn bucket_get_directory(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = match bucket_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let now = page_now_ms(agent);
    let mut store_ref = store.borrow_mut();
    match store_ref.buckets_mut().get_directory(&b.key, &b.name, now) {
        Ok(dir) => {
            drop(store_ref);
            let wrapped = wrap_dir_handle(agent, dir)?;
            resolved_promise(agent, wrapped)
        }
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn bucket_persisted(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = match bucket_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let now = page_now_ms(agent);
    let mut store_ref = store.borrow_mut();
    match store_ref.buckets_mut().persisted(&b.key, &b.name, now) {
        Ok(val) => resolved_promise(agent, Value::boolean(val)),
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn bucket_durability(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = match bucket_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let now = page_now_ms(agent);
    let mut store_ref = store.borrow_mut();
    match store_ref.buckets_mut().durability(&b.key, &b.name, now) {
        Ok(d) => {
            drop(store_ref);
            let s = Value::string(agent.heap.intern_str(d.as_str())?);
            resolved_promise(agent, s)
        }
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn bucket_expires(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = match bucket_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let now = page_now_ms(agent);
    let mut store_ref = store.borrow_mut();
    match store_ref.buckets_mut().expires(&b.key, &b.name, now) {
        Ok(Some(ts)) => resolved_promise(agent, Value::number(ts as f64)),
        Ok(None) => resolved_promise(agent, Value::NULL),
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

fn bucket_estimate(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let b = match bucket_state(agent, this) {
        Ok(s) => s,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (store, _) = page_opfs_and_key(agent)?;
    let now = page_now_ms(agent);
    let mut store_ref = store.borrow_mut();
    match store_ref.buckets_mut().estimate(&b.key, &b.name, now) {
        Ok((usage, quota)) => {
            drop(store_ref);
            let obj = agent.new_object()?;
            let uk = agent.heap.key("usage")?;
            let qk = agent.heap.key("quota")?;
            agent.create_data_property_or_throw(obj, uk, Value::number(usage as f64))?;
            agent.create_data_property_or_throw(obj, qk, Value::number(quota as f64))?;
            resolved_promise(agent, Value::object(obj))
        }
        Err(err) => {
            drop(store_ref);
            let v = opfs_error_to_js(agent, &err)?;
            rejected_promise(agent, v)
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn wrap_dir_handle(agent: &mut Agent, dir: OpfsDirHandle) -> JsResult<Value> {
    let proto = prototype(agent, FS_DIR_HANDLE)?;
    let obj = agent.new_host_state(
        FS_HANDLE,
        proto,
        HandleState {
            entry: OpfsEntry::Directory(dir),
        },
        0,
    )?;
    Ok(Value::object(obj))
}

fn wrap_file_handle(agent: &mut Agent, file: OpfsFileHandle) -> JsResult<Value> {
    let proto = prototype(agent, FS_FILE_HANDLE)?;
    let obj = agent.new_host_state(
        FS_HANDLE,
        proto,
        HandleState {
            entry: OpfsEntry::File(file),
        },
        0,
    )?;
    Ok(Value::object(obj))
}

fn wrap_entry_handle(agent: &mut Agent, entry: OpfsEntry) -> JsResult<Value> {
    match entry {
        OpfsEntry::File(f) => wrap_file_handle(agent, f),
        OpfsEntry::Directory(d) => wrap_dir_handle(agent, d),
    }
}

fn resolved_promise(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.resolve_host_promise(p, value)?;
    Ok(Value::object(p))
}

fn rejected_promise(agent: &mut Agent, reason: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.reject_host_promise(p, reason);
    Ok(Value::object(p))
}

fn opfs_error_to_js(agent: &mut Agent, err: &OpfsError) -> JsResult<Value> {
    match err {
        OpfsError::InvalidName(msg) => match agent.throw(ErrorKind::TypeError, msg) {
            Abrupt::Throw(v) => Ok(v),
            other => Err(other),
        },
        OpfsError::NotFound(msg) => dom_exception::new(agent, "NotFoundError", msg),
        OpfsError::TypeMismatch(msg) => dom_exception::new(agent, "TypeMismatchError", msg),
        OpfsError::InvalidModification(msg) => {
            dom_exception::new(agent, "InvalidModificationError", msg)
        }
        OpfsError::NoModificationAllowed(msg) => {
            dom_exception::new(agent, "NoModificationAllowedError", msg)
        }
        OpfsError::InvalidState(msg) => dom_exception::new(agent, "InvalidStateError", msg),
        OpfsError::QuotaExceeded => {
            dom_exception::new(agent, "QuotaExceededError", "storage quota exceeded")
        }
        OpfsError::SecurityError(msg) => dom_exception::new(agent, "SecurityError", msg),
    }
}

fn read_bool_option(agent: &mut Agent, opts: Option<Value>, field: &str) -> JsResult<bool> {
    let Some(val) = opts else {
        return Ok(false);
    };
    if val.is_nullish() {
        return Ok(false);
    }
    let Some(obj) = val.as_object() else {
        return agent.type_error("options must be an object");
    };
    let k = agent.heap.key(field)?;
    let v = agent.get(obj, k)?;
    Ok(v != Value::UNDEFINED && agent.to_boolean(v))
}

fn read_at_option(agent: &mut Agent, opts: Option<Value>) -> JsResult<u64> {
    let Some(val) = opts else {
        return Ok(0);
    };
    if val.is_nullish() {
        return Ok(0);
    }
    let Some(obj) = val.as_object() else {
        return agent.type_error("FileSystemReadWriteOptions must be an object");
    };
    let k = agent.heap.key("at")?;
    let v = agent.get(obj, k)?;
    if v == Value::UNDEFINED {
        return Ok(0);
    }
    to_non_neg_u64(agent, v, "at")
}

fn parse_bucket_options(agent: &mut Agent, opts: Option<Value>) -> JsResult<StorageBucketOptions> {
    let mut out = StorageBucketOptions::default();
    let Some(val) = opts else {
        return Ok(out);
    };
    if val.is_nullish() {
        return Ok(out);
    }
    let Some(obj) = val.as_object() else {
        return agent.type_error("StorageBucketOptions must be an object");
    };
    let persisted_k = agent.heap.key("persisted")?;
    let persisted_v = agent.get(obj, persisted_k)?;
    if persisted_v != Value::UNDEFINED {
        out.persisted = agent.to_boolean(persisted_v);
    }
    let durability_k = agent.heap.key("durability")?;
    let durability_v = agent.get(obj, durability_k)?;
    if durability_v != Value::UNDEFINED {
        let s = to_lossy(agent, durability_v)?;
        out.durability = match s.as_str() {
            "strict" => StorageBucketDurability::Strict,
            "relaxed" => StorageBucketDurability::Relaxed,
            _ => return agent.type_error("invalid StorageBucketOptions.durability"),
        };
    }
    let quota_k = agent.heap.key("quota")?;
    let quota_v = agent.get(obj, quota_k)?;
    if !quota_v.is_nullish() {
        out.quota = Some(to_non_neg_u64(agent, quota_v, "quota")?);
    }
    let expires_k = agent.heap.key("expires")?;
    let expires_v = agent.get(obj, expires_k)?;
    if !expires_v.is_nullish() {
        out.expires = Some(to_non_neg_u64(agent, expires_v, "expires")?);
    }
    Ok(out)
}

fn extract_write_bytes(agent: &mut Agent, data: Value) -> JsResult<Vec<u8>> {
    if let Some(b) = blob::find(agent, data) {
        return Ok(b.bytes.clone());
    }
    if agent.is_web_buffer_source(data) {
        let src = agent.web_buffer_source(data)?;
        return Ok(agent.web_buffer_bytes(src).to_vec());
    }
    if data.is_nullish() {
        return agent.type_error("WriteParams.data is required for type 'write'");
    }
    Ok(to_lossy(agent, data)?.into_bytes())
}

fn to_non_neg_u64(agent: &mut Agent, val: Value, name: &str) -> JsResult<u64> {
    let n = agent.to_number(val)?;
    if !n.is_finite() || n < 0.0 {
        return agent.type_error(&format!("{name} must be a non-negative finite number"));
    }
    Ok(n.trunc() as u64)
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}
