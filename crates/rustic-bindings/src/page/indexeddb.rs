//! W3C Indexed Database API 3.0 DOM/JS bindings (`window.indexedDB`,
//! `IDBFactory`, `IDBRequest`, `IDBOpenDBRequest`, `IDBDatabase`,
//! `IDBTransaction`, `IDBObjectStore`, `IDBIndex`, `IDBCursor`,
//! `IDBCursorWithValue`, `IDBKeyRange`, `IDBVersionChangeEvent`).
//!
//! Backed by [`rustic_storage::idb::IdbEngine`] partitioned by
//! [`rustic_storage::StorageKey`] and bridged to JavaScript values via
//! [`rustic_js::runtime::Serialized::encode_binary`] /
//! [`rustic_js::runtime::Serialized::decode_binary`] (RSCL v1).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use rustic_js::runtime::{
    Abrupt, Agent, JsResult, JsStr, NativeFn, ObjectId, PropertyDescriptor, PropertyKey,
    Serialized, Value,
};
use rustic_storage::idb::{
    ConnectionId, CursorDirection, CursorId, CursorRecord, DatabaseSchema, IdbError, IdbKey,
    IdbKeyRange, IdbValue, IndexOptions, KeyPath, MAX_KEY_DEPTH, ObjectStoreOptions,
    TransactionDurability, TransactionId, TransactionMode, TransactionOptions,
    check_key_could_be_injected, evaluate_key_path, extract_index_keys, inject_key_into_value,
    is_valid_single_key_path, next_generated_key, parse_key_path_segments, update_key_generator,
};
use rustic_storage::{Profile, StorageKey};

use super::events::{self, define_method};
use super::structured_clone;
use super::{illegal_constructor, install_interface, page_profile, prototype, with_page};
use crate::dom_exception;
use crate::webidl::{
    DomStringConversion, IntegerConversion, from_dom_units, to_dom_string, to_unsigned_long,
};

/// Maximum RSCL v1 encoded value size accepted by IndexedDB bindings (32 MiB).
pub(super) const MAX_IDB_VALUE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum object nesting depth when extracting `IdbValue` for keyPath/index evaluation.
const MAX_EXTRACT_DEPTH: usize = 64;

const IDB_FACTORY: &str = "IDBFactory";
const IDB_REQUEST: &str = "IDBRequest";
const IDB_OPEN_DB_REQUEST: &str = "IDBOpenDBRequest";
const IDB_DATABASE: &str = "IDBDatabase";
const IDB_TRANSACTION: &str = "IDBTransaction";
const IDB_OBJECT_STORE: &str = "IDBObjectStore";
const IDB_INDEX: &str = "IDBIndex";
const IDB_CURSOR: &str = "IDBCursor";
const IDB_CURSOR_WITH_VALUE: &str = "IDBCursorWithValue";
const IDB_KEY_RANGE: &str = "IDBKeyRange";
const IDB_VERSION_CHANGE_EVENT: &str = "IDBVersionChangeEvent";

type IdbTask = Box<dyn FnOnce(&mut Agent) -> JsResult<()>>;

/// Per-page IndexedDB binding state.
#[derive(Default)]
pub(super) struct IdbState {
    factory: RefCell<Option<(Value, rustic_js::runtime::HostRoot)>>,
    task_runner: RefCell<Option<(Value, rustic_js::runtime::HostRoot)>>,
    tasks: RefCell<std::collections::VecDeque<IdbTask>>,
    key_ranges: RefCell<HashMap<ObjectId, IdbKeyRange>>,
    version_events: RefCell<HashMap<ObjectId, (u64, Option<u64>)>>,
    requests: RefCell<HashMap<ObjectId, RequestRecord>>,
    databases: RefCell<HashMap<ObjectId, DatabaseRecord>>,
    transactions: RefCell<HashMap<ObjectId, TransactionRecord>>,
    stores: RefCell<HashMap<ObjectId, StoreHandle>>,
    indexes: RefCell<HashMap<ObjectId, IndexHandle>>,
    cursors: RefCell<HashMap<ObjectId, CursorHandle>>,
    handlers: RefCell<HashMap<(ObjectId, &'static str), Value>>,
}

impl std::fmt::Debug for IdbState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdbState")
            .field("pending_tasks", &self.tasks.borrow().len())
            .field("databases", &self.databases.borrow().len())
            .field("transactions", &self.transactions.borrow().len())
            .finish()
    }
}

fn schedule_idb_task<F>(agent: &mut Agent, task: F) -> JsResult<()>
where
    F: FnOnce(&mut Agent) -> JsResult<()> + 'static,
{
    let runner = with_page(agent, |agent, page| {
        page.indexeddb.tasks.borrow_mut().push_back(Box::new(task));
        if let Some((runner, _)) = page.indexeddb.task_runner.borrow().as_ref() {
            return Ok(*runner);
        }
        let f = Value::object(agent.new_native_function(run_idb_task, "idbTask", 0)?);
        let root = agent.root(f)?;
        *page.indexeddb.task_runner.borrow_mut() = Some((f, root));
        Ok(f)
    })?;
    agent.enqueue_microtask(runner, Value::UNDEFINED)?;
    Ok(())
}

fn run_idb_task(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let task = with_page(agent, |_, page| {
        Ok(page.indexeddb.tasks.borrow_mut().pop_front())
    })?;
    if let Some(f) = task {
        f(agent)?;
    }
    Ok(Value::UNDEFINED)
}

fn to_units(agent: &mut Agent, value: Value) -> JsResult<Vec<u16>> {
    Ok(to_dom_string(agent, value, DomStringConversion::Default)?
        .as_units()
        .to_vec())
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}

fn value_to_bool(agent: &Agent, value: Value) -> bool {
    if value.is_nullish() || value == Value::FALSE {
        return false;
    }
    if value == Value::TRUE {
        return true;
    }
    if let Some(n) = value.as_number() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(s) = value.as_string() {
        return !agent.heap.string(s).is_empty();
    }
    true
}

#[derive(Clone, Debug)]
struct RequestRecord {
    result: Value,
    error: Value,
    source: Value,
    transaction: Value,
    done: bool,
}

#[derive(Clone, Debug)]
struct DatabaseRecord {
    profile: Rc<RefCell<Profile>>,
    storage_key: StorageKey,
    connection_id: ConnectionId,
    name: Vec<u16>,
    version: u64,
    schema: DatabaseSchema,
    closed: bool,
}

#[derive(Clone, Debug)]
struct TransactionRecord {
    profile: Rc<RefCell<Profile>>,
    tx_id: TransactionId,
    db_obj: Value,
    db_id: ObjectId,
    mode: TransactionMode,
    durability: TransactionDurability,
    store_names: Vec<Vec<u16>>,
    schema: DatabaseSchema,
    error: Value,
    state: TxState,
    pending_requests: usize,
    commit_scheduled: bool,
    /// Local key-generator mirrors for stores with inline keyPath + autoIncrement.
    key_generators: HashMap<Vec<u16>, u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TxState {
    Active,
    Committed,
    Aborted,
}

#[derive(Clone, Debug)]
struct StoreHandle {
    tx_obj: Value,
    tx_id: ObjectId,
    name: Vec<u16>,
}

#[derive(Clone, Debug)]
struct IndexHandle {
    store_obj: Value,
    tx_id: ObjectId,
    store_name: Vec<u16>,
    index_name: Vec<u16>,
}

#[derive(Clone, Debug)]
struct CursorHandle {
    tx_id: ObjectId,
    cursor_id: CursorId,
    source: Value,
    request: Value,
    direction: CursorDirection,
    keys_only: bool,
    current: Option<CursorRecord>,
    got_value: bool,
}

/// Install all IndexedDB interfaces and `window.indexedDB`.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_key_range(agent)?;
    install_version_change_event(agent)?;
    install_request(agent)?;
    install_open_db_request(agent)?;
    install_database(agent)?;
    install_transaction(agent)?;
    install_object_store(agent)?;
    install_index(agent)?;
    install_cursor(agent)?;
    install_factory(agent)?;

    let global = agent.intrinsics.global;
    let get = Value::object(agent.new_native_function(indexed_db_getter, "get indexedDB", 0)?);
    let key = agent.heap.key("indexedDB")?;
    agent.define_property_or_throw(
        global,
        key,
        PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
    )
}

/// Return the page's `IDBFactory` object (also reusable by Worker globals).
pub(super) fn indexed_db_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let _ = page_profile(agent)?;
    with_page(agent, |agent, page| {
        if let Some((factory, _)) = page.indexeddb.factory.borrow().as_ref() {
            return Ok(*factory);
        }
        let proto = prototype(agent, IDB_FACTORY)?;
        let factory = Value::object(agent.new_object_with(Some(proto))?);
        let root = agent.root(factory)?;
        *page.indexeddb.factory.borrow_mut() = Some((factory, root));
        Ok(factory)
    })
}

fn idb_error_to_dom_exception(agent: &mut Agent, err: &IdbError) -> JsResult<Value> {
    let (name, msg) = match err {
        IdbError::DataError(m) => ("DataError", m.as_str()),
        IdbError::SyntaxError(m) => ("SyntaxError", m.as_str()),
        IdbError::ConstraintError(m) => ("ConstraintError", m.as_str()),
        IdbError::NotFoundError(m) => ("NotFoundError", m.as_str()),
        IdbError::InvalidStateError(m) => ("InvalidStateError", m.as_str()),
        IdbError::InvalidAccessError(m) => ("InvalidAccessError", m.as_str()),
        IdbError::ReadOnlyError(m) => ("ReadOnlyError", m.as_str()),
        IdbError::AbortError(m) => ("AbortError", m.as_str()),
        IdbError::VersionError(m) => ("VersionError", m.as_str()),
        IdbError::QuotaExceeded => ("QuotaExceededError", "storage quota exceeded"),
        IdbError::TransactionConflict(m) => ("TransactionInactiveError", m.as_str()),
        IdbError::Io(m) => ("UnknownError", m.as_str()),
    };
    dom_exception::new(agent, name, msg)
}

fn throw_dom_exception(agent: &mut Agent, name: &str, msg: &str) -> Abrupt {
    match dom_exception::new(agent, name, msg) {
        Ok(ex) => Abrupt::Throw(ex),
        Err(abrupt) => abrupt,
    }
}

fn throw_idb_error(agent: &mut Agent, err: &IdbError) -> Abrupt {
    match idb_error_to_dom_exception(agent, err) {
        Ok(ex) => Abrupt::Throw(ex),
        Err(abrupt) => abrupt,
    }
}

// ---------------------------------------------------------------------------
// Event handler attribute helper (works for all IDB on* properties)
// ---------------------------------------------------------------------------

fn define_on_handler(
    agent: &mut Agent,
    proto: ObjectId,
    event_name: &'static str,
    getter: NativeFn,
    setter: NativeFn,
) -> JsResult<()> {
    let prop = format!("on{event_name}");
    let get = Value::object(agent.new_native_function(getter, &format!("get {prop}"), 0)?);
    let set = Value::object(agent.new_native_function(setter, &format!("set {prop}"), 1)?);
    let key = agent.heap.key(&prop)?;
    agent.define_property_or_throw(
        proto,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

fn get_handler(agent: &mut Agent, this: Value, event_name: &'static str) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("invalid receiver");
    };
    with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .handlers
            .borrow()
            .get(&(obj, event_name))
            .copied()
            .unwrap_or(Value::NULL))
    })
}

fn set_handler(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
    event_name: &'static str,
) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("invalid receiver");
    };
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let stored = if agent.is_callable(val) {
        val
    } else {
        Value::NULL
    };
    with_page(agent, |_, page| {
        let mut map = page.indexeddb.handlers.borrow_mut();
        if stored == Value::NULL {
            map.remove(&(obj, event_name));
        } else {
            map.insert((obj, event_name), stored);
        }
        Ok(Value::UNDEFINED)
    })
}

/// Dispatch an event on an IDB EventTarget: invokes `on<event_name>` handler
/// (if set) AND dispatches through DOM `EventTarget` listeners.
fn dispatch_idb_event(
    agent: &mut Agent,
    target: Value,
    event_name: &'static str,
    event: Value,
) -> JsResult<()> {
    // Set `target` / `currentTarget` via EventTarget dispatch; invoke on* handler
    // as well so both `req.onsuccess = fn` and `req.addEventListener('success', fn)` run.
    let handler = target.as_object().and_then(|obj| {
        with_page(agent, |_, page| {
            Ok(page
                .indexeddb
                .handlers
                .borrow()
                .get(&(obj, event_name))
                .copied())
        })
        .ok()
        .flatten()
    });
    if let Some(cb) = handler {
        if agent.is_callable(cb) {
            // Set event.target before invoking on* handler so `e.target.result` works.
            let target_key = agent.heap.key("target")?;
            if let Some(ev_obj) = event.as_object() {
                let _ = agent.define_property_or_throw(
                    ev_obj,
                    target_key,
                    PropertyDescriptor::data_with(target, false, true, true),
                );
            }
            let _ = agent.call(cb, target, &[event]);
        }
    }
    let _ = events::fire_at(agent, target, event);
    Ok(())
}

macro_rules! on_handler_fns {
    ($get:ident, $set:ident, $event:expr) => {
        fn $get(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
            get_handler(agent, this, $event)
        }
        fn $set(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
            set_handler(agent, this, args, $event)
        }
    };
}

on_handler_fns!(get_onsuccess, set_onsuccess, "success");
on_handler_fns!(get_onerror, set_onerror, "error");
on_handler_fns!(get_onblocked, set_onblocked, "blocked");
on_handler_fns!(get_onupgradeneeded, set_onupgradeneeded, "upgradeneeded");
on_handler_fns!(get_onabort, set_onabort, "abort");
on_handler_fns!(get_onclose, set_onclose, "close");
on_handler_fns!(get_onversionchange, set_onversionchange, "versionchange");
on_handler_fns!(get_oncomplete, set_oncomplete, "complete");

