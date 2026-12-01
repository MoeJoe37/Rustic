//! Drag and Drop (HTML §6.11): `DataTransfer`, `DataTransferItem`,
//! `DataTransferItemList`, `DragEvent`, and `HTMLElement.draggable`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustic_js::runtime::{Agent, JsResult, ObjectId, PropertyDescriptor, PropertyKey, Value};

use super::blob;
use super::events::{self, PrivateArray, define_method, with_root};
use super::{
    element_handle, illegal_constructor, install_interface, prototype, required_arg, with_page,
    with_tree_read, with_tree_write,
};
use crate::dom_exception;
use crate::webidl::{IntegerConversion, coerce_string, to_long, to_unsigned_long};

const DATA_TRANSFER: &str = "DataTransfer";
const DATA_TRANSFER_ITEM: &str = "DataTransferItem";
const DATA_TRANSFER_ITEM_LIST: &str = "DataTransferItemList";
const DRAG_EVENT: &str = "DragEvent";

const MAX_ITEMS: usize = 1024;

#[derive(Clone)]
enum ItemKind {
    String(String),
    File(Value),
}

struct ItemEntry {
    mime_type: String,
    kind: ItemKind,
}

struct DataTransferState {
    drop_effect: RefCell<String>,
    effect_allowed: RefCell<String>,
    items: RefCell<Vec<ItemEntry>>,
    item_list: Cell<Value>,
}

fn trace_data_transfer(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(dt) = state.downcast_ref::<DataTransferState>() {
        visit(dt.item_list.get());
        for entry in dt.items.borrow().iter() {
            if let ItemKind::File(file) = entry.kind {
                visit(file);
            }
        }
    }
}

struct ItemObject {
    kind: &'static str,
    mime_type: String,
    data: ItemKind,
}

fn trace_item(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(item) = state.downcast_ref::<ItemObject>() {
        if let ItemKind::File(file) = item.data {
            visit(file);
        }
    }
}

struct ItemListObject {
    owner: Value,
}

