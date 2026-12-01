//! Pointer capture (`Element.setPointerCapture`, `releasePointerCapture`,
//! `hasPointerCapture`) and W3C Touch Events (`Touch`, `TouchList`,
//! `TouchEvent`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rustic_dom::NodeId;
use rustic_js::runtime::{Agent, JsResult, ObjectId, PropertyDescriptor, PropertyKey, Value};

use super::events::{self, define_method, with_root, PrivateArray};
use super::{
    illegal_constructor, install_interface, prototype, required_arg, with_page, with_tree_read,
};
use crate::dom_exception;
use crate::webidl::{coerce_string, to_long, to_unsigned_long, IntegerConversion};

const TOUCH: &str = "Touch";
const TOUCH_LIST: &str = "TouchList";
const TOUCH_EVENT: &str = "TouchEvent";

const MAX_ACTIVE_POINTERS: usize = 256;
const MAX_TOUCHES: usize = 256;

/// Active pointer tracking and element pointer capture state on `Page`.
#[derive(Debug, Default)]
pub(super) struct PointerCaptureState {
    active: RefCell<HashSet<i32>>,
    captures: RefCell<HashMap<i32, NodeId>>,
}

impl PointerCaptureState {
    pub(super) fn set_active(&self, pointer_id: i32, active: bool) {
        if active {
            let mut set = self.active.borrow_mut();
            if set.len() < MAX_ACTIVE_POINTERS {
                set.insert(pointer_id);
            }
        } else {
            self.active.borrow_mut().remove(&pointer_id);
            self.captures.borrow_mut().remove(&pointer_id);
        }
    }

    pub(super) fn is_active(&self, pointer_id: i32) -> bool {
        self.active.borrow().contains(&pointer_id)
    }
}

/// Host hook: mark a pointer ID as active (e.g. on `pointerdown`) or inactive
/// (on `pointerup`/`pointercancel`).
pub(super) fn set_active_pointer(agent: &mut Agent, pointer_id: i32, active: bool) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.pointer_capture.set_active(pointer_id, active);
        Ok(())
    })
}

/// Host hook: query which element currently holds pointer capture for `pointer_id`.
pub(super) fn captured_element(agent: &mut Agent, pointer_id: i32) -> JsResult<Option<NodeId>> {
    with_page(agent, |_, page| {
        Ok(page
            .pointer_capture
            .captures
            .borrow()
            .get(&pointer_id)
            .copied())
    })
}

struct TouchData {
    identifier: i32,
    target: Value,
    screen_x: f64,
    screen_y: f64,
    client_x: f64,
    client_y: f64,
    page_x: f64,
    page_y: f64,
    radius_x: f64,
    radius_y: f64,
    rotation_angle: f64,
    force: f64,
}

fn trace_touch(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(touch) = state.downcast_ref::<TouchData>() {
        visit(touch.target);
    }
}

struct TouchListData {
    items: Vec<Value>,
}