// ---------------------------------------------------------------------------
// DOMStringList helper (array with `.contains(name)` and `.item(i)`)
// ---------------------------------------------------------------------------

fn make_dom_string_list(agent: &mut Agent, names: &[Vec<u16>]) -> JsResult<Value> {
    let arr = agent.new_array()?;
    for (idx, name) in names.iter().enumerate() {
        let s = from_dom_units(agent, name)?;
        let key = PropertyKey::Index(u32::try_from(idx).unwrap_or(u32::MAX));
        agent.create_data_property_or_throw(arr, key, s)?;
    }
    define_method(agent, arr, "contains", dom_string_list_contains, 1)?;
    define_method(agent, arr, "item", dom_string_list_item, 1)?;
    Ok(Value::object(arr))
}

fn dom_string_list_contains(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return Ok(Value::boolean(false));
    };
    let needle = to_dom_string(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        DomStringConversion::Default,
    )?;
    let len_key = agent.heap.key("length")?;
    let len = agent.get(obj, len_key)?.as_number().unwrap_or(0.0) as u32;
    for i in 0..len {
        let val = agent.get(obj, PropertyKey::Index(i))?;
        if let Some(sid) = val.as_string() {
            if agent.heap.string(sid).to_units() == needle.as_units() {
                return Ok(Value::boolean(true));
            }
        }
    }
    Ok(Value::boolean(false))
}

fn dom_string_list_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return Ok(Value::NULL);
    };
    let idx = to_unsigned_long(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        IntegerConversion::Wrap,
    )?;
    let len_key = agent.heap.key("length")?;
    let len = agent.get(obj, len_key)?.as_number().unwrap_or(0.0) as u32;
    if idx >= len {
        return Ok(Value::NULL);
    }
    agent.get(obj, PropertyKey::Index(idx))
}

// ---------------------------------------------------------------------------
// JS Value <-> IdbKey, IdbValue, and RSCL v1 binary bridge
// ---------------------------------------------------------------------------

fn js_value_to_key(agent: &mut Agent, value: Value) -> JsResult<IdbKey> {
    let mut seen = HashSet::new();
    js_value_to_key_inner(agent, value, 0, &mut seen)
}

fn js_value_to_key_inner(
    agent: &mut Agent,
    value: Value,
    depth: usize,
    seen: &mut HashSet<ObjectId>,
) -> JsResult<IdbKey> {
    if depth >= MAX_KEY_DEPTH {
        return Err(throw_dom_exception(
            agent,
            "DataError",
            "IndexedDB key nesting depth exceeded",
        ));
    }
    if let Some(n) = value.as_number() {
        if n.is_nan() {
            return Err(throw_dom_exception(
                agent,
                "DataError",
                "NaN is not a valid IndexedDB key",
            ));
        }
        return IdbKey::number(n).map_err(|e| throw_idb_error(agent, &e));
    }
    if let Some(sid) = value.as_string() {
        return Ok(IdbKey::String(agent.heap.string(sid).to_units()));
    }
    let Some(obj) = value.as_object() else {
        return Err(throw_dom_exception(
            agent,
            "DataError",
            "value is not a valid IndexedDB key",
        ));
    };

    // Date check via Date constructor `instanceof` or Date.prototype.getTime.
    if let Some(ms) = try_date_ms(agent, value)? {
        if ms.is_nan() {
            return Err(throw_dom_exception(
                agent,
                "DataError",
                "invalid Date is not a valid IndexedDB key",
            ));
        }
        return IdbKey::date(ms).map_err(|e| throw_idb_error(agent, &e));
    }

    // Binary check: ArrayBuffer or ArrayBufferView (TypedArray / DataView).
    if let Some(bytes) = try_binary_bytes(agent, value)? {
        return Ok(IdbKey::Binary(bytes));
    }

    // Array check.
    if is_js_array(agent, value)? {
        if !seen.insert(obj) {
            return Err(throw_dom_exception(
                agent,
                "DataError",
                "cyclic array is not a valid IndexedDB key",
            ));
        }
        let len_key = agent.heap.key("length")?;
        let len = agent.get(obj, len_key)?.as_number().unwrap_or(0.0);
        if !len.is_finite() || len < 0.0 || len > 65_536.0 {
            seen.remove(&obj);
            return Err(throw_dom_exception(
                agent,
                "DataError",
                "array key length out of bounds",
            ));
        }
        let count = len as u32;
        let mut items = Vec::with_capacity(count.min(64) as usize);
        for i in 0..count {
            let pk = PropertyKey::Index(i);
            if !agent.has_property(obj, pk)? {
                seen.remove(&obj);
                return Err(throw_dom_exception(
                    agent,
                    "DataError",
                    "sparse array is not a valid IndexedDB key",
                ));
            }
            let elem = agent.get(obj, pk)?;
            match js_value_to_key_inner(agent, elem, depth + 1, seen) {
                Ok(k) => items.push(k),
                Err(e) => {
                    seen.remove(&obj);
                    return Err(e);
                }
            }
        }
        seen.remove(&obj);
        return IdbKey::array(items).map_err(|e| throw_idb_error(agent, &e));
    }

    Err(throw_dom_exception(
        agent,
        "DataError",
        "object is not a valid IndexedDB key",
    ))
}

fn try_date_ms(agent: &mut Agent, value: Value) -> JsResult<Option<f64>> {
    let global = agent.intrinsics.global;
    let date_key = agent.heap.key("Date")?;
    let date_ctor = agent.get(global, date_key)?;
    if let Some(ctor_obj) = date_ctor.as_object() {
        let proto_key = agent.heap.key("prototype")?;
        let date_proto = agent.get(ctor_obj, proto_key)?;
        if is_instance_of_proto(agent, value, date_proto)? {
            let get_time_key = agent.heap.key("getTime")?;
            if let Some(dp_obj) = date_proto.as_object() {
                let get_time = agent.get(dp_obj, get_time_key)?;
                let ms = agent.call(get_time, value, &[])?;
                return Ok(ms.as_number());
            }
        }
    }
    Ok(None)
}

fn try_binary_bytes(agent: &mut Agent, value: Value) -> JsResult<Option<Vec<u8>>> {
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    if let Some(bytes) = agent.array_buffer_bytes(obj) {
        return Ok(Some(bytes.to_vec()));
    }
    // Check ArrayBuffer.isView(value).
    let global = agent.intrinsics.global;
    let ab_key = agent.heap.key("ArrayBuffer")?;
    if let Some(ab_ctor) = agent.get(global, ab_key)?.as_object() {
        let is_view_key = agent.heap.key("isView")?;
        let is_view_fn = agent.get(ab_ctor, is_view_key)?;
        if agent.is_callable(is_view_fn) {
            let is_view = agent.call(is_view_fn, Value::object(ab_ctor), &[value])?;
            if is_view == Value::TRUE {
                let buf_key = agent.heap.key("buffer")?;
                let off_key = agent.heap.key("byteOffset")?;
                let len_key = agent.heap.key("byteLength")?;
                let buf_val = agent.get(obj, buf_key)?;
                let offset = agent.get(obj, off_key)?.as_number().unwrap_or(0.0) as usize;
                let len = agent.get(obj, len_key)?.as_number().unwrap_or(0.0) as usize;
                if let Some(buf_obj) = buf_val.as_object() {
                    if let Some(all) = agent.array_buffer_bytes(buf_obj) {
                        let end = offset.saturating_add(len).min(all.len());
                        return Ok(Some(all[offset.min(end)..end].to_vec()));
                    }
                }
            }
        }
    }
    Ok(None)
}

fn is_js_array(agent: &mut Agent, value: Value) -> JsResult<bool> {
    let global = agent.intrinsics.global;
    let arr_key = agent.heap.key("Array")?;
    if let Some(arr_ctor) = agent.get(global, arr_key)?.as_object() {
        let is_arr_key = agent.heap.key("isArray")?;
        let is_arr = agent.get(arr_ctor, is_arr_key)?;
        if agent.is_callable(is_arr) {
            return Ok(agent.call(is_arr, Value::object(arr_ctor), &[value])? == Value::TRUE);
        }
    }
    Ok(false)
}

fn is_instance_of_proto(agent: &mut Agent, value: Value, target_proto: Value) -> JsResult<bool> {
    let Some(target) = target_proto.as_object() else {
        return Ok(false);
    };
    let mut current = value.as_object();
    let mut hops = 0usize;
    while let Some(obj) = current {
        if hops > 64 {
            break;
        }
        hops += 1;
        let proto = agent.get_prototype_of(obj)?;
        if proto == Some(target) {
            return Ok(true);
        }
        current = proto;
    }
    Ok(false)
}

fn key_to_js_value(agent: &mut Agent, key: &IdbKey) -> JsResult<Value> {
    match key {
        IdbKey::Number(n) => Ok(Value::number(*n)),
        IdbKey::Date(ms) => {
            let global = agent.intrinsics.global;
            let date_key = agent.heap.key("Date")?;
            let date_ctor = agent.get(global, date_key)?;
            agent.construct(date_ctor, &[Value::number(*ms)])
        }
        IdbKey::String(units) => from_dom_units(agent, units),
        IdbKey::Binary(bytes) => {
            let global = agent.intrinsics.global;
            agent.new_web_array_buffer(global, bytes)
        }
        IdbKey::Array(items) => {
            let arr = agent.new_array()?;
            for (idx, item) in items.iter().enumerate() {
                let v = key_to_js_value(agent, item)?;
                agent.create_data_property_or_throw(
                    arr,
                    PropertyKey::Index(u32::try_from(idx).unwrap_or(u32::MAX)),
                    v,
                )?;
            }
            Ok(Value::object(arr))
        }
    }
}

/// Convert a JS value into an `IdbValue` tree (bounded depth, cycle-safe) for
/// `evaluate_key_path` / `extract_index_keys` / `check_key_could_be_injected`.
fn js_value_to_idb_value(agent: &mut Agent, value: Value) -> JsResult<IdbValue> {
    let mut active = HashSet::new();
    js_value_to_idb_value_inner(agent, value, 0, &mut active)
}

fn js_value_to_idb_value_inner(
    agent: &mut Agent,
    value: Value,
    depth: usize,
    active: &mut HashSet<ObjectId>,
) -> JsResult<IdbValue> {
    if depth >= MAX_EXTRACT_DEPTH {
        return Ok(IdbValue::Undefined);
    }
    if value == Value::UNDEFINED {
        return Ok(IdbValue::Undefined);
    }
    if value == Value::NULL {
        return Ok(IdbValue::Null);
    }
    if value == Value::TRUE {
        return Ok(IdbValue::Bool(true));
    }
    if value == Value::FALSE {
        return Ok(IdbValue::Bool(false));
    }
    if let Some(n) = value.as_number() {
        return Ok(IdbValue::Number(n));
    }
    if let Some(sid) = value.as_string() {
        return Ok(IdbValue::String(agent.heap.string(sid).to_units()));
    }
    let Some(obj) = value.as_object() else {
        return Ok(IdbValue::Undefined);
    };
    if let Some(ms) = try_date_ms(agent, value)? {
        return Ok(IdbValue::Date(ms));
    }
    if let Some(bytes) = try_binary_bytes(agent, value)? {
        return Ok(IdbValue::Binary(bytes));
    }
    if !active.insert(obj) {
        return Ok(IdbValue::CycleRef(0));
    }
    let result = if is_js_array(agent, value)? {
        let len_key = agent.heap.key("length")?;
        let len = agent
            .get(obj, len_key)?
            .as_number()
            .unwrap_or(0.0)
            .min(4096.0) as u32;
        let mut items = Vec::with_capacity(len.min(64) as usize);
        for i in 0..len {
            let pk = PropertyKey::Index(i);
            if agent.has_property(obj, pk)? {
                let elem = agent.get(obj, pk)?;
                items.push(js_value_to_idb_value_inner(agent, elem, depth + 1, active)?);
            } else {
                items.push(IdbValue::Undefined);
            }
        }
        IdbValue::Array(items)
    } else {
        let keys = agent.own_property_keys(obj)?;
        let mut map = BTreeMap::new();
        for key in keys.into_iter().take(1024) {
            let name_units = match key {
                PropertyKey::String(sid) => agent.heap.string(sid).to_units(),
                PropertyKey::Index(i) => i.to_string().encode_utf16().collect(),
                PropertyKey::Symbol(_) => continue,
            };
            let prop_val = agent.get(obj, key)?;
            let child = js_value_to_idb_value_inner(agent, prop_val, depth + 1, active)?;
            map.insert(name_units, child);
        }
        IdbValue::Object(map)
    };
    active.remove(&obj);
    Ok(result)
}

/// Inject a generated numeric key into a cloned JS object along a single keyPath.
fn inject_key_into_js_object(
    agent: &mut Agent,
    target: Value,
    key_path: &[u16],
    key_num: u64,
) -> JsResult<()> {
    let segments = parse_key_path_segments(key_path).map_err(|e| throw_idb_error(agent, &e))?;
    if segments.is_empty() {
        return Err(throw_dom_exception(
            agent,
            "DataError",
            "cannot inject key into empty key path",
        ));
    }
    let Some(mut current) = target.as_object() else {
        return Err(throw_dom_exception(
            agent,
            "DataError",
            "cannot inject key into non-object value",
        ));
    };
    for seg in &segments[..segments.len() - 1] {
        let s = agent.heap.alloc_string(JsStr::from_units(seg))?;
        let pk = PropertyKey::String(s);
        let existing = agent.get(current, pk)?;
        if existing == Value::UNDEFINED {
            let next_obj = agent.new_object()?;
            agent.create_data_property_or_throw(current, pk, Value::object(next_obj))?;
            current = next_obj;
        } else if let Some(next_obj) = existing.as_object() {
            current = next_obj;
        } else {
            return Err(throw_dom_exception(
                agent,
                "DataError",
                "intermediate keyPath segment is not an object",
            ));
        }
    }
    let last = &segments[segments.len() - 1];
    let s = agent.heap.alloc_string(JsStr::from_units(last))?;
    agent.create_data_property_or_throw(
        current,
        PropertyKey::String(s),
        Value::number(key_num as f64),
    )?;
    Ok(())
}