fn trace_item_list(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(list) = state.downcast_ref::<ItemListObject>() {
        visit(list.owner);
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    // HTMLElement.prototype.draggable
    let html_el = prototype(agent, "HTMLElement")?;
    let get = Value::object(agent.new_native_function(get_draggable, "get draggable", 0)?);
    let set = Value::object(agent.new_native_function(set_draggable, "set draggable", 1)?);
    let key = agent.heap.key("draggable")?;
    agent.define_property_or_throw(
        html_el,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )?;

    // DataTransferItem
    install_interface(
        agent,
        DATA_TRANSFER_ITEM,
        None,
        illegal_constructor,
        0,
        &[
            ("kind", "get kind", item_kind),
            ("type", "get type", item_type),
        ],
        |agent, proto| {
            define_method(agent, proto, "getAsString", item_get_as_string, 1)?;
            define_method(agent, proto, "getAsFile", item_get_as_file, 0)
        },
    )?;

    // DataTransferItemList
    install_interface(
        agent,
        DATA_TRANSFER_ITEM_LIST,
        None,
        illegal_constructor,
        0,
        &[("length", "get length", item_list_length)],
        |agent, proto| {
            define_method(agent, proto, "add", item_list_add, 1)?;
            define_method(agent, proto, "remove", item_list_remove, 1)?;
            define_method(agent, proto, "clear", item_list_clear, 0)?;
            let iter = Value::object(agent.new_native_function(
                item_list_iterator,
                "[Symbol.iterator]",
                0,
            )?);
            let sym = PropertyKey::Symbol(agent.symbols.iterator);
            agent.define_property_or_throw(proto, sym, PropertyDescriptor::data(iter))
        },
    )?;

    // DataTransfer
    install_interface(
        agent,
        DATA_TRANSFER,
        None,
        construct_data_transfer,
        0,
        &[
            ("items", "get items", dt_items),
            ("types", "get types", dt_types),
            ("files", "get files", dt_files),
        ],
        |agent, proto| {
            let get_drop = Value::object(agent.new_native_function(
                dt_get_drop_effect,
                "get dropEffect",
                0,
            )?);
            let set_drop = Value::object(agent.new_native_function(
                dt_set_drop_effect,
                "set dropEffect",
                1,
            )?);
            let k = agent.heap.key("dropEffect")?;
            agent.define_property_or_throw(
                proto,
                k,
                PropertyDescriptor::accessor(get_drop, set_drop, true, true),
            )?;
            let get_eff = Value::object(agent.new_native_function(
                dt_get_effect_allowed,
                "get effectAllowed",
                0,
            )?);
            let set_eff = Value::object(agent.new_native_function(
                dt_set_effect_allowed,
                "set effectAllowed",
                1,
            )?);
            let k = agent.heap.key("effectAllowed")?;
            agent.define_property_or_throw(
                proto,
                k,
                PropertyDescriptor::accessor(get_eff, set_eff, true, true),
            )?;
            define_method(agent, proto, "getData", dt_get_data, 1)?;
            define_method(agent, proto, "setData", dt_set_data, 2)?;
            define_method(agent, proto, "clearData", dt_clear_data, 0)?;
            define_method(agent, proto, "setDragImage", dt_set_drag_image, 3)
        },
    )?;

    // DragEvent (inherits MouseEvent)
    install_interface(
        agent,
        DRAG_EVENT,
        Some("MouseEvent"),
        construct_drag_event,
        1,
        &[("dataTransfer", "get dataTransfer", drag_event_data_transfer)],
        |_, _| Ok(()),
    )
}

// ---- HTMLElement.draggable -------------------------------------------------

fn get_draggable(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, node) = element_handle(agent, this)?;
    let result = with_tree_read(agent, |doc| {
        let Some(rustic_dom::NodeKind::Element(el)) =
            doc.node(node).ok().map(rustic_dom::Node::kind)
        else {
            return Ok(false);
        };
        let mut attr_val: Option<String> = None;
        let mut has_href = false;
        for attr in el.attributes() {
            if attr.name().namespace().is_none() {
                let local = attr.name().local();
                if local.eq_ignore_ascii_case("draggable") {
                    attr_val = Some(String::from_utf16_lossy(attr.value().as_units()));
                } else if local.eq_ignore_ascii_case("href") {
                    has_href = true;
                }
            }
        }
        if let Some(attr) = attr_val {
            if attr.eq_ignore_ascii_case("true") {
                return Ok(true);
            }
            if attr.eq_ignore_ascii_case("false") {
                return Ok(false);
            }
        }
        // HTML §6.11.7: auto state is true for img and a[href], false otherwise.
        let tag = el.name().local();
        let default_drag =
            tag.eq_ignore_ascii_case("img") || (tag.eq_ignore_ascii_case("a") && has_href);
        Ok(default_drag)
    })?;
    Ok(Value::boolean(result))
}