fn trace_touch_list(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(list) = state.downcast_ref::<TouchListData>() {
        for &item in &list.items {
            visit(item);
        }
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    // Element pointer capture methods
    let element = prototype(agent, "Element")?;
    define_method(agent, element, "setPointerCapture", set_pointer_capture, 1)?;
    define_method(
        agent,
        element,
        "releasePointerCapture",
        release_pointer_capture,
        1,
    )?;
    define_method(agent, element, "hasPointerCapture", has_pointer_capture, 1)?;

    // Touch
    install_interface(
        agent,
        TOUCH,
        None,
        construct_touch,
        1,
        &[
            ("identifier", "get identifier", touch_identifier),
            ("target", "get target", touch_target),
            ("screenX", "get screenX", touch_f64::<0>),
            ("screenY", "get screenY", touch_f64::<1>),
            ("clientX", "get clientX", touch_f64::<2>),
            ("clientY", "get clientY", touch_f64::<3>),
            ("pageX", "get pageX", touch_f64::<4>),
            ("pageY", "get pageY", touch_f64::<5>),
            ("radiusX", "get radiusX", touch_f64::<6>),
            ("radiusY", "get radiusY", touch_f64::<7>),
            ("rotationAngle", "get rotationAngle", touch_f64::<8>),
            ("force", "get force", touch_f64::<9>),
        ],
        |_, _| Ok(()),
    )?;

    // TouchList
    install_interface(
        agent,
        TOUCH_LIST,
        None,
        illegal_constructor,
        0,
        &[("length", "get length", touch_list_length)],
        |agent, proto| {
            define_method(agent, proto, "item", touch_list_item, 1)?;
            let iter = Value::object(agent.new_native_function(
                touch_list_iterator,
                "[Symbol.iterator]",
                0,
            )?);
            let sym = PropertyKey::Symbol(agent.symbols.iterator);
            agent.define_property_or_throw(proto, sym, PropertyDescriptor::data(iter))
        },
    )?;

    // TouchEvent (inherits UIEvent)
    install_interface(
        agent,
        TOUCH_EVENT,
        Some("UIEvent"),
        construct_touch_event,
        1,
        &[
            ("touches", "get touches", touch_event_slot::<5>),
            ("targetTouches", "get targetTouches", touch_event_slot::<6>),
            (
                "changedTouches",
                "get changedTouches",
                touch_event_slot::<7>,
            ),
            ("ctrlKey", "get ctrlKey", touch_event_slot::<1>),
            ("altKey", "get altKey", touch_event_slot::<2>),
            ("shiftKey", "get shiftKey", touch_event_slot::<3>),
            ("metaKey", "get metaKey", touch_event_slot::<4>),
        ],
        |_, _| Ok(()),
    )
}

// ---- Pointer capture -------------------------------------------------------

fn is_node_connected(agent: &mut Agent, node: NodeId) -> JsResult<bool> {
    with_tree_read(agent, |doc| Ok(doc.is_connected(node)))
}

fn set_pointer_capture(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (_, node) = super::element_handle(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    let pointer_id = to_long(agent, raw, IntegerConversion::Wrap)?;
    let active = with_page(agent, |_, page| {
        Ok(page.pointer_capture.is_active(pointer_id))
    })?;
    if !active {
        let err = dom_exception::new(
            agent,
            "NotFoundError",
            "No active pointer with the given pointerId",
        )?;
        return Err(rustic_js::runtime::Abrupt::Throw(err));
    }
    if !is_node_connected(agent, node)? {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot set pointer capture on a disconnected element",
        )?;
        return Err(rustic_js::runtime::Abrupt::Throw(err));
    }
    let previous = with_page(agent, |_, page| {
        Ok(page
            .pointer_capture
            .captures
            .borrow_mut()
            .insert(pointer_id, node))
    })?;
    if let Some(prev) = previous {
        if prev != node {
            if let Ok(prev_val) = super::wrap_existing_node(agent, prev) {
                let lost =
                    events::ui::pointer_capture_event(agent, "lostpointercapture", pointer_id)?;
                let _ = events::fire_at_node(agent, prev_val, lost)?;
            }
        }
    }
    if previous != Some(node) {
        let got = events::ui::pointer_capture_event(agent, "gotpointercapture", pointer_id)?;
        let _ = events::fire_at_node(agent, this, got)?;
    }
    Ok(Value::UNDEFINED)
}

fn release_pointer_capture(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (_, node) = super::element_handle(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    let pointer_id = to_long(agent, raw, IntegerConversion::Wrap)?;
    let active = with_page(agent, |_, page| {
        Ok(page.pointer_capture.is_active(pointer_id))
    })?;
    if !active {
        let err = dom_exception::new(
            agent,
            "NotFoundError",
            "No active pointer with the given pointerId",
        )?;
        return Err(rustic_js::runtime::Abrupt::Throw(err));
    }
    let released = with_page(agent, |_, page| {
        let mut captures = page.pointer_capture.captures.borrow_mut();
        if captures.get(&pointer_id).copied() == Some(node) {
            captures.remove(&pointer_id);
            Ok(true)
        } else {
            Ok(false)
        }
    })?;
    if released {
        let lost = events::ui::pointer_capture_event(agent, "lostpointercapture", pointer_id)?;
        let _ = events::fire_at_node(agent, this, lost)?;
    }
    Ok(Value::UNDEFINED)
}

fn has_pointer_capture(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (_, node) = super::element_handle(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    let pointer_id = to_long(agent, raw, IntegerConversion::Wrap)?;
    let has = with_page(agent, |_, page| {
        Ok(page
            .pointer_capture
            .captures
            .borrow()
            .get(&pointer_id)
            .copied()
            == Some(node))
    })?;
    Ok(Value::boolean(has && is_node_connected(agent, node)?))
}

// ---- Touch -----------------------------------------------------------------

fn touch_data(agent: &Agent, value: Value) -> Option<Rc<TouchData>> {
    agent.host_state(value.as_object()?, TOUCH)
}

fn this_touch(agent: &mut Agent, value: Value) -> JsResult<Rc<TouchData>> {
    match touch_data(agent, value) {
        Some(t) => Ok(t),
        None => agent.type_error("expected a Touch"),
    }
}

fn dict_opt(agent: &mut Agent, obj: ObjectId, name: &str) -> JsResult<Value> {
    let key = agent.heap.key(name)?;
    agent.get(obj, key)
}

fn dict_f64(agent: &mut Agent, obj: ObjectId, name: &str, default: f64) -> JsResult<f64> {
    let val = dict_opt(agent, obj, name)?;
    if val == Value::UNDEFINED {
        return Ok(default);
    }
    let n = agent.to_number(val)?;
    if !n.is_finite() {
        return agent.type_error(&format!("{name} must be finite"));
    }
    Ok(n)
}

fn construct_touch(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("Touch requires new");
    };
    let init = required_arg(agent, args, 0)?;
    let Some(obj) = init.as_object() else {
        return agent.type_error("TouchInit must be an object");
    };
    let id_val = dict_opt(agent, obj, "identifier")?;
    if id_val == Value::UNDEFINED {
        return agent.type_error("TouchInit.identifier is required");
    }
    let identifier = to_long(agent, id_val, IntegerConversion::Wrap)?;
    let target = dict_opt(agent, obj, "target")?;
    if target.as_object().is_none() {
        return agent.type_error("TouchInit.target must be an EventTarget");
    }
    let data = TouchData {
        identifier,
        target,
        screen_x: dict_f64(agent, obj, "screenX", 0.0)?,
        screen_y: dict_f64(agent, obj, "screenY", 0.0)?,
        client_x: dict_f64(agent, obj, "clientX", 0.0)?,
        client_y: dict_f64(agent, obj, "clientY", 0.0)?,
        page_x: dict_f64(agent, obj, "pageX", 0.0)?,
        page_y: dict_f64(agent, obj, "pageY", 0.0)?,
        radius_x: dict_f64(agent, obj, "radiusX", 0.0)?,
        radius_y: dict_f64(agent, obj, "radiusY", 0.0)?,
        rotation_angle: dict_f64(agent, obj, "rotationAngle", 0.0)?,
        force: dict_f64(agent, obj, "force", 0.0)?,
    };
    let proto = agent.host_prototype_from_new_target(TOUCH, new_target)?;
    let object = agent.new_traced_host_state(TOUCH, proto, data, 0, Some(trace_touch))?;
    Ok(Value::object(object))
}

fn touch_identifier(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        this_touch(agent, this)?.identifier,
    )))
}