/// Structured-clone a JS value into RSCL v1 wire bytes.
fn encode_js_value(agent: &mut Agent, value: Value) -> JsResult<Vec<u8>> {
    let serialized = structured_clone::serialize_with_transfer(agent, value, &[])?;
    serialized
        .value
        .encode_binary(MAX_IDB_VALUE_BYTES)
        .map_err(|e| {
            throw_dom_exception(
                agent,
                "DataCloneError",
                &format!("RSCL encode failed: {e:?}"),
            )
        })
}

/// Decode RSCL v1 wire bytes back into a fresh JS value.
fn decode_js_value(agent: &mut Agent, bytes: &[u8]) -> JsResult<Value> {
    let serialized = Serialized::decode_binary(bytes, MAX_IDB_VALUE_BYTES).map_err(|e| {
        throw_dom_exception(agent, "DataError", &format!("RSCL decode failed: {e:?}"))
    })?;
    let (val, _) = structured_clone::deserialize_with_transfer(agent, &serialized, Vec::new())?;
    Ok(val)
}

/// Parse an optional JS query (undefined/null => None, IDBKeyRange => Some(range), key => Some(only(key))).
fn js_query_to_range(agent: &mut Agent, query: Value) -> JsResult<Option<IdbKeyRange>> {
    if query.is_nullish() {
        return Ok(None);
    }
    if let Some(obj) = query.as_object() {
        let existing = with_page(agent, |_, page| {
            Ok(page.indexeddb.key_ranges.borrow().get(&obj).cloned())
        })?;
        if let Some(range) = existing {
            return Ok(Some(range));
        }
    }
    let key = js_value_to_key(agent, query)?;
    let range = IdbKeyRange::only(key).map_err(|e| throw_idb_error(agent, &e))?;
    Ok(Some(range))
}

fn parse_key_path_arg(agent: &mut Agent, value: Value) -> JsResult<KeyPath> {
    if is_js_array(agent, value)? {
        let Some(obj) = value.as_object() else {
            return Err(throw_dom_exception(agent, "SyntaxError", "invalid keyPath"));
        };
        let len_key = agent.heap.key("length")?;
        let len = agent.get(obj, len_key)?.as_number().unwrap_or(0.0) as u32;
        if len == 0 {
            return Err(throw_dom_exception(
                agent,
                "SyntaxError",
                "array keyPath must not be empty",
            ));
        }
        let mut paths = Vec::with_capacity(len.min(64) as usize);
        for i in 0..len {
            let item = agent.get(obj, PropertyKey::Index(i))?;
            let units = to_units(agent, item)?;
            if !is_valid_single_key_path(&units) {
                return Err(throw_dom_exception(
                    agent,
                    "SyntaxError",
                    "invalid keyPath element",
                ));
            }
            paths.push(units);
        }
        return Ok(KeyPath::Array(paths));
    }
    let units = to_units(agent, value)?;
    if !is_valid_single_key_path(&units) {
        return Err(throw_dom_exception(agent, "SyntaxError", "invalid keyPath"));
    }
    Ok(KeyPath::Single(units))
}

fn key_path_to_js(agent: &mut Agent, kp: Option<&KeyPath>) -> JsResult<Value> {
    match kp {
        None => Ok(Value::NULL),
        Some(KeyPath::Single(units)) => from_dom_units(agent, units),
        Some(KeyPath::Array(parts)) => {
            let arr = agent.new_array()?;
            for (i, part) in parts.iter().enumerate() {
                let s = from_dom_units(agent, part)?;
                agent.create_data_property_or_throw(
                    arr,
                    PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
                    s,
                )?;
            }
            Ok(Value::object(arr))
        }
    }
}

fn parse_direction(agent: &mut Agent, value: Value) -> JsResult<CursorDirection> {
    if value == Value::UNDEFINED {
        return Ok(CursorDirection::Next);
    }
    let s = to_lossy(agent, value)?;
    match s.as_str() {
        "next" => Ok(CursorDirection::Next),
        "nextunique" => Ok(CursorDirection::NextUnique),
        "prev" => Ok(CursorDirection::Prev),
        "prevunique" => Ok(CursorDirection::PrevUnique),
        other => agent.type_error(&format!("invalid IDBCursorDirection: {other}")),
    }
}

fn direction_to_str(dir: CursorDirection) -> &'static str {
    match dir {
        CursorDirection::Next => "next",
        CursorDirection::NextUnique => "nextunique",
        CursorDirection::Prev => "prev",
        CursorDirection::PrevUnique => "prevunique",
    }
}

// ---------------------------------------------------------------------------
// IDBKeyRange
// ---------------------------------------------------------------------------

fn install_key_range(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_KEY_RANGE,
        None,
        illegal_constructor,
        0,
        &[
            ("lower", "get lower", kr_lower),
            ("upper", "get upper", kr_upper),
            ("lowerOpen", "get lowerOpen", kr_lower_open),
            ("upperOpen", "get upperOpen", kr_upper_open),
        ],
        |agent, proto| define_method(agent, proto, "includes", kr_includes, 1),
    )?;
    let global = agent.intrinsics.global;
    let ctor_key = agent.heap.key(IDB_KEY_RANGE)?;
    if let Some(ctor) = agent.get(global, ctor_key)?.as_object() {
        define_method(agent, ctor, "only", kr_only, 1)?;
        define_method(agent, ctor, "lowerBound", kr_lower_bound, 1)?;
        define_method(agent, ctor, "upperBound", kr_upper_bound, 1)?;
        define_method(agent, ctor, "bound", kr_bound, 2)?;
    }
    Ok(())
}

fn wrap_key_range(agent: &mut Agent, range: IdbKeyRange) -> JsResult<Value> {
    let proto = prototype(agent, IDB_KEY_RANGE)?;
    let obj = agent.new_object_with(Some(proto))?;
    with_page(agent, |_, page| {
        page.indexeddb.key_ranges.borrow_mut().insert(obj, range);
        Ok(Value::object(obj))
    })
}

fn get_key_range(agent: &mut Agent, this: Value) -> JsResult<IdbKeyRange> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBKeyRange receiver");
    };
    with_page(agent, |agent, page| {
        page.indexeddb
            .key_ranges
            .borrow()
            .get(&obj)
            .cloned()
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected an IDBKeyRange receiver")
                    .unwrap_err()
            })
    })
}

fn kr_lower(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let range = get_key_range(agent, this)?;
    match range.lower() {
        Some(k) => key_to_js_value(agent, k),
        None => Ok(Value::UNDEFINED),
    }
}

fn kr_upper(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let range = get_key_range(agent, this)?;
    match range.upper() {
        Some(k) => key_to_js_value(agent, k),
        None => Ok(Value::UNDEFINED),
    }
}

fn kr_lower_open(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(get_key_range(agent, this)?.lower_open()))
}

fn kr_upper_open(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(get_key_range(agent, this)?.upper_open()))
}

fn kr_includes(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let range = get_key_range(agent, this)?;
    let key = js_value_to_key(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let included = range
        .includes(&key)
        .map_err(|e| throw_idb_error(agent, &e))?;
    Ok(Value::boolean(included))
}

fn kr_only(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let key = js_value_to_key(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let range = IdbKeyRange::only(key).map_err(|e| throw_idb_error(agent, &e))?;
    wrap_key_range(agent, range)
}

fn kr_lower_bound(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let lower = js_value_to_key(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let open = value_to_bool(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED));
    let range = IdbKeyRange::lower_bound(lower, open).map_err(|e| throw_idb_error(agent, &e))?;
    wrap_key_range(agent, range)
}

fn kr_upper_bound(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let upper = js_value_to_key(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let open = value_to_bool(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED));
    let range = IdbKeyRange::upper_bound(upper, open).map_err(|e| throw_idb_error(agent, &e))?;
    wrap_key_range(agent, range)
}

fn kr_bound(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let lower = js_value_to_key(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let upper = js_value_to_key(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let lower_open = value_to_bool(agent, args.get(2).copied().unwrap_or(Value::UNDEFINED));
    let upper_open = value_to_bool(agent, args.get(3).copied().unwrap_or(Value::UNDEFINED));
    let range = IdbKeyRange::bound(lower, upper, lower_open, upper_open)
        .map_err(|e| throw_idb_error(agent, &e))?;
    wrap_key_range(agent, range)
}

// ---------------------------------------------------------------------------
// IDBVersionChangeEvent
// ---------------------------------------------------------------------------

fn install_version_change_event(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_VERSION_CHANGE_EVENT,
        Some("Event"),
        construct_version_change_event,
        1,
        &[
            ("oldVersion", "get oldVersion", vce_old_version),
            ("newVersion", "get newVersion", vce_new_version),
        ],
        |_, _| Ok(()),
    )
}

fn construct_version_change_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let kind = to_lossy(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let mut old_version = 0u64;
    let mut new_version = None;
    if let Some(init) = args.get(1).copied().and_then(Value::as_object) {
        let old_k = agent.heap.key("oldVersion")?;
        let old_v = agent.get(init, old_k)?;
        if old_v != Value::UNDEFINED {
            old_version = old_v.as_number().unwrap_or(0.0).max(0.0) as u64;
        }
        let new_k = agent.heap.key("newVersion")?;
        let new_v = agent.get(init, new_k)?;
        if !new_v.is_nullish() {
            new_version = Some(new_v.as_number().unwrap_or(0.0).max(0.0) as u64);
        }
    }
    create_version_change_event(agent, &kind, old_version, new_version)
}

/// Whether the page holds an open `IDBDatabase` connection (the
/// back/forward cache does not keep such a page, ADR 0118).
pub(in crate::page) fn has_open_connections(agent: &mut Agent) -> JsResult<bool> {
    with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .databases
            .borrow()
            .values()
            .any(|db| !db.closed))
    })
}

fn create_version_change_event(
    agent: &mut Agent,
    kind: &str,
    old_version: u64,
    new_version: Option<u64>,
) -> JsResult<Value> {
    let ev = events::state_event(agent, kind, false)?;
    let proto = prototype(agent, IDB_VERSION_CHANGE_EVENT)?;
    if let Some(obj) = ev.as_object() {
        agent.set_prototype_of(obj, Some(proto))?;
        with_page(agent, |_, page| {
            page.indexeddb
                .version_events
                .borrow_mut()
                .insert(obj, (old_version, new_version));
            Ok(())
        })?;
    }
    Ok(ev)
}

fn vce_old_version(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBVersionChangeEvent receiver");
    };
    with_page(agent, |_, page| {
        let old = page
            .indexeddb
            .version_events
            .borrow()
            .get(&obj)
            .map_or(0, |v| v.0);
        Ok(Value::number(old as f64))
    })
}

fn vce_new_version(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBVersionChangeEvent receiver");
    };
    with_page(agent, |_, page| {
        let new = page
            .indexeddb
            .version_events
            .borrow()
            .get(&obj)
            .and_then(|v| v.1);
        Ok(match new {
            Some(v) => Value::number(v as f64),
            None => Value::NULL,
        })
    })
}

// ---------------------------------------------------------------------------
// IDBRequest & IDBOpenDBRequest
// ---------------------------------------------------------------------------

fn install_request(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_REQUEST,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("result", "get result", req_result),
            ("error", "get error", req_error),
            ("source", "get source", req_source),
            ("transaction", "get transaction", req_transaction),
            ("readyState", "get readyState", req_ready_state),
        ],
        |agent, proto| {
            define_on_handler(agent, proto, "success", get_onsuccess, set_onsuccess)?;
            define_on_handler(agent, proto, "error", get_onerror, set_onerror)
        },
    )
}

fn install_open_db_request(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_OPEN_DB_REQUEST,
        Some(IDB_REQUEST),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_on_handler(agent, proto, "blocked", get_onblocked, set_onblocked)?;
            define_on_handler(
                agent,
                proto,
                "upgradeneeded",
                get_onupgradeneeded,
                set_onupgradeneeded,
            )
        },
    )
}

fn new_request(
    agent: &mut Agent,
    interface: &'static str,
    source: Value,
    transaction: Value,
) -> JsResult<(ObjectId, Value)> {
    let proto = prototype(agent, interface)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;
    with_page(agent, |_, page| {
        page.indexeddb.requests.borrow_mut().insert(
            obj,
            RequestRecord {
                result: Value::UNDEFINED,
                error: Value::NULL,
                source,
                transaction,
                done: false,
            },
        );
        Ok((obj, val))
    })
}

fn finish_request_success(agent: &mut Agent, req_id: ObjectId, result: Value) -> JsResult<()> {
    with_page(agent, |_, page| {
        if let Some(rec) = page.indexeddb.requests.borrow_mut().get_mut(&req_id) {
            rec.result = result;
            rec.error = Value::NULL;
            rec.done = true;
        }
        Ok(())
    })?;
    let ev = events::state_event(agent, "success", false)?;
    dispatch_idb_event(agent, Value::object(req_id), "success", ev)
}

fn finish_request_error(agent: &mut Agent, req_id: ObjectId, error: Value) -> JsResult<()> {
    with_page(agent, |_, page| {
        if let Some(rec) = page.indexeddb.requests.borrow_mut().get_mut(&req_id) {
            rec.result = Value::UNDEFINED;
            rec.error = error;
            rec.done = true;
        }
        Ok(())
    })?;
    let ev = events::state_event(agent, "error", true)?;
    dispatch_idb_event(agent, Value::object(req_id), "error", ev)
}