fn set_draggable(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (_, node) = element_handle(agent, this)?;
    let val = agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
    let attr_val = if val { "true" } else { "false" };
    with_tree_write(agent, |doc| {
        if let Ok(qname) = rustic_dom::QualifiedName::from_parsed(None, None, "draggable") {
            let _ = doc.set_attribute(node, qname, rustic_dom::DomString::from(attr_val));
        }
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

// ---- DataTransfer ----------------------------------------------------------

fn normalize_format(format: &str) -> String {
    let lower = format.to_ascii_lowercase();
    match lower.as_str() {
        "text" => "text/plain".to_owned(),
        "url" => "text/uri-list".to_owned(),
        _ => lower,
    }
}

fn dt_state(agent: &Agent, value: Value) -> Option<Rc<DataTransferState>> {
    agent.host_state(value.as_object()?, DATA_TRANSFER)
}

fn this_dt(agent: &mut Agent, value: Value) -> JsResult<Rc<DataTransferState>> {
    match dt_state(agent, value) {
        Some(s) => Ok(s),
        None => agent.type_error("expected a DataTransfer"),
    }
}

fn construct_data_transfer(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("DataTransfer requires new");
    };
    let proto = agent.host_prototype_from_new_target(DATA_TRANSFER, new_target)?;
    let dt_obj = agent.new_traced_host_state(
        DATA_TRANSFER,
        proto,
        DataTransferState {
            drop_effect: RefCell::new("none".to_owned()),
            effect_allowed: RefCell::new("none".to_owned()),
            items: RefCell::default(),
            item_list: Cell::new(Value::UNDEFINED),
        },
        0,
        Some(trace_data_transfer),
    )?;
    let dt_val = Value::object(dt_obj);
    with_root(agent, dt_val, |agent| {
        let list_proto = prototype(agent, DATA_TRANSFER_ITEM_LIST)?;
        let list_obj = agent.new_traced_host_state(
            DATA_TRANSFER_ITEM_LIST,
            list_proto,
            ItemListObject { owner: dt_val },
            0,
            Some(trace_item_list),
        )?;
        dt_state(agent, dt_val)
            .expect("DataTransfer state")
            .item_list
            .set(Value::object(list_obj));
        Ok(dt_val)
    })
}

fn dt_get_drop_effect(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let s = dt.drop_effect.borrow().clone();
    agent.string(&s)
}

fn dt_set_drop_effect(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let text = agent.heap.string(s).to_text();
    if matches!(text.as_str(), "none" | "copy" | "link" | "move") {
        *dt.drop_effect.borrow_mut() = text;
    }
    Ok(Value::UNDEFINED)
}

fn dt_get_effect_allowed(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let s = dt.effect_allowed.borrow().clone();
    agent.string(&s)
}

fn dt_set_effect_allowed(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let s = coerce_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let text = agent.heap.string(s).to_text();
    if matches!(
        text.as_str(),
        "none"
            | "copy"
            | "copyLink"
            | "copyMove"
            | "link"
            | "linkMove"
            | "move"
            | "all"
            | "uninitialized"
    ) {
        *dt.effect_allowed.borrow_mut() = text;
    }
    Ok(Value::UNDEFINED)
}

fn dt_items(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this_dt(agent, this)?.item_list.get())
}

fn dt_types(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let mut types: Vec<String> = Vec::new();
    let mut has_files = false;
    for entry in dt.items.borrow().iter() {
        match entry.kind {
            ItemKind::String(_) => {
                if !types.contains(&entry.mime_type) {
                    types.push(entry.mime_type.clone());
                }
            }
            ItemKind::File(_) => has_files = true,
        }
    }
    if has_files {
        types.push("Files".to_owned());
    }
    let mut vals = Vec::with_capacity(types.len());
    for t in &types {
        vals.push(agent.string(t)?);
    }
    let arr = agent.create_array_from_list(&vals)?;
    Ok(Value::object(arr))
}

fn dt_files(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let files: Vec<Value> = dt
        .items
        .borrow()
        .iter()
        .filter_map(|entry| match entry.kind {
            ItemKind::File(v) => Some(v),
            ItemKind::String(_) => None,
        })
        .collect();
    let arr = agent.create_array_from_list(&files)?;
    let val = Value::object(arr);
    with_root(agent, val, |agent| {
        define_method(agent, arr, "item", file_list_item, 1)?;
        Ok(val)
    })
}

fn file_list_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a FileList");
    };
    let idx = to_unsigned_long(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        IntegerConversion::Wrap,
    )?;
    let v = agent.get(obj, PropertyKey::Index(idx))?;
    Ok(if v == Value::UNDEFINED {
        Value::NULL
    } else {
        v
    })
}