fn touch_target(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this_touch(agent, this)?.target)
}

fn touch_f64<const FIELD: usize>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let t = this_touch(agent, this)?;
    let n = match FIELD {
        0 => t.screen_x,
        1 => t.screen_y,
        2 => t.client_x,
        3 => t.client_y,
        4 => t.page_x,
        5 => t.page_y,
        6 => t.radius_x,
        7 => t.radius_y,
        8 => t.rotation_angle,
        _ => t.force,
    };
    Ok(Value::number(n))
}

// ---- TouchList -------------------------------------------------------------

fn new_touch_list(agent: &mut Agent, items: Vec<Value>) -> JsResult<Value> {
    let proto = prototype(agent, TOUCH_LIST)?;
    let object = agent.new_traced_host_state(
        TOUCH_LIST,
        proto,
        TouchListData {
            items: items.clone(),
        },
        0,
        Some(trace_touch_list),
    )?;
    let val = Value::object(object);
    with_root(agent, val, |agent| {
        for (i, item) in items.into_iter().enumerate() {
            let key = PropertyKey::Index(i as u32);
            agent.define_property_or_throw(object, key, PropertyDescriptor::data(item))?;
        }
        Ok(val)
    })
}

fn this_touch_list(agent: &mut Agent, value: Value) -> JsResult<Rc<TouchListData>> {
    match value
        .as_object()
        .and_then(|obj| agent.host_state::<TouchListData>(obj, TOUCH_LIST))
    {
        Some(list) => Ok(list),
        None => agent.type_error("expected a TouchList"),
    }
}