fn req_result(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBRequest receiver");
    };
    with_page(agent, |agent, page| {
        let Some(rec) = page.indexeddb.requests.borrow().get(&obj).cloned() else {
            return agent.type_error("expected an IDBRequest receiver");
        };
        if !rec.done {
            return Err(throw_dom_exception(
                agent,
                "InvalidStateError",
                "request has not finished",
            ));
        }
        Ok(rec.result)
    })
}

fn req_error(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBRequest receiver");
    };
    with_page(agent, |agent, page| {
        let Some(rec) = page.indexeddb.requests.borrow().get(&obj).cloned() else {
            return agent.type_error("expected an IDBRequest receiver");
        };
        if !rec.done {
            return Err(throw_dom_exception(
                agent,
                "InvalidStateError",
                "request has not finished",
            ));
        }
        Ok(rec.error)
    })
}

fn req_source(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBRequest receiver");
    };
    with_page(agent, |agent, page| {
        let Some(rec) = page.indexeddb.requests.borrow().get(&obj).cloned() else {
            return agent.type_error("expected an IDBRequest receiver");
        };
        Ok(rec.source)
    })
}

fn req_transaction(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBRequest receiver");
    };
    with_page(agent, |agent, page| {
        let Some(rec) = page.indexeddb.requests.borrow().get(&obj).cloned() else {
            return agent.type_error("expected an IDBRequest receiver");
        };
        Ok(rec.transaction)
    })
}

fn req_ready_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBRequest receiver");
    };
    with_page(agent, |agent, page| {
        let Some(rec) = page.indexeddb.requests.borrow().get(&obj).cloned() else {
            return agent.type_error("expected an IDBRequest receiver");
        };
        agent.string(if rec.done { "done" } else { "pending" })
    })
}

// ---------------------------------------------------------------------------
// IDBFactory (`window.indexedDB`)
// ---------------------------------------------------------------------------

fn install_factory(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_FACTORY,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "open", factory_open, 1)?;
            define_method(agent, proto, "deleteDatabase", factory_delete_database, 1)?;
            define_method(agent, proto, "databases", factory_databases, 0)?;
            define_method(agent, proto, "cmp", factory_cmp, 2)
        },
    )
}

fn factory_cmp(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.len() < 2 {
        return agent.type_error("IDBFactory.cmp requires 2 arguments");
    }
    let a = js_value_to_key(agent, args[0])?;
    let b = js_value_to_key(agent, args[1])?;
    let ord = match a.cmp(&b) {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    };
    Ok(Value::number(ord))
}

fn factory_databases(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (profile, key) = page_profile(agent)?;
    let list = profile.borrow().idb().list_databases(&key);
    let arr = agent.new_array()?;
    for (idx, (name, version)) in list.iter().enumerate() {
        let info = agent.new_object()?;
        let name_val = from_dom_units(agent, name)?;
        let nk = agent.heap.key("name")?;
        let vk = agent.heap.key("version")?;
        agent.create_data_property_or_throw(info, nk, name_val)?;
        agent.create_data_property_or_throw(info, vk, Value::number(*version as f64))?;
        agent.create_data_property_or_throw(
            arr,
            PropertyKey::Index(u32::try_from(idx).unwrap_or(u32::MAX)),
            Value::object(info),
        )?;
    }
    let promise = agent.new_host_promise()?;
    agent.resolve_host_promise(promise, Value::object(arr))?;
    Ok(Value::object(promise))
}

fn factory_open(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBFactory.open requires a database name");
    }
    let name = to_units(agent, args[0])?;
    let version = if let Some(&v) = args.get(1) {
        if v == Value::UNDEFINED {
            None
        } else {
            let n = v.as_number().unwrap_or(f64::NAN);
            if !n.is_finite() || n < 1.0 || n > 9_007_199_254_740_991.0 {
                return agent.type_error("IDBFactory.open version must be a positive integer");
            }
            Some(n as u64)
        }
    } else {
        None
    };

    let (profile, storage_key) = page_profile(agent)?;
    let (req_id, req_val) = new_request(agent, IDB_OPEN_DB_REQUEST, Value::NULL, Value::NULL)?;
    let _ = agent.root(req_val);

    // Schedule the open steps asynchronously via microtask so the caller can
    // attach `onupgradeneeded`, `onsuccess`, `onerror`, and `onblocked`.
    schedule_idb_task(agent, move |agent| {
        run_open_database(agent, req_id, &profile, &storage_key, &name, version)
    })?;
    Ok(req_val)
}

fn run_open_database(
    agent: &mut Agent,
    req_id: ObjectId,
    profile: &Rc<RefCell<Profile>>,
    storage_key: &StorageKey,
    name: &[u16],
    version: Option<u64>,
) -> JsResult<()> {
    let open_res =
        profile
            .borrow_mut()
            .idb_mut()
            .open_database(storage_key, name.to_vec(), version);
    let open = match open_res {
        Ok(res) => res,
        Err(err) => {
            let ex = idb_error_to_dom_exception(agent, &err)?;
            return finish_request_error(agent, req_id, ex);
        }
    };

    // Deliver any `versionchange` events to existing open connections in this page.
    for notif in &open.notifications {
        if let rustic_storage::idb::LifecycleEvent::VersionChange {
            connection,
            old_version,
            new_version,
            ..
        } = notif
        {
            fire_versionchange_on_connection(agent, *connection, *old_version, *new_version)?;
        }
    }

    // If the open was blocked, fire `blocked` and check if connections closed during `versionchange`.
    let open = if let Some(pending) = open.pending_request {
        let blocked_ev = create_version_change_event(
            agent,
            "blocked",
            open.old_version,
            Some(open.new_version),
        )?;
        dispatch_idb_event(agent, Value::object(req_id), "blocked", blocked_ev)?;
        // If connections closed during the versionchange handler, complete immediately.
        let completed = profile
            .borrow_mut()
            .idb_mut()
            .complete_pending_open(pending);
        match completed {
            Ok(res) => res,
            Err(err) => {
                let ex = idb_error_to_dom_exception(agent, &err)?;
                return finish_request_error(agent, req_id, ex);
            }
        }
    } else {
        open
    };

    let Some(connection_id) = open.connection else {
        let ex = dom_exception::new(agent, "AbortError", "database open remained blocked")?;
        return finish_request_error(agent, req_id, ex);
    };

    let (db_id, db_val) = new_database(
        agent,
        Rc::clone(profile),
        storage_key.clone(),
        connection_id,
        name.to_vec(),
        open.new_version,
        open.schema.clone(),
    )?;

    if let Some(upgrade_tx_id) = open.upgrade_tx {
        let store_names: Vec<Vec<u16>> = open.schema.stores.keys().cloned().collect();
        let (tx_obj_id, tx_val) = new_transaction(
            agent,
            Rc::clone(profile),
            upgrade_tx_id,
            db_val,
            db_id,
            TransactionMode::VersionChange,
            TransactionDurability::Default,
            store_names,
            open.schema.clone(),
        )?;

        with_page(agent, |_, page| {
            if let Some(rec) = page.indexeddb.requests.borrow_mut().get_mut(&req_id) {
                rec.result = db_val;
                rec.transaction = tx_val;
                rec.done = true;
            }
            Ok(())
        })?;

        let ev = create_version_change_event(
            agent,
            "upgradeneeded",
            open.old_version,
            Some(open.new_version),
        )?;
        dispatch_idb_event(agent, Value::object(req_id), "upgradeneeded", ev)?;

        // Commit the upgrade transaction after all pending requests finish, then fire `success`.
        schedule_idb_task(agent, move |agent| {
            finalize_upgrade_and_open(agent, req_id, db_id, tx_obj_id)
        })?;
    } else {
        finish_request_success(agent, req_id, db_val)?;
    }

    Ok(())
}

fn finalize_upgrade_and_open(
    agent: &mut Agent,
    req_id: ObjectId,
    db_id: ObjectId,
    tx_obj_id: ObjectId,
) -> JsResult<()> {
    let tx_state = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .get(&tx_obj_id)
            .map(|t| (t.state, t.pending_requests)))
    })?;
    let Some((state, pending)) = tx_state else {
        return Ok(());
    };
    if state == TxState::Active && pending > 0 {
        // Wait one more microtask turn for upgrade requests to drain.
        schedule_idb_task(agent, move |agent| {
            finalize_upgrade_and_open(agent, req_id, db_id, tx_obj_id)
        })?;
        return Ok(());
    }

    if state == TxState::Active {
        commit_transaction_now(agent, tx_obj_id)?;
    }

    let final_state = with_page(agent, |_, page| {
        let tx = page.indexeddb.transactions.borrow();
        let st = tx
            .get(&tx_obj_id)
            .map(|t| (t.state, t.schema.clone(), t.error));
        Ok(st)
    })?;

    with_page(agent, |_, page| {
        if let Some(rec) = page.indexeddb.requests.borrow_mut().get_mut(&req_id) {
            rec.transaction = Value::NULL;
        }
        Ok(())
    })?;

    match final_state {
        Some((TxState::Committed, schema, _)) => {
            with_page(agent, |_, page| {
                if let Some(db) = page.indexeddb.databases.borrow_mut().get_mut(&db_id) {
                    db.schema = schema;
                }
                Ok(())
            })?;
            finish_request_success(agent, req_id, Value::object(db_id))
        }
        Some((_, _, err_val)) => {
            let ex = if err_val != Value::NULL && err_val != Value::UNDEFINED {
                err_val
            } else {
                dom_exception::new(agent, "AbortError", "upgrade transaction aborted")?
            };
            finish_request_error(agent, req_id, ex)
        }
        None => Ok(()),
    }
}

fn factory_delete_database(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBFactory.deleteDatabase requires a database name");
    }
    let name = to_units(agent, args[0])?;
    let (profile, storage_key) = page_profile(agent)?;
    let (req_id, req_val) = new_request(agent, IDB_OPEN_DB_REQUEST, Value::NULL, Value::NULL)?;
    let _ = agent.root(req_val);

    schedule_idb_task(agent, move |agent| {
        let res = profile
            .borrow_mut()
            .idb_mut()
            .delete_database(&storage_key, &name);
        match res {
            Ok(rustic_storage::idb::DeleteDatabaseResult::Deleted { old_version }) => {
                with_page(agent, |_, page| {
                    if let Some(rec) = page.indexeddb.requests.borrow_mut().get_mut(&req_id) {
                        rec.result = Value::UNDEFINED;
                        rec.done = true;
                    }
                    Ok(())
                })?;
                let ev = create_version_change_event(agent, "success", old_version, None)?;
                dispatch_idb_event(agent, Value::object(req_id), "success", ev)?;
            }
            Ok(rustic_storage::idb::DeleteDatabaseResult::Blocked {
                request,
                old_version,
                notifications,
            }) => {
                for notif in &notifications {
                    if let rustic_storage::idb::LifecycleEvent::VersionChange {
                        connection,
                        old_version,
                        new_version,
                        ..
                    } = notif
                    {
                        fire_versionchange_on_connection(
                            agent,
                            *connection,
                            *old_version,
                            *new_version,
                        )?;
                    }
                }
                let blocked = create_version_change_event(agent, "blocked", old_version, None)?;
                dispatch_idb_event(agent, Value::object(req_id), "blocked", blocked)?;
                match profile
                    .borrow_mut()
                    .idb_mut()
                    .complete_pending_delete(request)
                {
                    Ok(rustic_storage::idb::DeleteDatabaseResult::Deleted { old_version }) => {
                        with_page(agent, |_, page| {
                            if let Some(rec) = page.indexeddb.requests.borrow_mut().get_mut(&req_id)
                            {
                                rec.result = Value::UNDEFINED;
                                rec.done = true;
                            }
                            Ok(())
                        })?;
                        let ev = create_version_change_event(agent, "success", old_version, None)?;
                        dispatch_idb_event(agent, Value::object(req_id), "success", ev)?;
                    }
                    _ => {
                        let ex = dom_exception::new(
                            agent,
                            "AbortError",
                            "deleteDatabase remained blocked",
                        )?;
                        finish_request_error(agent, req_id, ex)?;
                    }
                }
            }
            Err(err) => {
                let ex = idb_error_to_dom_exception(agent, &err)?;
                finish_request_error(agent, req_id, ex)?;
            }
        }
        Ok(())
    })?;
    Ok(req_val)
}

fn fire_versionchange_on_connection(
    agent: &mut Agent,
    connection_id: ConnectionId,
    old_version: u64,
    new_version: Option<u64>,
) -> JsResult<()> {
    let target = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .databases
            .borrow()
            .iter()
            .find(|(_, db)| db.connection_id == connection_id && !db.closed)
            .map(|(obj, _)| *obj))
    })?;
    if let Some(db_obj) = target {
        let ev = create_version_change_event(agent, "versionchange", old_version, new_version)?;
        dispatch_idb_event(agent, Value::object(db_obj), "versionchange", ev)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// IDBDatabase
// ---------------------------------------------------------------------------

fn install_database(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_DATABASE,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("name", "get name", db_name),
            ("version", "get version", db_version),
            (
                "objectStoreNames",
                "get objectStoreNames",
                db_object_store_names,
            ),
        ],
        |agent, proto| {
            define_method(agent, proto, "createObjectStore", db_create_object_store, 1)?;
            define_method(agent, proto, "deleteObjectStore", db_delete_object_store, 1)?;
            define_method(agent, proto, "transaction", db_transaction, 1)?;
            define_method(agent, proto, "close", db_close, 0)?;
            define_on_handler(agent, proto, "abort", get_onabort, set_onabort)?;
            define_on_handler(agent, proto, "close", get_onclose, set_onclose)?;
            define_on_handler(agent, proto, "error", get_onerror, set_onerror)?;
            define_on_handler(
                agent,
                proto,
                "versionchange",
                get_onversionchange,
                set_onversionchange,
            )
        },
    )
}