fn dt_get_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    let s = coerce_string(agent, raw)?;
    let format = normalize_format(&agent.heap.string(s).to_text());
    let items = dt.items.borrow();
    for entry in items.iter() {
        if entry.mime_type == format {
            if let ItemKind::String(ref data) = entry.kind {
                let out = data.clone();
                drop(items);
                return agent.string(&out);
            }
        }
    }
    drop(items);
    agent.string("")
}

fn dt_set_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    let fmt_val = required_arg(agent, args, 0)?;
    let data_val = required_arg(agent, args, 1)?;
    let fmt_s = coerce_string(agent, fmt_val)?;
    let format = normalize_format(&agent.heap.string(fmt_s).to_text());
    let data_s = coerce_string(agent, data_val)?;
    let data = agent.heap.string(data_s).to_text();
    let mut items = dt.items.borrow_mut();
    items.retain(|e| !(matches!(e.kind, ItemKind::String(_)) && e.mime_type == format));
    if items.len() < MAX_ITEMS {
        items.push(ItemEntry {
            mime_type: format,
            kind: ItemKind::String(data),
        });
    }
    drop(items);
    sync_item_list_indices(agent, dt.item_list.get(), &dt)?;
    Ok(Value::UNDEFINED)
}

fn dt_clear_data(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let dt = this_dt(agent, this)?;
    if let Some(&arg0) = args.first().filter(|&&v| v != Value::UNDEFINED) {
        let s = coerce_string(agent, arg0)?;
        let format = normalize_format(&agent.heap.string(s).to_text());
        dt.items
            .borrow_mut()
            .retain(|e| !(matches!(e.kind, ItemKind::String(_)) && e.mime_type == format));
    } else {
        dt.items
            .borrow_mut()
            .retain(|e| !matches!(e.kind, ItemKind::String(_)));
    }
    sync_item_list_indices(agent, dt.item_list.get(), &dt)?;
    Ok(Value::UNDEFINED)
}

fn dt_set_drag_image(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this_dt(agent, this)?;
    let image = required_arg(agent, args, 0)?;
    let _ = element_handle(agent, image)?;
    let x = required_arg(agent, args, 1)?;
    let y = required_arg(agent, args, 2)?;
    let _ = to_long(agent, x, IntegerConversion::Wrap)?;
    let _ = to_long(agent, y, IntegerConversion::Wrap)?;
    Ok(Value::UNDEFINED)
}

// ---- DataTransferItem & DataTransferItemList -------------------------------

fn make_item_object(agent: &mut Agent, entry: &ItemEntry) -> JsResult<Value> {
    let proto = prototype(agent, DATA_TRANSFER_ITEM)?;
    let kind = match entry.kind {
        ItemKind::String(_) => "string",
        ItemKind::File(_) => "file",
    };
    let obj = agent.new_traced_host_state(
        DATA_TRANSFER_ITEM,
        proto,
        ItemObject {
            kind,
            mime_type: entry.mime_type.clone(),
            data: entry.kind.clone(),
        },
        0,
        Some(trace_item),
    )?;
    Ok(Value::object(obj))
}

fn sync_item_list_indices(
    agent: &mut Agent,
    list_val: Value,
    dt: &DataTransferState,
) -> JsResult<()> {
    let Some(list_obj) = list_val.as_object() else {
        return Ok(());
    };
    let entries: Vec<(String, ItemKind)> = dt
        .items
        .borrow()
        .iter()
        .map(|e| (e.mime_type.clone(), e.kind.clone()))
        .collect();
    for (i, (mime_type, kind)) in entries.iter().enumerate() {
        let entry = ItemEntry {
            mime_type: mime_type.clone(),
            kind: kind.clone(),
        };
        let item = make_item_object(agent, &entry)?;
        agent.define_property_or_throw(
            list_obj,
            PropertyKey::Index(i as u32),
            PropertyDescriptor::data(item),
        )?;
    }
    // Remove any stale trailing index up to +16
    let len = entries.len() as u32;
    for i in len..len.saturating_add(16) {
        let key = PropertyKey::Index(i);
        if agent.get(list_obj, key)? == Value::UNDEFINED {
            break;
        }
        let _ = agent.delete(list_obj, key);
    }
    Ok(())
}