fn touch_list_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        this_touch_list(agent, this)?.items.len() as f64
    ))
}

fn touch_list_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let list = this_touch_list(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    let index = to_unsigned_long(agent, raw, IntegerConversion::Wrap)? as usize;
    Ok(list.items.get(index).copied().unwrap_or(Value::NULL))
}

fn touch_list_iterator(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let list = this_touch_list(agent, this)?;
    let arr = agent.create_array_from_list(&list.items)?;
    let iter_key = PropertyKey::Symbol(agent.symbols.iterator);
    let iter_fn = agent.get(arr, iter_key)?;
    agent.call(iter_fn, Value::object(arr), &[])
}

// ---- TouchEvent ------------------------------------------------------------

fn read_touch_seq(agent: &mut Agent, options: Option<ObjectId>, name: &str) -> JsResult<Value> {
    let mut items = Vec::new();
    if let Some(obj) = options {
        let val = dict_opt(agent, obj, name)?;
        if !val.is_nullish() {
            agent.iterate_values(val, |agent, item| {
                if touch_data(agent, item).is_none() {
                    return agent.type_error("TouchEvent list elements must be Touch objects");
                }
                if items.len() < MAX_TOUCHES {
                    items.push(item);
                }
                Ok(true)
            })?;
        }
    }
    new_touch_list(agent, items)
}

fn construct_touch_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("TouchEvent requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let options = input.as_object();
        let detail = match options {
            Some(obj) => {
                let raw = dict_opt(agent, obj, "detail")?;
                to_long(agent, raw, IntegerConversion::Wrap)?
            }
            None => 0,
        };
        let view = match options {
            Some(obj) => {
                let v = dict_opt(agent, obj, "view")?;
                if v.is_nullish() {
                    Value::NULL
                } else {
                    with_page(agent, |agent, page| {
                        if v == page.window {
                            Ok(v)
                        } else {
                            agent.type_error("view must be a Window")
                        }
                    })?
                }
            }
            None => Value::NULL,
        };
        let mut flag_bool = |name: &str| -> JsResult<Value> {
            let b = match options {
                Some(obj) => {
                    let raw = dict_opt(agent, obj, name)?;
                    agent.to_boolean(raw)
                }
                None => false,
            };
            Ok(Value::boolean(b))
        };
        let ctrl = flag_bool("ctrlKey")?;
        let alt = flag_bool("altKey")?;
        let shift = flag_bool("shiftKey")?;
        let meta = flag_bool("metaKey")?;
        let touches = read_touch_seq(agent, options, "touches")?;
        with_root(agent, touches, |agent| {
            let target_touches = read_touch_seq(agent, options, "targetTouches")?;
            with_root(agent, target_touches, |agent| {
                let changed_touches = read_touch_seq(agent, options, "changedTouches")?;
                with_root(agent, changed_touches, |agent| {
                    let extra = PrivateArray::new(
                        agent,
                        &[
                            view,
                            ctrl,
                            alt,
                            shift,
                            meta,
                            touches,
                            target_touches,
                            changed_touches,
                        ],
                    )?;
                    with_root(agent, extra.value(), |agent| {
                        let proto =
                            agent.host_prototype_from_new_target(TOUCH_EVENT, new_target)?;
                        events::create_event_with_extra(
                            agent,
                            proto,
                            event_type,
                            flags | events::UI_FLAG,
                            Value::number(f64::from(detail)),
                            extra.value(),
                        )
                    })
                })
            })
        })
    })
}

fn touch_event_slot<const SLOT: u32>(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return agent.type_error("expected a TouchEvent");
    };
    arr.get(agent, SLOT)
}