fn new_database(
    agent: &mut Agent,
    profile: Rc<RefCell<Profile>>,
    storage_key: StorageKey,
    connection_id: ConnectionId,
    name: Vec<u16>,
    version: u64,
    schema: DatabaseSchema,
) -> JsResult<(ObjectId, Value)> {
    let proto = prototype(agent, IDB_DATABASE)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;
    with_page(agent, |_, page| {
        page.indexeddb.databases.borrow_mut().insert(
            obj,
            DatabaseRecord {
                profile,
                storage_key,
                connection_id,
                name,
                version,
                schema,
                closed: false,
            },
        );
        Ok((obj, val))
    })
}

fn find_active_upgrade_tx(agent: &mut Agent, db_id: ObjectId) -> JsResult<Option<ObjectId>> {
    with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .iter()
            .find(|(_, tx)| {
                tx.db_id == db_id
                    && tx.mode == TransactionMode::VersionChange
                    && tx.state == TxState::Active
            })
            .map(|(id, _)| *id))
    })
}

fn db_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBDatabase receiver");
    };
    let name = with_page(agent, |agent, page| {
        page.indexeddb
            .databases
            .borrow()
            .get(&obj)
            .map(|d| d.name.clone())
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected an IDBDatabase receiver")
                    .unwrap_err()
            })
    })?;
    from_dom_units(agent, &name)
}

fn db_version(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBDatabase receiver");
    };
    with_page(agent, |agent, page| {
        let dbs = page.indexeddb.databases.borrow();
        let Some(db) = dbs.get(&obj) else {
            return agent.type_error("expected an IDBDatabase receiver");
        };
        Ok(Value::number(db.version as f64))
    })
}

fn db_object_store_names(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBDatabase receiver");
    };
    let names = if let Some(up_tx) = find_active_upgrade_tx(agent, obj)? {
        with_page(agent, |_, page| {
            Ok(page
                .indexeddb
                .transactions
                .borrow()
                .get(&up_tx)
                .map(|t| t.schema.stores.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default())
        })?
    } else {
        with_page(agent, |agent, page| {
            let dbs = page.indexeddb.databases.borrow();
            let Some(db) = dbs.get(&obj) else {
                return agent.type_error("expected an IDBDatabase receiver");
            };
            Ok(db.schema.stores.keys().cloned().collect::<Vec<_>>())
        })?
    };
    make_dom_string_list(agent, &names)
}

fn db_create_object_store(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(db_id) = this.as_object() else {
        return agent.type_error("expected an IDBDatabase receiver");
    };
    if args.is_empty() {
        return agent.type_error("createObjectStore requires a name");
    }
    let name = to_units(agent, args[0])?;
    let mut key_path = None;
    let mut auto_increment = false;
    if let Some(opts) = args.get(1).copied().and_then(Value::as_object) {
        let kp_key = agent.heap.key("keyPath")?;
        let kp_val = agent.get(opts, kp_key)?;
        if !kp_val.is_nullish() {
            key_path = Some(parse_key_path_arg(agent, kp_val)?);
        }
        let ai_key = agent.heap.key("autoIncrement")?;
        let ai_val = agent.get(opts, ai_key)?;
        auto_increment = value_to_bool(agent, ai_val);
    }

    let Some(tx_obj_id) = find_active_upgrade_tx(agent, db_id)? else {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "createObjectStore is only allowed inside a versionchange transaction",
        ));
    };

    let (profile, engine_tx_id) = with_page(agent, |_, page| {
        let txs = page.indexeddb.transactions.borrow();
        let tx = txs.get(&tx_obj_id).expect("upgrade tx exists");
        Ok((Rc::clone(&tx.profile), tx.tx_id))
    })?;

    let store_schema = profile
        .borrow_mut()
        .idb_mut()
        .create_object_store(
            engine_tx_id,
            name.clone(),
            ObjectStoreOptions {
                key_path,
                auto_increment,
            },
        )
        .map_err(|e| throw_idb_error(agent, &e))?;

    with_page(agent, |_, page| {
        if let Some(tx) = page.indexeddb.transactions.borrow_mut().get_mut(&tx_obj_id) {
            tx.schema.stores.insert(name.clone(), store_schema);
            if !tx.store_names.contains(&name) {
                tx.store_names.push(name.clone());
            }
            if auto_increment {
                tx.key_generators.insert(name.clone(), 1);
            }
        }
        Ok(())
    })?;

    new_object_store_handle(agent, Value::object(tx_obj_id), tx_obj_id, name)
}

fn db_delete_object_store(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(db_id) = this.as_object() else {
        return agent.type_error("expected an IDBDatabase receiver");
    };
    if args.is_empty() {
        return agent.type_error("deleteObjectStore requires a name");
    }
    let name = to_units(agent, args[0])?;
    let Some(tx_obj_id) = find_active_upgrade_tx(agent, db_id)? else {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "deleteObjectStore is only allowed inside a versionchange transaction",
        ));
    };
    let (profile, engine_tx_id) = with_page(agent, |_, page| {
        let txs = page.indexeddb.transactions.borrow();
        let tx = txs.get(&tx_obj_id).expect("upgrade tx exists");
        Ok((Rc::clone(&tx.profile), tx.tx_id))
    })?;

    profile
        .borrow_mut()
        .idb_mut()
        .delete_object_store(engine_tx_id, &name)
        .map_err(|e| throw_idb_error(agent, &e))?;

    with_page(agent, |_, page| {
        if let Some(tx) = page.indexeddb.transactions.borrow_mut().get_mut(&tx_obj_id) {
            tx.schema.stores.remove(&name);
            tx.store_names.retain(|n| n != &name);
            tx.key_generators.remove(&name);
        }
        Ok(Value::UNDEFINED)
    })
}

fn db_transaction(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(db_id) = this.as_object() else {
        return agent.type_error("expected an IDBDatabase receiver");
    };
    if args.is_empty() {
        return agent.type_error("IDBDatabase.transaction requires storeNames");
    }
    let store_names = if is_js_array(agent, args[0])? {
        let Some(arr) = args[0].as_object() else {
            return agent.type_error("invalid storeNames");
        };
        let len_key = agent.heap.key("length")?;
        let len = agent.get(arr, len_key)?.as_number().unwrap_or(0.0) as u32;
        let mut names = Vec::with_capacity(len.min(64) as usize);
        for i in 0..len {
            let item = agent.get(arr, PropertyKey::Index(i))?;
            names.push(to_units(agent, item)?);
        }
        names
    } else {
        vec![to_units(agent, args[0])?]
    };
    if store_names.is_empty() {
        return Err(throw_dom_exception(
            agent,
            "InvalidAccessError",
            "transaction storeNames must not be empty",
        ));
    }

    let mode = match args.get(1).copied().unwrap_or(Value::UNDEFINED) {
        v if v == Value::UNDEFINED => TransactionMode::ReadOnly,
        v => match to_lossy(agent, v)?.as_str() {
            "readonly" => TransactionMode::ReadOnly,
            "readwrite" => TransactionMode::ReadWrite,
            other => return agent.type_error(&format!("invalid transaction mode: {other}")),
        },
    };
    let mut durability = TransactionDurability::Default;
    if let Some(opts) = args.get(2).copied().and_then(Value::as_object) {
        let dk = agent.heap.key("durability")?;
        let dv = agent.get(opts, dk)?;
        if dv != Value::UNDEFINED {
            durability = match to_lossy(agent, dv)?.as_str() {
                "default" => TransactionDurability::Default,
                "strict" => TransactionDurability::Strict,
                "relaxed" => TransactionDurability::Relaxed,
                other => return agent.type_error(&format!("invalid durability: {other}")),
            };
        }
    }

    let db_rec = with_page(agent, |agent, page| {
        page.indexeddb
            .databases
            .borrow()
            .get(&db_id)
            .cloned()
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected an IDBDatabase receiver")
                    .unwrap_err()
            })
    })?;
    if db_rec.closed {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "database connection is closed",
        ));
    }
    if find_active_upgrade_tx(agent, db_id)?.is_some() {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "cannot start a transaction while a versionchange transaction is active",
        ));
    }

    let engine_tx_id = db_rec
        .profile
        .borrow_mut()
        .idb_mut()
        .begin_transaction_with_options(
            &db_rec.storage_key,
            &db_rec.name,
            store_names.clone(),
            mode,
            TransactionOptions { durability },
        )
        .map_err(|e| throw_idb_error(agent, &e))?;

    let latest_schema = db_rec
        .profile
        .borrow()
        .idb()
        .database_schema(&db_rec.storage_key, &db_rec.name)
        .cloned()
        .unwrap_or(db_rec.schema);

    let (tx_obj_id, tx_val) = new_transaction(
        agent,
        db_rec.profile,
        engine_tx_id,
        this,
        db_id,
        mode,
        durability,
        store_names,
        latest_schema,
    )?;

    schedule_auto_commit(agent, tx_obj_id)?;
    Ok(tx_val)
}

fn db_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(db_id) = this.as_object() else {
        return agent.type_error("expected an IDBDatabase receiver");
    };
    let close_info = with_page(agent, |agent, page| {
        let mut dbs = page.indexeddb.databases.borrow_mut();
        let Some(db) = dbs.get_mut(&db_id) else {
            return agent.type_error("expected an IDBDatabase receiver");
        };
        if db.closed {
            return Ok(None);
        }
        db.closed = true;
        Ok(Some((Rc::clone(&db.profile), db.connection_id)))
    })?;
    if let Some((profile, conn_id)) = close_info {
        let _ = profile.borrow_mut().idb_mut().close_connection(conn_id);
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// IDBTransaction
// ---------------------------------------------------------------------------

fn install_transaction(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_TRANSACTION,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            (
                "objectStoreNames",
                "get objectStoreNames",
                tx_object_store_names,
            ),
            ("mode", "get mode", tx_mode),
            ("durability", "get durability", tx_durability),
            ("db", "get db", tx_db),
            ("error", "get error", tx_error),
        ],
        |agent, proto| {
            define_method(agent, proto, "objectStore", tx_object_store, 1)?;
            define_method(agent, proto, "commit", tx_commit, 0)?;
            define_method(agent, proto, "abort", tx_abort, 0)?;
            define_on_handler(agent, proto, "abort", get_onabort, set_onabort)?;
            define_on_handler(agent, proto, "complete", get_oncomplete, set_oncomplete)?;
            define_on_handler(agent, proto, "error", get_onerror, set_onerror)
        },
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "constructs transaction record from engine handle"
)]
fn new_transaction(
    agent: &mut Agent,
    profile: Rc<RefCell<Profile>>,
    tx_id: TransactionId,
    db_obj: Value,
    db_id: ObjectId,
    mode: TransactionMode,
    durability: TransactionDurability,
    store_names: Vec<Vec<u16>>,
    schema: DatabaseSchema,
) -> JsResult<(ObjectId, Value)> {
    let proto = prototype(agent, IDB_TRANSACTION)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;
    let mut key_generators = HashMap::new();
    for (name, store) in &schema.stores {
        if store.auto_increment {
            key_generators.insert(name.clone(), store.key_generator);
        }
    }
    with_page(agent, |_, page| {
        page.indexeddb.transactions.borrow_mut().insert(
            obj,
            TransactionRecord {
                profile,
                tx_id,
                db_obj,
                db_id,
                mode,
                durability,
                store_names,
                schema,
                error: Value::NULL,
                state: TxState::Active,
                pending_requests: 0,
                commit_scheduled: false,
                key_generators,
            },
        );
        Ok((obj, val))
    })
}

fn schedule_auto_commit(agent: &mut Agent, tx_obj_id: ObjectId) -> JsResult<()> {
    let should_schedule = with_page(agent, |_, page| {
        let mut txs = page.indexeddb.transactions.borrow_mut();
        let Some(tx) = txs.get_mut(&tx_obj_id) else {
            return Ok(false);
        };
        if tx.state != TxState::Active
            || tx.mode == TransactionMode::VersionChange
            || tx.commit_scheduled
        {
            return Ok(false);
        }
        tx.commit_scheduled = true;
        Ok(true)
    })?;
    if !should_schedule {
        return Ok(());
    }
    schedule_idb_task(agent, move |agent| {
        let (active, pending) = with_page(agent, |_, page| {
            let mut txs = page.indexeddb.transactions.borrow_mut();
            let Some(tx) = txs.get_mut(&tx_obj_id) else {
                return Ok((false, 0));
            };
            tx.commit_scheduled = false;
            Ok((tx.state == TxState::Active, tx.pending_requests))
        })?;
        if active && pending == 0 {
            commit_transaction_now(agent, tx_obj_id)?;
        } else if active {
            schedule_auto_commit(agent, tx_obj_id)?;
        }
        Ok(())
    })
}

fn commit_transaction_now(agent: &mut Agent, tx_obj_id: ObjectId) -> JsResult<()> {
    let info = with_page(agent, |_, page| {
        let mut txs = page.indexeddb.transactions.borrow_mut();
        let Some(tx) = txs.get_mut(&tx_obj_id) else {
            return Ok(None);
        };
        if tx.state != TxState::Active {
            return Ok(None);
        }
        Ok(Some((Rc::clone(&tx.profile), tx.tx_id)))
    })?;
    let Some((profile, engine_tx_id)) = info else {
        return Ok(());
    };
    let commit_res = profile.borrow_mut().commit_idb_transaction(engine_tx_id);
    match commit_res {
        Ok(()) => {
            with_page(agent, |_, page| {
                if let Some(tx) = page.indexeddb.transactions.borrow_mut().get_mut(&tx_obj_id) {
                    tx.state = TxState::Committed;
                }
                Ok(())
            })?;
            let ev = events::state_event(agent, "complete", false)?;
            dispatch_idb_event(agent, Value::object(tx_obj_id), "complete", ev)
        }
        Err(err) => {
            let ex = idb_error_to_dom_exception(agent, &err)?;
            abort_transaction_internal(agent, tx_obj_id, Some(ex))
        }
    }
}