fn this_item(agent: &mut Agent, value: Value) -> JsResult<Rc<ItemObject>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<ItemObject>(o, DATA_TRANSFER_ITEM))
    {
        Some(i) => Ok(i),
        None => agent.type_error("expected a DataTransferItem"),
    }
}

fn item_kind(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let kind = this_item(agent, this)?.kind;
    agent.string(kind)
}

fn item_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let t = this_item(agent, this)?.mime_type.clone();
    agent.string(&t)
}

fn item_get_as_string(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let item = this_item(agent, this)?;
    let cb = args.first().copied().unwrap_or(Value::UNDEFINED);
    if cb.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !agent.is_callable(cb) {
        return agent.type_error("callback must be a function");
    }
    if let ItemKind::String(ref text) = item.data {
        let s = agent.string(text)?;
        let _ = agent.call(cb, Value::UNDEFINED, &[s])?;
    }
    Ok(Value::UNDEFINED)
}

fn item_get_as_file(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let item = this_item(agent, this)?;
    Ok(match item.data {
        ItemKind::File(v) => v,
        ItemKind::String(_) => Value::NULL,
    })
}

fn this_item_list_owner(
    agent: &mut Agent,
    value: Value,
) -> JsResult<(Value, Rc<DataTransferState>)> {
    let list = value
        .as_object()
        .and_then(|o| agent.host_state::<ItemListObject>(o, DATA_TRANSFER_ITEM_LIST));
    let Some(list) = list else {
        return agent.type_error("expected a DataTransferItemList");
    };
    let dt = this_dt(agent, list.owner)?;
    Ok((value, dt))
}

fn item_list_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, dt) = this_item_list_owner(agent, this)?;
    Ok(Value::number(dt.items.borrow().len() as f64))
}

fn item_list_add(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (list_val, dt) = this_item_list_owner(agent, this)?;
    let first = required_arg(agent, args, 0)?;
    let entry = if let Some(blob_data) = blob::find(agent, first) {
        if blob_data.file.is_none() {
            return agent.type_error("DataTransferItemList.add expects a File or (string, type)");
        }
        ItemEntry {
            mime_type: blob_data.media_type.clone(),
            kind: ItemKind::File(first),
        }
    } else {
        let second = required_arg(agent, args, 1)?;
        let data_s = coerce_string(agent, first)?;
        let data = agent.heap.string(data_s).to_text();
        let type_s = coerce_string(agent, second)?;
        let mime_type = agent.heap.string(type_s).to_text().to_ascii_lowercase();
        let duplicate = dt
            .items
            .borrow()
            .iter()
            .any(|e| matches!(e.kind, ItemKind::String(_)) && e.mime_type == mime_type);
        if duplicate {
            let err = dom_exception::new(
                agent,
                "NotSupportedError",
                "An item of that string type already exists",
            )?;
            return Err(rustic_js::runtime::Abrupt::Throw(err));
        }
        ItemEntry {
            mime_type,
            kind: ItemKind::String(data),
        }
    };
    let item_val = make_item_object(agent, &entry)?;
    {
        let mut items = dt.items.borrow_mut();
        if items.len() < MAX_ITEMS {
            items.push(entry);
        }
    }
    sync_item_list_indices(agent, list_val, &dt)?;
    Ok(item_val)
}

