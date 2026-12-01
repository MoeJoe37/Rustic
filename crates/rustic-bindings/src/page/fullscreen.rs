//! Fullscreen API (WHATWG Fullscreen Standard): `Element.requestFullscreen()`,
//! `Document.exitFullscreen()`, `Document.fullscreenEnabled`,
//! `Document.fullscreenElement`, `fullscreenchange`/`fullscreenerror` events,
//! and the `:fullscreen` state hook.

use std::cell::Cell;

use rustic_dom::NodeId;
use rustic_js::runtime::{Agent, JsResult, PropertyDescriptor, Value};

use super::activation;
use super::events::{self, define_method};
use super::{element_handle, prototype, with_page, with_tree_read, wrap_existing_node};

/// Per-document Fullscreen state on `Page`.
#[derive(Debug)]
pub(super) struct FullscreenState {
    enabled: Cell<bool>,
    element: Cell<Option<NodeId>>,
}

impl Default for FullscreenState {
    fn default() -> Self {
        Self {
            enabled: Cell::new(true),
            element: Cell::new(None),
        }
    }
}

/// `:fullscreen` state hook for style/layout/host queries: returns the current
/// fullscreen element if it is still connected to the main document.
pub(super) fn current_element(agent: &mut Agent) -> JsResult<Option<NodeId>> {
    let node = with_page(agent, |_, page| Ok(page.fullscreen.element.get()))?;
    let Some(node) = node else {
        return Ok(None);
    };
    let connected = with_tree_read(agent, |doc| Ok(doc.is_connected(node)))?;
    if !connected {
        with_page(agent, |_, page| {
            page.fullscreen.element.set(None);
            Ok(())
        })?;
        return Ok(None);
    }
    Ok(Some(node))
}

/// Host hook: configure whether `document.fullscreenEnabled` is true or false.
pub(super) fn set_enabled(agent: &mut Agent, enabled: bool) -> JsResult<()> {
    with_page(agent, |_, page| {
        page.fullscreen.enabled.set(enabled);
        Ok(())
    })
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    let element = prototype(agent, "Element")?;
    define_method(agent, element, "requestFullscreen", request_fullscreen, 0)?;

    let doc = prototype(agent, "Document")?;
    define_method(agent, doc, "exitFullscreen", exit_fullscreen, 0)?;
    let get_enabled =
        Value::object(agent.new_native_function(fullscreen_enabled, "get fullscreenEnabled", 0)?);
    let key = agent.heap.key("fullscreenEnabled")?;
    agent.define_property_or_throw(
        doc,
        key,
        PropertyDescriptor::accessor(get_enabled, Value::UNDEFINED, true, true),
    )?;
    let get_el = Value::object(agent.new_native_function(
        fullscreen_element_getter,
        "get fullscreenElement",
        0,
    )?);
    let key = agent.heap.key("fullscreenElement")?;
    agent.define_property_or_throw(
        doc,
        key,
        PropertyDescriptor::accessor(get_el, Value::UNDEFINED, true, true),
    )
}

fn rejected_type_error(agent: &mut Agent, message: &str) -> JsResult<Value> {
    let err = match agent.type_error::<()>(message) {
        Err(rustic_js::runtime::Abrupt::Throw(v)) => v,
        Err(other) => return Err(other),
        Ok(()) => unreachable!("type_error always throws"),
    };
    agent.promise_rejected_with(err).map(Value::object)
}

fn fire_fullscreen_event(agent: &mut Agent, target: Value, name: &str) -> JsResult<()> {
    let ev = events::trusted_event_with_extra(
        agent,
        "Event",
        name,
        events::BUBBLES_FLAG | events::COMPOSED_FLAG,
        Value::NULL,
        Value::NULL,
    )?;
    let _ = events::fire_at_node(agent, target, ev)?;
    Ok(())
}

fn request_fullscreen(agent: &mut Agent, this: Value, _args: &[Value]) -> JsResult<Value> {
    let (_, node) = match element_handle(agent, this) {
        Ok(h) => h,
        Err(_) => return rejected_type_error(agent, "expected an Element"),
    };
    let enabled = with_page(agent, |_, page| Ok(page.fullscreen.enabled.get()))?;
    if !enabled {
        fire_fullscreen_event(agent, this, "fullscreenerror")?;
        return rejected_type_error(agent, "Fullscreen is not enabled for this document");
    }
    let connected = with_tree_read(agent, |doc| Ok(doc.is_connected(node)))?;
    if !connected {
        fire_fullscreen_event(agent, this, "fullscreenerror")?;
        return rejected_type_error(
            agent,
            "Fullscreen element must be connected to the document",
        );
    }
    // Already fullscreen on this element -> resolve immediately (Fullscreen §4).
    if current_element(agent)? == Some(node) {
        return agent
            .promise_resolved_with(Value::UNDEFINED)
            .map(Value::object);
    }
    if !activation::has_transient(agent) {
        fire_fullscreen_event(agent, this, "fullscreenerror")?;
        return rejected_type_error(
            agent,
            "Fullscreen request requires transient user activation",
        );
    }
    let _ = activation::consume(agent);
    with_page(agent, |_, page| {
        page.fullscreen.element.set(Some(node));
        Ok(())
    })?;
    fire_fullscreen_event(agent, this, "fullscreenchange")?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn exit_fullscreen(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(prev) = current_element(agent)? else {
        fire_fullscreen_event(agent, this, "fullscreenerror")?;
        return rejected_type_error(agent, "Document is not in fullscreen mode");
    };
    with_page(agent, |_, page| {
        page.fullscreen.element.set(None);
        Ok(())
    })?;
    let target = wrap_existing_node(agent, prev).unwrap_or(this);
    fire_fullscreen_event(agent, target, "fullscreenchange")?;
    agent
        .promise_resolved_with(Value::UNDEFINED)
        .map(Value::object)
}

fn fullscreen_enabled(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let enabled = with_page(agent, |_, page| Ok(page.fullscreen.enabled.get()))?;
    Ok(Value::boolean(enabled))
}

fn fullscreen_element_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    match current_element(agent)? {
        Some(node) => wrap_existing_node(agent, node),
        None => Ok(Value::NULL),
    }
}