fn abort_transaction_internal(
    agent: &mut Agent,
    tx_obj_id: ObjectId,
    error: Option<Value>,
) -> JsResult<()> {
    let info = with_page(agent, |_, page| {
        let mut txs = page.indexeddb.transactions.borrow_mut();
        let Some(tx) = txs.get_mut(&tx_obj_id) else {
            return Ok(None);
        };
        if tx.state != TxState::Active {
            return Ok(None);
        }
        tx.state = TxState::Aborted;
        if let Some(err) = error {
            tx.error = err;
        }
        Ok(Some((Rc::clone(&tx.profile), tx.tx_id)))
    })?;
    if let Some((profile, engine_tx_id)) = info {
        let _ = profile
            .borrow_mut()
            .idb_mut()
            .abort_transaction(engine_tx_id);
        let ev = events::state_event(agent, "abort", false)?;
        dispatch_idb_event(agent, Value::object(tx_obj_id), "abort", ev)?;
    }
    Ok(())
}

fn ensure_tx_active(agent: &mut Agent, tx_obj_id: ObjectId) -> JsResult<TransactionRecord> {
    with_page(agent, |agent, page| {
        let Some(tx) = page
            .indexeddb
            .transactions
            .borrow()
            .get(&tx_obj_id)
            .cloned()
        else {
            return agent.type_error("expected an IDBTransaction receiver");
        };
        if tx.state != TxState::Active {
            return Err(throw_dom_exception(
                agent,
                "TransactionInactiveError",
                "transaction is no longer active",
            ));
        }
        Ok(tx)
    })
}

fn tx_object_store_names(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    let names = with_page(agent, |agent, page| {
        let txs = page.indexeddb.transactions.borrow();
        let Some(tx) = txs.get(&obj) else {
            return agent.type_error("expected an IDBTransaction receiver");
        };
        Ok(tx.store_names.clone())
    })?;
    make_dom_string_list(agent, &names)
}

fn tx_mode(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    let mode = with_page(agent, |agent, page| {
        let txs = page.indexeddb.transactions.borrow();
        let Some(tx) = txs.get(&obj) else {
            return agent.type_error("expected an IDBTransaction receiver");
        };
        Ok(match tx.mode {
            TransactionMode::ReadOnly => "readonly",
            TransactionMode::ReadWrite => "readwrite",
            TransactionMode::VersionChange => "versionchange",
        })
    })?;
    agent.string(mode)
}

fn tx_durability(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    let dur = with_page(agent, |agent, page| {
        let txs = page.indexeddb.transactions.borrow();
        let Some(tx) = txs.get(&obj) else {
            return agent.type_error("expected an IDBTransaction receiver");
        };
        Ok(match tx.durability {
            TransactionDurability::Default => "default",
            TransactionDurability::Strict => "strict",
            TransactionDurability::Relaxed => "relaxed",
        })
    })?;
    agent.string(dur)
}

fn tx_db(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    with_page(agent, |agent, page| {
        let txs = page.indexeddb.transactions.borrow();
        let Some(tx) = txs.get(&obj) else {
            return agent.type_error("expected an IDBTransaction receiver");
        };
        Ok(tx.db_obj)
    })
}

fn tx_error(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    with_page(agent, |agent, page| {
        let txs = page.indexeddb.transactions.borrow();
        let Some(tx) = txs.get(&obj) else {
            return agent.type_error("expected an IDBTransaction receiver");
        };
        Ok(tx.error)
    })
}

fn tx_object_store(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(tx_obj_id) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    if args.is_empty() {
        return agent.type_error("IDBTransaction.objectStore requires a name");
    }
    let name = to_units(agent, args[0])?;
    let tx = with_page(agent, |agent, page| {
        page.indexeddb
            .transactions
            .borrow()
            .get(&tx_obj_id)
            .cloned()
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected an IDBTransaction receiver")
                    .unwrap_err()
            })
    })?;
    if tx.state != TxState::Active {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "transaction has finished",
        ));
    }
    if tx.mode != TransactionMode::VersionChange && !tx.store_names.contains(&name) {
        return Err(throw_dom_exception(
            agent,
            "NotFoundError",
            "object store is not in this transaction's scope",
        ));
    }
    if !tx.schema.stores.contains_key(&name) {
        return Err(throw_dom_exception(
            agent,
            "NotFoundError",
            "object store does not exist",
        ));
    }
    new_object_store_handle(agent, this, tx_obj_id, name)
}

fn tx_commit(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(tx_obj_id) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    let _ = ensure_tx_active(agent, tx_obj_id)?;
    schedule_idb_task(agent, move |agent| commit_transaction_now(agent, tx_obj_id))?;
    Ok(Value::UNDEFINED)
}

fn tx_abort(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(tx_obj_id) = this.as_object() else {
        return agent.type_error("expected an IDBTransaction receiver");
    };
    let _ = ensure_tx_active(agent, tx_obj_id)?;
    abort_transaction_internal(agent, tx_obj_id, None)?;
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// IDBObjectStore
// ---------------------------------------------------------------------------

fn install_object_store(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_OBJECT_STORE,
        None,
        illegal_constructor,
        0,
        &[
            ("name", "get name", store_name),
            ("keyPath", "get keyPath", store_key_path),
            ("indexNames", "get indexNames", store_index_names),
            ("transaction", "get transaction", store_transaction),
            ("autoIncrement", "get autoIncrement", store_auto_increment),
        ],
        |agent, proto| {
            define_method(agent, proto, "put", store_put, 1)?;
            define_method(agent, proto, "add", store_add, 1)?;
            define_method(agent, proto, "delete", store_delete, 1)?;
            define_method(agent, proto, "clear", store_clear, 0)?;
            define_method(agent, proto, "get", store_get, 1)?;
            define_method(agent, proto, "getKey", store_get_key, 1)?;
            define_method(agent, proto, "getAll", store_get_all, 0)?;
            define_method(agent, proto, "getAllKeys", store_get_all_keys, 0)?;
            define_method(agent, proto, "count", store_count, 0)?;
            define_method(agent, proto, "openCursor", store_open_cursor, 0)?;
            define_method(agent, proto, "openKeyCursor", store_open_key_cursor, 0)?;
            define_method(agent, proto, "createIndex", store_create_index, 2)?;
            define_method(agent, proto, "deleteIndex", store_delete_index, 1)?;
            define_method(agent, proto, "index", store_index, 1)
        },
    )
}

fn new_object_store_handle(
    agent: &mut Agent,
    tx_obj: Value,
    tx_id: ObjectId,
    name: Vec<u16>,
) -> JsResult<Value> {
    let proto = prototype(agent, IDB_OBJECT_STORE)?;
    let obj = agent.new_object_with(Some(proto))?;
    with_page(agent, |_, page| {
        page.indexeddb.stores.borrow_mut().insert(
            obj,
            StoreHandle {
                tx_obj,
                tx_id,
                name,
            },
        );
        Ok(Value::object(obj))
    })
}

fn get_store_handle(agent: &mut Agent, this: Value) -> JsResult<StoreHandle> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBObjectStore receiver");
    };
    with_page(agent, |agent, page| {
        page.indexeddb
            .stores
            .borrow()
            .get(&obj)
            .cloned()
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected an IDBObjectStore receiver")
                    .unwrap_err()
            })
    })
}

fn store_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    from_dom_units(agent, &handle.name)
}

fn store_transaction(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(get_store_handle(agent, this)?.tx_obj)
}

fn store_key_path(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    let kp = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .get(&handle.tx_id)
            .and_then(|tx| tx.schema.stores.get(&handle.name))
            .and_then(|s| s.key_path.clone()))
    })?;
    key_path_to_js(agent, kp.as_ref())
}

fn store_auto_increment(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    let ai = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .get(&handle.tx_id)
            .and_then(|tx| tx.schema.stores.get(&handle.name))
            .is_some_and(|s| s.auto_increment))
    })?;
    Ok(Value::boolean(ai))
}

fn store_index_names(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    let names = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .get(&handle.tx_id)
            .and_then(|tx| tx.schema.stores.get(&handle.name))
            .map(|s| s.indexes.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default())
    })?;
    make_dom_string_list(agent, &names)
}

fn enqueue_tx_request<F>(
    agent: &mut Agent,
    tx_obj_id: ObjectId,
    source: Value,
    work: F,
) -> JsResult<Value>
where
    F: FnOnce(&mut Agent, ObjectId) -> JsResult<Result<Value, Value>> + 'static,
{
    let (req_id, req_val) = new_request(agent, IDB_REQUEST, source, Value::object(tx_obj_id))?;
    let _ = agent.root(req_val);
    with_page(agent, |_, page| {
        if let Some(tx) = page.indexeddb.transactions.borrow_mut().get_mut(&tx_obj_id) {
            tx.pending_requests = tx.pending_requests.saturating_add(1);
        }
        Ok(())
    })?;

    let cell = Rc::new(RefCell::new(Some(work)));
    schedule_idb_task(agent, move |agent| {
        let outcome = if let Some(f) = cell.borrow_mut().take() {
            f(agent, req_id)?
        } else {
            return Ok(());
        };
        with_page(agent, |_, page| {
            if let Some(tx) = page.indexeddb.transactions.borrow_mut().get_mut(&tx_obj_id) {
                tx.pending_requests = tx.pending_requests.saturating_sub(1);
            }
            Ok(())
        })?;
        match outcome {
            Ok(val) => finish_request_success(agent, req_id, val)?,
            Err(err_val) => {
                finish_request_error(agent, req_id, err_val)?;
            }
        }
        schedule_auto_commit(agent, tx_obj_id)?;
        Ok(())
    })?;
    Ok(req_val)
}

fn store_put(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    store_write(agent, this, args, false)
}

fn store_add(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    store_write(agent, this, args, true)
}