fn item_list_remove(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (list_val, dt) = this_item_list_owner(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    let index = to_unsigned_long(agent, raw, IntegerConversion::Wrap)? as usize;
    {
        let mut items = dt.items.borrow_mut();
        if index < items.len() {
            items.remove(index);
        }
    }
    sync_item_list_indices(agent, list_val, &dt)?;
    Ok(Value::UNDEFINED)
}

fn item_list_clear(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (list_val, dt) = this_item_list_owner(agent, this)?;
    dt.items.borrow_mut().clear();
    sync_item_list_indices(agent, list_val, &dt)?;
    Ok(Value::UNDEFINED)
}

fn item_list_iterator(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let (_, dt) = this_item_list_owner(agent, this)?;
    let snapshot: Vec<(String, ItemKind)> = dt
        .items
        .borrow()
        .iter()
        .map(|e| (e.mime_type.clone(), e.kind.clone()))
        .collect();
    let mut vals = Vec::with_capacity(snapshot.len());
    for (mime_type, kind) in snapshot {
        vals.push(make_item_object(agent, &ItemEntry { mime_type, kind })?);
    }
    let arr = agent.create_array_from_list(&vals)?;
    let iter_key = PropertyKey::Symbol(agent.symbols.iterator);
    let iter_fn = agent.get(arr, iter_key)?;
    agent.call(iter_fn, Value::object(arr), &[])
}

// ---- DragEvent -------------------------------------------------------------

fn opt(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<Value> {
    match obj {
        Some(o) => {
            let k = agent.heap.key(name)?;
            agent.get(o, k)
        }
        None => Ok(Value::UNDEFINED),
    }
}

fn construct_drag_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("DragEvent requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let options = input.as_object();
        let detail_v = opt(agent, options, "detail")?;
        let detail = to_long(agent, detail_v, IntegerConversion::Wrap)?;
        let view_v = opt(agent, options, "view")?;
        let view = if view_v.is_nullish() {
            Value::NULL
        } else {
            with_page(agent, |agent, page| {
                if view_v == page.window {
                    Ok(view_v)
                } else {
                    agent.type_error("view must be a Window")
                }
            })?
        };
        let ctrl_v = opt(agent, options, "ctrlKey")?;
        let ctrl = Value::boolean(agent.to_boolean(ctrl_v));
        let alt_v = opt(agent, options, "altKey")?;
        let alt = Value::boolean(agent.to_boolean(alt_v));
        let shift_v = opt(agent, options, "shiftKey")?;
        let shift = Value::boolean(agent.to_boolean(shift_v));
        let meta_v = opt(agent, options, "metaKey")?;
        let meta = Value::boolean(agent.to_boolean(meta_v));
        let cx_v = opt(agent, options, "clientX")?;
        let client_x = Value::number(f64::from(to_long(agent, cx_v, IntegerConversion::Wrap)?));
        let cy_v = opt(agent, options, "clientY")?;
        let client_y = Value::number(f64::from(to_long(agent, cy_v, IntegerConversion::Wrap)?));
        let btn_v = opt(agent, options, "button")?;
        let button = Value::number(f64::from(
            (to_unsigned_long(agent, btn_v, IntegerConversion::Wrap)? & 0xffff) as i16,
        ));
        let btns_v = opt(agent, options, "buttons")?;
        let buttons = Value::number(f64::from(
            (to_unsigned_long(agent, btns_v, IntegerConversion::Wrap)? & 0xffff) as u16,
        ));
        let dt_val = opt(agent, options, "dataTransfer")?;
        let data_transfer = if dt_val.is_nullish() {
            Value::NULL
        } else if dt_state(agent, dt_val).is_some() {
            dt_val
        } else {
            return agent.type_error("DragEventInit.dataTransfer must be a DataTransfer or null");
        };
        let extra = PrivateArray::new(
            agent,
            &[
                view,
                ctrl,
                alt,
                shift,
                meta,
                client_x,
                client_y,
                button,
                buttons,
                data_transfer,
            ],
        )?;
        with_root(agent, extra.value(), |agent| {
            let proto = agent.host_prototype_from_new_target(DRAG_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags | events::UI_FLAG | events::MOUSE_FLAG,
                Value::number(f64::from(detail)),
                extra.value(),
            )
        })
    })
}

fn drag_event_data_transfer(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return agent.type_error("expected a DragEvent");
    };
    arr.get(agent, 9)
}