fn store_write(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
    no_overwrite: bool,
) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("value argument is required");
    }
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    if tx.mode == TransactionMode::ReadOnly {
        return Err(throw_dom_exception(
            agent,
            "ReadOnlyError",
            "cannot write inside a readonly transaction",
        ));
    }
    let Some(store_schema) = tx.schema.stores.get(&handle.name).cloned() else {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "object store was deleted",
        ));
    };

    let explicit_key_val = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let has_explicit_key = explicit_key_val != Value::UNDEFINED;
    if store_schema.key_path.is_some() && has_explicit_key {
        return Err(throw_dom_exception(
            agent,
            "DataError",
            "object store uses in-line keys and a key parameter was provided",
        ));
    }

    // Clone the value first (validates cloneability before mutating anything).
    let cloned_val = structured_clone::clone_value(agent, args[0])?;
    let mut idb_val = js_value_to_idb_value(agent, cloned_val)?;

    let primary_key: Option<IdbKey> = if let Some(kp) = &store_schema.key_path {
        let evaluated = evaluate_key_path(&idb_val, kp).map_err(|e| throw_idb_error(agent, &e))?;
        if let Some(found) = evaluated {
            // Update local key generator mirror if numeric.
            if store_schema.auto_increment {
                if let Some(cur_gen) = tx.key_generators.get(&handle.name).copied() {
                    let next = update_key_generator(cur_gen, &found);
                    with_page(agent, |_, page| {
                        if let Some(t) = page
                            .indexeddb
                            .transactions
                            .borrow_mut()
                            .get_mut(&handle.tx_id)
                        {
                            t.key_generators.insert(handle.name.clone(), next);
                        }
                        Ok(())
                    })?;
                }
            }
            Some(found)
        } else if store_schema.auto_increment {
            let KeyPath::Single(path_units) = kp else {
                return Err(throw_dom_exception(
                    agent,
                    "DataError",
                    "cannot generate key for array keyPath",
                ));
            };
            let injectable = check_key_could_be_injected(&idb_val, kp)
                .map_err(|e| throw_idb_error(agent, &e))?;
            if !injectable {
                return Err(throw_dom_exception(
                    agent,
                    "DataError",
                    "generated key could not be injected into value",
                ));
            }
            let current_gen = with_page(agent, |_, page| {
                Ok(page
                    .indexeddb
                    .transactions
                    .borrow()
                    .get(&handle.tx_id)
                    .and_then(|t| t.key_generators.get(&handle.name).copied())
                    .unwrap_or(1))
            })?;
            let (gen_key, next_gen) =
                next_generated_key(current_gen).map_err(|e| throw_idb_error(agent, &e))?;
            inject_key_into_value(&mut idb_val, kp, &gen_key)
                .map_err(|e| throw_idb_error(agent, &e))?;
            let gen_num = match gen_key {
                IdbKey::Number(n) => n as u64,
                _ => current_gen,
            };
            inject_key_into_js_object(agent, cloned_val, path_units, gen_num)?;
            with_page(agent, |_, page| {
                if let Some(t) = page
                    .indexeddb
                    .transactions
                    .borrow_mut()
                    .get_mut(&handle.tx_id)
                {
                    t.key_generators.insert(handle.name.clone(), next_gen);
                }
                Ok(())
            })?;
            Some(gen_key)
        } else {
            return Err(throw_dom_exception(
                agent,
                "DataError",
                "evaluating keyPath did not yield a valid key",
            ));
        }
    } else if has_explicit_key {
        let k = js_value_to_key(agent, explicit_key_val)?;
        if store_schema.auto_increment {
            if let Some(cur_gen) = tx.key_generators.get(&handle.name).copied() {
                let next = update_key_generator(cur_gen, &k);
                with_page(agent, |_, page| {
                    if let Some(t) = page
                        .indexeddb
                        .transactions
                        .borrow_mut()
                        .get_mut(&handle.tx_id)
                    {
                        t.key_generators.insert(handle.name.clone(), next);
                    }
                    Ok(())
                })?;
            }
        }
        Some(k)
    } else if store_schema.auto_increment {
        None
    } else {
        return Err(throw_dom_exception(
            agent,
            "DataError",
            "object store uses out-of-line keys and no key was provided",
        ));
    };

    // Extract index keys for every index defined on this object store.
    let mut index_entries = BTreeMap::new();
    for (idx_name, idx_schema) in &store_schema.indexes {
        let keys = extract_index_keys(&idb_val, &idx_schema.key_path, idx_schema.multi_entry)
            .map_err(|e| throw_idb_error(agent, &e))?;
        index_entries.insert(idx_name.clone(), keys);
    }

    let encoded = encode_js_value(agent, cloned_val)?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;

    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        let res = if no_overwrite {
            profile.borrow_mut().idb_mut().add(
                engine_tx_id,
                &store_name,
                primary_key,
                encoded,
                index_entries,
            )
        } else {
            profile.borrow_mut().idb_mut().put(
                engine_tx_id,
                &store_name,
                primary_key,
                encoded,
                index_entries,
            )
        };
        match res {
            Ok(key) => Ok(Ok(key_to_js_value(agent, &key)?)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_delete(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBObjectStore.delete requires a query");
    }
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    if tx.mode == TransactionMode::ReadOnly {
        return Err(throw_dom_exception(
            agent,
            "ReadOnlyError",
            "cannot delete inside a readonly transaction",
        ));
    }
    let Some(range) = js_query_to_range(agent, args[0])? else {
        return Err(throw_dom_exception(
            agent,
            "DataError",
            "delete requires a valid key or IDBKeyRange",
        ));
    };
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;
    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        match profile
            .borrow_mut()
            .idb_mut()
            .delete(engine_tx_id, &store_name, &range)
        {
            Ok(_) => Ok(Ok(Value::UNDEFINED)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_clear(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    if tx.mode == TransactionMode::ReadOnly {
        return Err(throw_dom_exception(
            agent,
            "ReadOnlyError",
            "cannot clear inside a readonly transaction",
        ));
    }
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;
    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        match profile
            .borrow_mut()
            .idb_mut()
            .clear(engine_tx_id, &store_name)
        {
            Ok(()) => Ok(Ok(Value::UNDEFINED)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_get(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBObjectStore.get requires a query");
    }
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    let Some(range) = js_query_to_range(agent, args[0])? else {
        return Err(throw_dom_exception(agent, "DataError", "invalid key query"));
    };
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;
    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        match profile
            .borrow()
            .idb()
            .get(engine_tx_id, &store_name, &range)
        {
            Ok(Some(bytes)) => Ok(Ok(decode_js_value(agent, &bytes)?)),
            Ok(None) => Ok(Ok(Value::UNDEFINED)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_get_key(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBObjectStore.getKey requires a query");
    }
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    let Some(range) = js_query_to_range(agent, args[0])? else {
        return Err(throw_dom_exception(agent, "DataError", "invalid key query"));
    };
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;
    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        match profile
            .borrow()
            .idb()
            .get_key(engine_tx_id, &store_name, &range)
        {
            Ok(Some(k)) => Ok(Ok(key_to_js_value(agent, &k)?)),
            Ok(None) => Ok(Ok(Value::UNDEFINED)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_get_all(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    let range = js_query_to_range(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let count = parse_optional_count(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;
    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        match profile
            .borrow()
            .idb()
            .get_all(engine_tx_id, &store_name, range.as_ref(), count)
        {
            Ok(items) => {
                let arr = agent.new_array()?;
                for (i, (_key, bytes)) in items.iter().enumerate() {
                    let v = decode_js_value(agent, bytes)?;
                    agent.create_data_property_or_throw(
                        arr,
                        PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
                        v,
                    )?;
                }
                Ok(Ok(Value::object(arr)))
            }
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_get_all_keys(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    let range = js_query_to_range(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let count = parse_optional_count(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;
    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        match profile
            .borrow()
            .idb()
            .get_all_keys(engine_tx_id, &store_name, range.as_ref(), count)
        {
            Ok(keys) => {
                let arr = agent.new_array()?;
                for (i, k) in keys.iter().enumerate() {
                    let v = key_to_js_value(agent, k)?;
                    agent.create_data_property_or_throw(
                        arr,
                        PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
                        v,
                    )?;
                }
                Ok(Ok(Value::object(arr)))
            }
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_count(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    let range = js_query_to_range(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let store_name = handle.name;
    enqueue_tx_request(agent, handle.tx_id, this, move |agent, _| {
        match profile
            .borrow()
            .idb()
            .count(engine_tx_id, &store_name, range.as_ref())
        {
            Ok(n) => Ok(Ok(Value::number(n as f64))),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn store_open_cursor(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    open_cursor_common(agent, this, args, None, false)
}

fn store_open_key_cursor(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    open_cursor_common(agent, this, args, None, true)
}

fn store_create_index(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.len() < 2 {
        return agent.type_error("createIndex requires name and keyPath");
    }
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    if tx.mode != TransactionMode::VersionChange {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "createIndex is only allowed inside a versionchange transaction",
        ));
    }
    let name = to_units(agent, args[0])?;
    let key_path = parse_key_path_arg(agent, args[1])?;
    let mut unique = false;
    let mut multi_entry = false;
    if let Some(opts) = args.get(2).copied().and_then(Value::as_object) {
        let uk = agent.heap.key("unique")?;
        let mk = agent.heap.key("multiEntry")?;
        let uv = agent.get(opts, uk)?;
        let mv = agent.get(opts, mk)?;
        unique = value_to_bool(agent, uv);
        multi_entry = value_to_bool(agent, mv);
    }

    let idx_schema = tx
        .profile
        .borrow_mut()
        .idb_mut()
        .create_index(
            tx.tx_id,
            &handle.name,
            name.clone(),
            key_path.clone(),
            IndexOptions {
                unique,
                multi_entry,
            },
        )
        .map_err(|e| throw_idb_error(agent, &e))?;

    // Backfill existing records in this store into the new index.
    let existing_keys = tx
        .profile
        .borrow()
        .idb()
        .get_all_keys(tx.tx_id, &handle.name, None, None)
        .unwrap_or_default();
    if !existing_keys.is_empty() {
        let mut entries = Vec::with_capacity(existing_keys.len());
        for pk in existing_keys {
            let Ok(only_range) = IdbKeyRange::only(pk.clone()) else {
                continue;
            };
            let bytes = tx
                .profile
                .borrow()
                .idb()
                .get(tx.tx_id, &handle.name, &only_range)
                .ok()
                .flatten();
            if let Some(raw) = bytes {
                let val = decode_js_value(agent, &raw)?;
                let idb_val = js_value_to_idb_value(agent, val)?;
                let idx_keys = extract_index_keys(&idb_val, &key_path, multi_entry)
                    .map_err(|e| throw_idb_error(agent, &e))?;
                entries.push((pk, idx_keys));
            }
        }
        tx.profile
            .borrow_mut()
            .idb_mut()
            .populate_index(tx.tx_id, &handle.name, &name, entries)
            .map_err(|e| throw_idb_error(agent, &e))?;
    }

    with_page(agent, |_, page| {
        if let Some(t) = page
            .indexeddb
            .transactions
            .borrow_mut()
            .get_mut(&handle.tx_id)
        {
            if let Some(st) = t.schema.stores.get_mut(&handle.name) {
                st.indexes.insert(name.clone(), idx_schema);
            }
        }
        Ok(())
    })?;

    new_index_handle(agent, this, handle.tx_id, handle.name, name)
}

fn store_delete_index(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("deleteIndex requires a name");
    }
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    if tx.mode != TransactionMode::VersionChange {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "deleteIndex is only allowed inside a versionchange transaction",
        ));
    }
    let name = to_units(agent, args[0])?;
    tx.profile
        .borrow_mut()
        .idb_mut()
        .delete_index(tx.tx_id, &handle.name, &name)
        .map_err(|e| throw_idb_error(agent, &e))?;
    with_page(agent, |_, page| {
        if let Some(t) = page
            .indexeddb
            .transactions
            .borrow_mut()
            .get_mut(&handle.tx_id)
        {
            if let Some(st) = t.schema.stores.get_mut(&handle.name) {
                st.indexes.remove(&name);
            }
        }
        Ok(Value::UNDEFINED)
    })
}

fn store_index(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBObjectStore.index requires a name");
    }
    let handle = get_store_handle(agent, this)?;
    let tx = ensure_tx_active(agent, handle.tx_id)?;
    let name = to_units(agent, args[0])?;
    let exists = tx
        .schema
        .stores
        .get(&handle.name)
        .is_some_and(|s| s.indexes.contains_key(&name));
    if !exists {
        return Err(throw_dom_exception(
            agent,
            "NotFoundError",
            "index does not exist",
        ));
    }
    new_index_handle(agent, this, handle.tx_id, handle.name, name)
}

fn parse_optional_count(agent: &mut Agent, value: Value) -> JsResult<Option<usize>> {
    if value == Value::UNDEFINED {
        return Ok(None);
    }
    let n = to_unsigned_long(agent, value, IntegerConversion::Wrap)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(n as usize))
}

// ---------------------------------------------------------------------------
// IDBIndex
// ---------------------------------------------------------------------------

fn install_index(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_INDEX,
        None,
        illegal_constructor,
        0,
        &[
            ("name", "get name", index_name),
            ("objectStore", "get objectStore", index_object_store),
            ("keyPath", "get keyPath", index_key_path),
            ("multiEntry", "get multiEntry", index_multi_entry),
            ("unique", "get unique", index_unique),
        ],
        |agent, proto| {
            define_method(agent, proto, "get", index_get, 1)?;
            define_method(agent, proto, "getKey", index_get_key, 1)?;
            define_method(agent, proto, "getAll", index_get_all, 0)?;
            define_method(agent, proto, "getAllKeys", index_get_all_keys, 0)?;
            define_method(agent, proto, "count", index_count, 0)?;
            define_method(agent, proto, "openCursor", index_open_cursor, 0)?;
            define_method(agent, proto, "openKeyCursor", index_open_key_cursor, 0)
        },
    )
}

fn new_index_handle(
    agent: &mut Agent,
    store_obj: Value,
    tx_id: ObjectId,
    store_name: Vec<u16>,
    index_name: Vec<u16>,
) -> JsResult<Value> {
    let proto = prototype(agent, IDB_INDEX)?;
    let obj = agent.new_object_with(Some(proto))?;
    with_page(agent, |_, page| {
        page.indexeddb.indexes.borrow_mut().insert(
            obj,
            IndexHandle {
                store_obj,
                tx_id,
                store_name,
                index_name,
            },
        );
        Ok(Value::object(obj))
    })
}

fn get_index_handle(agent: &mut Agent, this: Value) -> JsResult<IndexHandle> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBIndex receiver");
    };
    with_page(agent, |agent, page| {
        page.indexeddb
            .indexes
            .borrow()
            .get(&obj)
            .cloned()
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected an IDBIndex receiver")
                    .unwrap_err()
            })
    })
}

fn index_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    from_dom_units(agent, &h.index_name)
}

fn index_object_store(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(get_index_handle(agent, this)?.store_obj)
}

fn index_key_path(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    let kp = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .get(&h.tx_id)
            .and_then(|tx| tx.schema.stores.get(&h.store_name))
            .and_then(|s| s.indexes.get(&h.index_name))
            .map(|i| i.key_path.clone()))
    })?;
    key_path_to_js(agent, kp.as_ref())
}

fn index_multi_entry(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    let v = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .get(&h.tx_id)
            .and_then(|tx| tx.schema.stores.get(&h.store_name))
            .and_then(|s| s.indexes.get(&h.index_name))
            .is_some_and(|i| i.multi_entry))
    })?;
    Ok(Value::boolean(v))
}

fn index_unique(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    let v = with_page(agent, |_, page| {
        Ok(page
            .indexeddb
            .transactions
            .borrow()
            .get(&h.tx_id)
            .and_then(|tx| tx.schema.stores.get(&h.store_name))
            .and_then(|s| s.indexes.get(&h.index_name))
            .is_some_and(|i| i.unique))
    })?;
    Ok(Value::boolean(v))
}

fn index_get(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBIndex.get requires a query");
    }
    let h = get_index_handle(agent, this)?;
    let tx = ensure_tx_active(agent, h.tx_id)?;
    let Some(range) = js_query_to_range(agent, args[0])? else {
        return Err(throw_dom_exception(agent, "DataError", "invalid key query"));
    };
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    enqueue_tx_request(agent, h.tx_id, this, move |agent, _| {
        match profile
            .borrow()
            .idb()
            .index_get(engine_tx_id, &h.store_name, &h.index_name, &range)
        {
            Ok(Some(bytes)) => Ok(Ok(decode_js_value(agent, &bytes)?)),
            Ok(None) => Ok(Ok(Value::UNDEFINED)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn index_get_key(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBIndex.getKey requires a query");
    }
    let h = get_index_handle(agent, this)?;
    let tx = ensure_tx_active(agent, h.tx_id)?;
    let Some(range) = js_query_to_range(agent, args[0])? else {
        return Err(throw_dom_exception(agent, "DataError", "invalid key query"));
    };
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    enqueue_tx_request(agent, h.tx_id, this, move |agent, _| {
        match profile.borrow().idb().index_get_key(
            engine_tx_id,
            &h.store_name,
            &h.index_name,
            &range,
        ) {
            Ok(Some(k)) => Ok(Ok(key_to_js_value(agent, &k)?)),
            Ok(None) => Ok(Ok(Value::UNDEFINED)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn index_get_all(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    let tx = ensure_tx_active(agent, h.tx_id)?;
    let range = js_query_to_range(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let count = parse_optional_count(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    enqueue_tx_request(agent, h.tx_id, this, move |agent, _| {
        match profile.borrow().idb().index_get_all(
            engine_tx_id,
            &h.store_name,
            &h.index_name,
            range.as_ref(),
            count,
        ) {
            Ok(items) => {
                let arr = agent.new_array()?;
                for (i, (_idx_k, _pk, bytes)) in items.iter().enumerate() {
                    let v = decode_js_value(agent, bytes)?;
                    agent.create_data_property_or_throw(
                        arr,
                        PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
                        v,
                    )?;
                }
                Ok(Ok(Value::object(arr)))
            }
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn index_get_all_keys(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    let tx = ensure_tx_active(agent, h.tx_id)?;
    let range = js_query_to_range(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let count = parse_optional_count(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    enqueue_tx_request(agent, h.tx_id, this, move |agent, _| {
        match profile.borrow().idb().index_get_all_keys(
            engine_tx_id,
            &h.store_name,
            &h.index_name,
            range.as_ref(),
            count,
        ) {
            Ok(keys) => {
                let arr = agent.new_array()?;
                for (i, (_idx_k, pk)) in keys.iter().enumerate() {
                    let v = key_to_js_value(agent, pk)?;
                    agent.create_data_property_or_throw(
                        arr,
                        PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
                        v,
                    )?;
                }
                Ok(Ok(Value::object(arr)))
            }
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn index_count(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    let tx = ensure_tx_active(agent, h.tx_id)?;
    let range = js_query_to_range(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    enqueue_tx_request(agent, h.tx_id, this, move |agent, _| {
        match profile.borrow().idb().index_count(
            engine_tx_id,
            &h.store_name,
            &h.index_name,
            range.as_ref(),
        ) {
            Ok(n) => Ok(Ok(Value::number(n as f64))),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn index_open_cursor(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    open_cursor_common(agent, this, args, Some(h), false)
}

fn index_open_key_cursor(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let h = get_index_handle(agent, this)?;
    open_cursor_common(agent, this, args, Some(h), true)
}

// ---------------------------------------------------------------------------
// IDBCursor & IDBCursorWithValue
// ---------------------------------------------------------------------------

fn install_cursor(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDB_CURSOR,
        None,
        illegal_constructor,
        0,
        &[
            ("source", "get source", cursor_source),
            ("direction", "get direction", cursor_direction),
            ("key", "get key", cursor_key),
            ("primaryKey", "get primaryKey", cursor_primary_key),
            ("request", "get request", cursor_request),
        ],
        |agent, proto| {
            define_method(agent, proto, "advance", cursor_advance, 1)?;
            define_method(agent, proto, "continue", cursor_continue, 0)?;
            define_method(
                agent,
                proto,
                "continuePrimaryKey",
                cursor_continue_primary_key,
                2,
            )?;
            define_method(agent, proto, "update", cursor_update, 1)?;
            define_method(agent, proto, "delete", cursor_delete, 0)
        },
    )?;
    install_interface(
        agent,
        IDB_CURSOR_WITH_VALUE,
        Some(IDB_CURSOR),
        illegal_constructor,
        0,
        &[("value", "get value", cursor_value)],
        |_, _| Ok(()),
    )
}

fn open_cursor_common(
    agent: &mut Agent,
    source: Value,
    args: &[Value],
    index_handle: Option<IndexHandle>,
    keys_only: bool,
) -> JsResult<Value> {
    let (tx_obj_id, store_name, index_name) = match index_handle {
        Some(ih) => (ih.tx_id, ih.store_name, Some(ih.index_name)),
        None => {
            let sh = get_store_handle(agent, source)?;
            (sh.tx_id, sh.name, None)
        }
    };
    let tx = ensure_tx_active(agent, tx_obj_id)?;
    let range = js_query_to_range(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let direction = parse_direction(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;

    enqueue_tx_request(agent, tx_obj_id, source, move |agent, req_id| {
        let res = profile.borrow_mut().idb_mut().open_cursor(
            engine_tx_id,
            &store_name,
            index_name.as_deref(),
            range,
            direction,
            keys_only,
        );
        match res {
            Ok((cursor_id, Some(rec))) => {
                let proto = prototype(
                    agent,
                    if keys_only {
                        IDB_CURSOR
                    } else {
                        IDB_CURSOR_WITH_VALUE
                    },
                )?;
                let obj = agent.new_object_with(Some(proto))?;
                with_page(agent, |_, page| {
                    page.indexeddb.cursors.borrow_mut().insert(
                        obj,
                        CursorHandle {
                            tx_id: tx_obj_id,
                            cursor_id,
                            source,
                            request: Value::object(req_id),
                            direction,
                            keys_only,
                            current: Some(rec),
                            got_value: true,
                        },
                    );
                    Ok(())
                })?;
                Ok(Ok(Value::object(obj)))
            }
            Ok((_, None)) => Ok(Ok(Value::NULL)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn get_cursor_handle(agent: &mut Agent, this: Value) -> JsResult<(ObjectId, CursorHandle)> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected an IDBCursor receiver");
    };
    with_page(agent, |agent, page| {
        page.indexeddb
            .cursors
            .borrow()
            .get(&obj)
            .cloned()
            .map(|h| (obj, h))
            .ok_or_else(|| {
                agent
                    .type_error::<()>("expected an IDBCursor receiver")
                    .unwrap_err()
            })
    })
}

fn cursor_source(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(get_cursor_handle(agent, this)?.1.source)
}

fn cursor_direction(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, h) = get_cursor_handle(agent, this)?;
    agent.string(direction_to_str(h.direction))
}

fn cursor_key(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, h) = get_cursor_handle(agent, this)?;
    match h.current {
        Some(rec) => key_to_js_value(agent, &rec.key),
        None => Ok(Value::UNDEFINED),
    }
}

fn cursor_primary_key(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, h) = get_cursor_handle(agent, this)?;
    match h.current {
        Some(rec) => key_to_js_value(agent, &rec.primary_key),
        None => Ok(Value::UNDEFINED),
    }
}

fn cursor_request(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(get_cursor_handle(agent, this)?.1.request)
}

fn cursor_value(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, h) = get_cursor_handle(agent, this)?;
    if h.keys_only {
        return agent.type_error("expected an IDBCursorWithValue receiver");
    }
    match h.current.and_then(|r| r.value) {
        Some(bytes) => decode_js_value(agent, &bytes),
        None => Ok(Value::UNDEFINED),
    }
}

fn iterate_cursor(
    agent: &mut Agent,
    cursor_obj_id: ObjectId,
    h: CursorHandle,
    step: impl FnOnce(
        &mut rustic_storage::idb::IdbEngine,
        TransactionId,
        CursorId,
    ) -> Result<Option<CursorRecord>, IdbError>
    + 'static,
) -> JsResult<Value> {
    let tx = ensure_tx_active(agent, h.tx_id)?;
    if !h.got_value {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "cursor is currently iterating or exhausted",
        ));
    }
    with_page(agent, |_, page| {
        if let Some(c) = page.indexeddb.cursors.borrow_mut().get_mut(&cursor_obj_id) {
            c.got_value = false;
        }
        if let Some(t) = page.indexeddb.transactions.borrow_mut().get_mut(&h.tx_id) {
            t.pending_requests = t.pending_requests.saturating_add(1);
        }
        Ok(())
    })?;
    let Some(req_id) = h.request.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    with_page(agent, |_, page| {
        if let Some(rec) = page.indexeddb.requests.borrow_mut().get_mut(&req_id) {
            rec.done = false;
        }
        Ok(())
    })?;

    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let tx_obj_id = h.tx_id;
    let cursor_id = h.cursor_id;
    let cell = Rc::new(RefCell::new(Some(step)));

    schedule_idb_task(agent, move |agent| {
        let Some(f) = cell.borrow_mut().take() else {
            return Ok(());
        };
        let res = f(profile.borrow_mut().idb_mut(), engine_tx_id, cursor_id);
        with_page(agent, |_, page| {
            if let Some(t) = page.indexeddb.transactions.borrow_mut().get_mut(&tx_obj_id) {
                t.pending_requests = t.pending_requests.saturating_sub(1);
            }
            Ok(())
        })?;
        match res {
            Ok(Some(rec)) => {
                with_page(agent, |_, page| {
                    if let Some(c) = page.indexeddb.cursors.borrow_mut().get_mut(&cursor_obj_id) {
                        c.current = Some(rec);
                        c.got_value = true;
                    }
                    Ok(())
                })?;
                finish_request_success(agent, req_id, Value::object(cursor_obj_id))?;
            }
            Ok(None) => {
                with_page(agent, |_, page| {
                    if let Some(c) = page.indexeddb.cursors.borrow_mut().get_mut(&cursor_obj_id) {
                        c.current = None;
                        c.got_value = false;
                    }
                    Ok(())
                })?;
                finish_request_success(agent, req_id, Value::NULL)?;
            }
            Err(err) => {
                let ex = idb_error_to_dom_exception(agent, &err)?;
                finish_request_error(agent, req_id, ex)?;
            }
        }
        schedule_auto_commit(agent, tx_obj_id)?;
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn cursor_advance(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (obj, h) = get_cursor_handle(agent, this)?;
    let count = to_unsigned_long(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        IntegerConversion::Wrap,
    )?;
    if count == 0 {
        return agent.type_error("IDBCursor.advance count must be > 0");
    }
    iterate_cursor(agent, obj, h, move |idb, tx, cid| {
        idb.cursor_advance(tx, cid, count as usize)
    })
}

fn cursor_continue(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (obj, h) = get_cursor_handle(agent, this)?;
    let key = match args.first().copied().unwrap_or(Value::UNDEFINED) {
        v if v == Value::UNDEFINED => None,
        v => Some(js_value_to_key(agent, v)?),
    };
    iterate_cursor(agent, obj, h, move |idb, tx, cid| {
        idb.cursor_continue(tx, cid, key)
    })
}

fn cursor_continue_primary_key(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (obj, h) = get_cursor_handle(agent, this)?;
    if args.len() < 2 {
        return agent.type_error("continuePrimaryKey requires key and primaryKey");
    }
    let key = js_value_to_key(agent, args[0])?;
    let pk = js_value_to_key(agent, args[1])?;
    iterate_cursor(agent, obj, h, move |idb, tx, cid| {
        idb.cursor_continue_primary_key(tx, cid, key, pk)
    })
}

fn cursor_update(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return agent.type_error("IDBCursor.update requires a value");
    }
    let (_, h) = get_cursor_handle(agent, this)?;
    let tx = ensure_tx_active(agent, h.tx_id)?;
    if tx.mode == TransactionMode::ReadOnly {
        return Err(throw_dom_exception(
            agent,
            "ReadOnlyError",
            "cannot update cursor inside a readonly transaction",
        ));
    }
    if h.keys_only || !h.got_value {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "cannot update key-only or exhausted cursor",
        ));
    }
    let cloned = structured_clone::clone_value(agent, args[0])?;
    let idb_val = js_value_to_idb_value(agent, cloned)?;
    let encoded = encode_js_value(agent, cloned)?;

    // Resolve store name from cursor source (either store or index).
    let store_name = if let Ok(sh) = get_store_handle(agent, h.source) {
        sh.name
    } else if let Ok(ih) = get_index_handle(agent, h.source) {
        ih.store_name
    } else {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "cursor source is invalid",
        ));
    };
    let mut index_entries = BTreeMap::new();
    let mut inline_key = None;
    if let Some(store_schema) = tx.schema.stores.get(&store_name) {
        if let Some(kp) = &store_schema.key_path {
            inline_key = evaluate_key_path(&idb_val, kp).map_err(|e| throw_idb_error(agent, &e))?;
        }
        for (idx_name, idx_schema) in &store_schema.indexes {
            let keys = extract_index_keys(&idb_val, &idx_schema.key_path, idx_schema.multi_entry)
                .map_err(|e| throw_idb_error(agent, &e))?;
            index_entries.insert(idx_name.clone(), keys);
        }
    }

    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let cursor_id = h.cursor_id;
    enqueue_tx_request(agent, h.tx_id, this, move |agent, _| {
        match profile.borrow_mut().idb_mut().cursor_update(
            engine_tx_id,
            cursor_id,
            encoded,
            index_entries,
            inline_key,
        ) {
            Ok(k) => Ok(Ok(key_to_js_value(agent, &k)?)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}

fn cursor_delete(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, h) = get_cursor_handle(agent, this)?;
    let tx = ensure_tx_active(agent, h.tx_id)?;
    if tx.mode == TransactionMode::ReadOnly {
        return Err(throw_dom_exception(
            agent,
            "ReadOnlyError",
            "cannot delete cursor inside a readonly transaction",
        ));
    }
    if h.keys_only || !h.got_value {
        return Err(throw_dom_exception(
            agent,
            "InvalidStateError",
            "cannot delete key-only or exhausted cursor",
        ));
    }
    let profile = tx.profile;
    let engine_tx_id = tx.tx_id;
    let cursor_id = h.cursor_id;
    enqueue_tx_request(agent, h.tx_id, this, move |agent, _| {
        match profile
            .borrow_mut()
            .idb_mut()
            .cursor_delete(engine_tx_id, cursor_id)
        {
            Ok(()) => Ok(Ok(Value::UNDEFINED)),
            Err(err) => Ok(Err(idb_error_to_dom_exception(agent, &err)?)),
        }
    })
}
