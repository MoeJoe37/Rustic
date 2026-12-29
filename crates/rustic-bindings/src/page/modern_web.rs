//! Modern web application & SPA platform bindings (`render.modern_web`):
//! - `IntersectionObserver` and `IntersectionObserverEntry`
//! - `XMLHttpRequest` and `XMLHttpRequestEventTarget` (backed by [`super::FetchHost`])
//! - `History` (`window.history`), `Location` (`window.location` / `document.location`),
//!   `PopStateEvent`, and `HashChangeEvent`
//! - `CSS` namespace (`CSS.supports`, `CSS.escape`)
//! - `requestIdleCallback` / `cancelIdleCallback` and `IdleDeadline`
//! - `Crypto` (`crypto.randomUUID`, `crypto.getRandomValues`)

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{BuildHasher, Hasher};
use std::rc::Rc;

use rustic_css::{CssLimits, CssParser, NamespaceMap, parse_declaration};
use rustic_dom::{NodeId, NodeKind};
use rustic_js::runtime::{
    Abrupt, Agent, ErrorKind, IntegrityLevel, JsResult, NativeFn, ObjectId, OutOfMemory,
    PropertyDescriptor, PropertyKey, Serialized, Value, WebViewKind,
};
use rustic_net::cors::{
    is_forbidden_method, is_forbidden_request_header, is_forbidden_response_header_name,
    normalize_method,
};
use rustic_url::Url;

use crate::dom_exception;
use crate::heap::WrapperKind;
use crate::webidl::{IntegerConversion, coerce_string, to_long, to_unsigned_long, to_usv_string};

use super::blob;
use super::dom_rect;
use super::events::{self, PrivateArray, define_method, with_root};
use super::fetch::{ScriptRequest, read_script_body};
use super::structured_clone;
use super::window;
use super::{
    identity, illegal_constructor, install_interface, prototype, read_node, required_arg, with_page,
};

// Interface names.
const INTERSECTION_OBSERVER: &str = "IntersectionObserver";
const INTERSECTION_OBSERVER_ENTRY: &str = "IntersectionObserverEntry";
const XHR_EVENT_TARGET: &str = "XMLHttpRequestEventTarget";
const XHR: &str = "XMLHttpRequest";
const HISTORY: &str = "History";
const LOCATION: &str = "Location";
const POP_STATE_EVENT: &str = "PopStateEvent";
const HASH_CHANGE_EVENT: &str = "HashChangeEvent";
const IDLE_DEADLINE: &str = "IdleDeadline";
const CRYPTO: &str = "Crypto";

// Resource bounds.
const MAX_INTERSECTION_OBSERVERS: usize = 1024;
const MAX_TARGETS_PER_OBSERVER: usize = 4096;
const MAX_HISTORY_ENTRIES: usize = 1024;
const MAX_IDLE_CALLBACKS: usize = 4096;
const MAX_RANDOM_VALUE_BYTES: usize = 65_536;
const MAX_XHR_HEADERS: usize = 256;
const MAX_CSS_SUPPORTS_DEPTH: usize = 64;
const MAX_CSS_SUPPORTS_BYTES: usize = 64 * 1024;

// XHR readyState constants.
const XHR_UNSENT: u16 = 0;
const XHR_OPENED: u16 = 1;
const XHR_HEADERS_RECEIVED: u16 = 2;
const XHR_LOADING: u16 = 3;
const XHR_DONE: u16 = 4;

// Rooted storage slot indices in `ModernWebState::objects`.
const SLOT_HISTORY: u32 = 0;
const SLOT_LOCATION: u32 = 1;
const SLOT_CRYPTO: u32 = 2;
const SLOT_HISTORY_STATE: u32 = 3;
const SLOT_IO_OBSERVERS: u32 = 4;
const SLOT_IO_DELIVER: u32 = 5;

#[derive(Clone)]
struct HistoryEntry {
    url: Url,
    state: Option<Serialized>,
}

impl std::fmt::Debug for HistoryEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryEntry")
            .field("url", &self.url.serialize())
            .field("has_state", &self.state.is_some())
            .finish()
    }
}

/// Per-page state for modern web / SPA APIs.
#[derive(Debug)]
pub(super) struct ModernWebState {
    /// Rooted `[history_obj, location_obj, crypto_obj, history_cached_state, io_active_observers, io_deliver_fn]`.
    objects: PrivateArray,
    history_entries: RefCell<Vec<HistoryEntry>>,
    history_index: Cell<usize>,
    scroll_restoration_manual: Cell<bool>,
    has_explicit_url: Cell<bool>,
    io_queued: Cell<bool>,
    next_idle_id: Cell<u32>,
    idle_pending_count: Cell<usize>,
    idle_cancelled: RefCell<HashSet<u32>>,
    storage_access_granted: Cell<bool>,
    storage_access_origins: RefCell<HashSet<String>>,
}

impl ModernWebState {
    pub(super) fn new(agent: &mut Agent) -> JsResult<Self> {
        let history_proto = prototype(agent, HISTORY)?;
        let history_obj = Value::object(agent.new_object_with(Some(history_proto))?);
        let location_proto = prototype(agent, LOCATION)?;
        let location_obj = Value::object(agent.new_object_with(Some(location_proto))?);
        let crypto_proto = prototype(agent, CRYPTO)?;
        let crypto_obj = Value::object(agent.new_object_with(Some(crypto_proto))?);
        let io_observers = PrivateArray::new(agent, &[])?;
        let io_deliver = Value::object(agent.new_native_function(
            deliver_intersection_observers,
            "deliverIntersectionObservers",
            0,
        )?);
        let objects = PrivateArray::new(
            agent,
            &[
                history_obj,
                location_obj,
                crypto_obj,
                Value::NULL,
                io_observers.value(),
                io_deliver,
            ],
        )?;
        agent.root(objects.value())?;
        let initial_url = Url::parse("about:blank", None).expect("about:blank is valid");
        Ok(Self {
            objects,
            history_entries: RefCell::new(vec![HistoryEntry {
                url: initial_url,
                state: None,
            }]),
            history_index: Cell::new(0),
            scroll_restoration_manual: Cell::new(false),
            has_explicit_url: Cell::new(false),
            io_queued: Cell::new(false),
            next_idle_id: Cell::new(1),
            idle_pending_count: Cell::new(0),
            idle_cancelled: RefCell::new(HashSet::new()),
            storage_access_granted: Cell::new(false),
            storage_access_origins: RefCell::new(HashSet::new()),
        })
    }

    pub(super) fn new_worker(agent: &mut Agent) -> JsResult<Self> {
        let crypto_proto = prototype(agent, CRYPTO)?;
        let crypto_obj = Value::object(agent.new_object_with(Some(crypto_proto))?);
        let io_observers = PrivateArray::new(agent, &[])?;
        let objects = PrivateArray::new(
            agent,
            &[
                Value::UNDEFINED,
                Value::UNDEFINED,
                crypto_obj,
                Value::NULL,
                io_observers.value(),
                Value::UNDEFINED,
            ],
        )?;
        agent.root(objects.value())?;
        let initial_url = Url::parse("about:blank", None).expect("about:blank is valid");
        Ok(Self {
            objects,
            history_entries: RefCell::new(vec![HistoryEntry {
                url: initial_url,
                state: None,
            }]),
            history_index: Cell::new(0),
            scroll_restoration_manual: Cell::new(false),
            has_explicit_url: Cell::new(false),
            io_queued: Cell::new(false),
            next_idle_id: Cell::new(1),
            idle_pending_count: Cell::new(0),
            idle_cancelled: RefCell::new(HashSet::new()),
            storage_access_granted: Cell::new(false),
            storage_access_origins: RefCell::new(HashSet::new()),
        })
    }

    /// Synchronize the document's URL with `window.location` and `window.history`.
    pub(super) fn set_document_url(&self, url: Url, explicit: bool) {
        if !explicit && self.has_explicit_url.get() {
            return;
        }
        if explicit {
            self.has_explicit_url.set(true);
        }
        let mut entries = self.history_entries.borrow_mut();
        let idx = self.history_index.get();
        if let Some(entry) = entries.get_mut(idx) {
            entry.url = url;
        }
    }

    pub(super) fn current_url(&self) -> Url {
        let entries = self.history_entries.borrow();
        let idx = self.history_index.get();
        entries
            .get(idx)
            .map(|e| e.url.clone())
            .unwrap_or_else(|| Url::parse("about:blank", None).expect("about:blank is valid"))
    }
}

/// Install all Window modern-web & SPA interfaces.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_intersection_observer(agent)?;
    install_xhr(agent)?;
    install_history_and_location(agent)?;
    install_css_namespace(agent)?;
    install_idle_callback(agent)?;
    install_crypto(agent)?;
    install_storage_access_api(agent)?;
    Ok(())
}

/// Install Worker-safe modern-web interfaces (`crypto`, `XMLHttpRequest`).
pub(super) fn install_worker(agent: &mut Agent) -> JsResult<()> {
    install_crypto(agent)?;
    install_xhr(agent)?;
    Ok(())
}

fn define_accessor(
    agent: &mut Agent,
    object: ObjectId,
    name: &str,
    get: NativeFn,
    set: Option<NativeFn>,
) -> JsResult<()> {
    let getter = Value::object(agent.new_native_function(get, &format!("get {name}"), 0)?);
    let setter = match set {
        Some(set_fn) => {
            Value::object(agent.new_native_function(set_fn, &format!("set {name}"), 1)?)
        }
        None => Value::UNDEFINED,
    };
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        object,
        key,
        PropertyDescriptor::accessor(getter, setter, true, true),
    )
}

// ============================================================================
// 1. IntersectionObserver & IntersectionObserverEntry
// ============================================================================

#[derive(Clone, Copy, Debug)]
enum MarginValue {
    Px(f64),
    Percent(f64),
}

impl MarginValue {
    fn resolve(self, reference: f64) -> f64 {
        match self {
            Self::Px(v) => v,
            Self::Percent(p) => reference * (p / 100.0),
        }
    }

    fn format_css(self) -> String {
        match self {
            Self::Px(v) => format!("{v}px"),
            Self::Percent(p) => format!("{p}%"),
        }
    }
}

struct IntersectionObserverState {
    callback: Value,
    root: Value,
    root_margin_text: String,
    root_margin: [MarginValue; 4], // top, right, bottom, left
    thresholds_array: Value,
    targets: Vec<Value>,
    records: Vec<Value>,
}

fn trace_io(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    let Some(cell) = state.downcast_ref::<RefCell<IntersectionObserverState>>() else {
        return;
    };
    let st = cell.borrow();
    visit(st.callback);
    visit(st.root);
    visit(st.thresholds_array);
    for &t in &st.targets {
        visit(t);
    }
    for &r in &st.records {
        visit(r);
    }
}

struct IntersectionEntryState {
    time: f64,
    root_bounds: Value,
    bounding_client_rect: Value,
    intersection_rect: Value,
    is_intersecting: bool,
    intersection_ratio: f64,
    target: Value,
}

fn trace_io_entry(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    let Some(st) = state.downcast_ref::<IntersectionEntryState>() else {
        return;
    };
    visit(st.root_bounds);
    visit(st.bounding_client_rect);
    visit(st.intersection_rect);
    visit(st.target);
}

fn install_intersection_observer(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        INTERSECTION_OBSERVER_ENTRY,
        None,
        illegal_constructor,
        0,
        &[
            ("time", "get time", io_entry_time),
            ("rootBounds", "get rootBounds", io_entry_root_bounds),
            (
                "boundingClientRect",
                "get boundingClientRect",
                io_entry_bounding_rect,
            ),
            (
                "intersectionRect",
                "get intersectionRect",
                io_entry_intersection_rect,
            ),
            (
                "isIntersecting",
                "get isIntersecting",
                io_entry_is_intersecting,
            ),
            (
                "intersectionRatio",
                "get intersectionRatio",
                io_entry_intersection_ratio,
            ),
            ("target", "get target", io_entry_target),
        ],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        INTERSECTION_OBSERVER,
        None,
        construct_io,
        1,
        &[
            ("root", "get root", io_root),
            ("rootMargin", "get rootMargin", io_root_margin),
            ("thresholds", "get thresholds", io_thresholds),
        ],
        |agent, proto| {
            define_method(agent, proto, "observe", io_observe, 1)?;
            define_method(agent, proto, "unobserve", io_unobserve, 1)?;
            define_method(agent, proto, "disconnect", io_disconnect, 0)?;
            define_method(agent, proto, "takeRecords", io_take_records, 0)
        },
    )
}

fn parse_root_margin(input: &str) -> Option<([MarginValue; 4], String)> {
    let tokens: Vec<&str> = input.split_ascii_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let mut parsed = Vec::with_capacity(tokens.len());
    for token in tokens {
        if let Some(num_str) = token.strip_suffix("px") {
            let v: f64 = num_str.parse().ok()?;
            if !v.is_finite() {
                return None;
            }
            parsed.push(MarginValue::Px(if v == 0.0 { 0.0 } else { v }));
        } else {
            let num_str = token.strip_suffix('%')?;
            let v: f64 = num_str.parse().ok()?;
            if !v.is_finite() {
                return None;
            }
            parsed.push(MarginValue::Percent(if v == 0.0 { 0.0 } else { v }));
        }
    }
    let margins = match parsed.as_slice() {
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    };
    let text = format!(
        "{} {} {} {}",
        margins[0].format_css(),
        margins[1].format_css(),
        margins[2].format_css(),
        margins[3].format_css()
    );
    Some((margins, text))
}

fn validate_io_root(agent: &mut Agent, value: Value) -> JsResult<Value> {
    if value.is_nullish() {
        return Ok(Value::NULL);
    }
    let valid = with_page(agent, |agent, page| {
        let Ok(wrappers) = page.wrappers.try_borrow() else {
            return agent.type_error("DOM bindings are busy");
        };
        let id = identity(agent, &wrappers, value, WrapperKind::Node)?;
        drop(wrappers);
        page.read(agent, id.document(), |_, doc| {
            Ok(matches!(
                doc.node(id).map(|n| n.kind()),
                Ok(NodeKind::Element(_) | NodeKind::Document)
            ))
        })
    })?;
    if valid {
        Ok(value)
    } else {
        agent.type_error("IntersectionObserver root must be an Element, Document, or null")
    }
}

fn parse_io_thresholds(agent: &mut Agent, value: Value) -> JsResult<Vec<f64>> {
    if value == Value::UNDEFINED {
        return Ok(vec![0.0]);
    }
    let mut out = Vec::new();
    if value.as_object().is_some() {
        agent.iterate_values(value, |agent, item| {
            let n = agent.to_number(item)?;
            if !n.is_finite() || !(0.0..=1.0).contains(&n) {
                return Err(agent.throw(
                    ErrorKind::RangeError,
                    "IntersectionObserver threshold must be between 0.0 and 1.0",
                ));
            }
            if out.len() >= 1024 {
                return Err(agent.throw(
                    ErrorKind::RangeError,
                    "too many IntersectionObserver thresholds",
                ));
            }
            out.try_reserve(1).map_err(|_| OutOfMemory)?;
            out.push(if n == 0.0 { 0.0 } else { n });
            Ok(true)
        })?;
    } else {
        let n = agent.to_number(value)?;
        if !n.is_finite() || !(0.0..=1.0).contains(&n) {
            return Err(agent.throw(
                ErrorKind::RangeError,
                "IntersectionObserver threshold must be between 0.0 and 1.0",
            ));
        }
        out.push(if n == 0.0 { 0.0 } else { n });
    }
    if out.is_empty() {
        out.push(0.0);
    }
    out.sort_by(|a, b| a.total_cmp(b));
    Ok(out)
}

fn construct_io(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("IntersectionObserver requires new");
    };
    let callback = required_arg(agent, args, 0)?;
    if !agent.is_callable(callback) {
        return agent.type_error("IntersectionObserver callback must be callable");
    }
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let (root, root_margin, root_margin_text, thresholds) = if options.is_nullish() {
        (
            Value::NULL,
            [MarginValue::Px(0.0); 4],
            "0px 0px 0px 0px".to_owned(),
            vec![0.0],
        )
    } else {
        let Some(opt_obj) = options.as_object() else {
            return agent.type_error("IntersectionObserverInit must be an object");
        };
        let root_k = agent.heap.key("root")?;
        let root_v = agent.get(opt_obj, root_k)?;
        let root = validate_io_root(agent, root_v)?;

        let margin_k = agent.heap.key("rootMargin")?;
        let margin_v = agent.get(opt_obj, margin_k)?;
        let (margins, margin_text) = if margin_v == Value::UNDEFINED {
            ([MarginValue::Px(0.0); 4], "0px 0px 0px 0px".to_owned())
        } else {
            let sid = coerce_string(agent, margin_v)?;
            let raw = agent.heap.string(sid).to_text();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                ([MarginValue::Px(0.0); 4], "0px 0px 0px 0px".to_owned())
            } else {
                let Some(parsed) = parse_root_margin(trimmed) else {
                    return Err(Abrupt::Throw(dom_exception::new(
                        agent,
                        "SyntaxError",
                        "rootMargin must be specified in pixels or percent",
                    )?));
                };
                parsed
            }
        };

        let thresh_k = agent.heap.key("threshold")?;
        let thresh_v = agent.get(opt_obj, thresh_k)?;
        let thresholds = parse_io_thresholds(agent, thresh_v)?;
        (root, margins, margin_text, thresholds)
    };

    let thresh_vals: Vec<Value> = thresholds.iter().map(|&n| Value::number(n)).collect();
    let thresh_arr = agent.create_array_from_list(&thresh_vals)?;
    agent.set_integrity_level(thresh_arr, IntegrityLevel::Frozen)?;
    let thresholds_array = Value::object(thresh_arr);

    with_root(agent, thresholds_array, |agent| {
        let proto = agent.host_prototype_from_new_target(INTERSECTION_OBSERVER, new_target)?;
        let state = RefCell::new(IntersectionObserverState {
            callback,
            root,
            root_margin_text,
            root_margin,
            thresholds_array,
            targets: Vec::new(),
            records: Vec::new(),
        });
        let obj =
            agent.new_traced_host_state(INTERSECTION_OBSERVER, proto, state, 0, Some(trace_io))?;
        Ok(Value::object(obj))
    })
}

fn io_state(agent: &mut Agent, value: Value) -> JsResult<Rc<RefCell<IntersectionObserverState>>> {
    match value.as_object().and_then(|o| {
        agent.host_state::<RefCell<IntersectionObserverState>>(o, INTERSECTION_OBSERVER)
    }) {
        Some(st) => Ok(st),
        None => agent.type_error("expected an IntersectionObserver"),
    }
}

fn io_entry_state(agent: &mut Agent, value: Value) -> JsResult<Rc<IntersectionEntryState>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<IntersectionEntryState>(o, INTERSECTION_OBSERVER_ENTRY))
    {
        Some(st) => Ok(st),
        None => agent.type_error("expected an IntersectionObserverEntry"),
    }
}

fn io_root(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(io_state(agent, this)?.borrow().root)
}

fn io_root_margin(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let text = io_state(agent, this)?.borrow().root_margin_text.clone();
    agent.string(&text)
}

fn io_thresholds(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(io_state(agent, this)?.borrow().thresholds_array)
}

fn io_entry_time(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(io_entry_state(agent, this)?.time))
}
fn io_entry_root_bounds(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(io_entry_state(agent, this)?.root_bounds)
}
fn io_entry_bounding_rect(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(io_entry_state(agent, this)?.bounding_client_rect)
}
fn io_entry_intersection_rect(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(io_entry_state(agent, this)?.intersection_rect)
}
fn io_entry_is_intersecting(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(io_entry_state(agent, this)?.is_intersecting))
}
fn io_entry_intersection_ratio(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(
        io_entry_state(agent, this)?.intersection_ratio,
    ))
}
fn io_entry_target(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(io_entry_state(agent, this)?.target)
}

fn require_element_target(agent: &mut Agent, target: Value) -> JsResult<(NodeId, bool)> {
    read_node(agent, target, |agent, _, doc, id, node| {
        if !matches!(node.kind(), NodeKind::Element(_)) {
            return agent.type_error("IntersectionObserver target must be an Element");
        }
        let connected = events::reaches_root(doc, id, || agent.check_native_work())?;
        Ok((id, connected))
    })
}

fn compute_intersection_entry(
    agent: &mut Agent,
    root: Value,
    root_margin: [MarginValue; 4],
    target: Value,
    target_id: NodeId,
    connected: bool,
) -> JsResult<Value> {
    let (time_ms, base_root_rect, target_rect) = with_page(agent, |agent, page| {
        let now_ms = page.now.get().as_secs_f64() * 1000.0;
        let env = page.tree.media_environment();
        let vw = if env.width > 0.0 { env.width } else { 800.0 };
        let vh = if env.height > 0.0 { env.height } else { 600.0 };
        let mut root_rect = [0.0, 0.0, vw, vh];
        if let Some(root_obj) = root.as_object() {
            if let Ok(wrappers) = page.wrappers.try_borrow() {
                if let Some(root_id) = wrappers.identity(agent, root_obj, WrapperKind::Node) {
                    if root_id.document() == page.main {
                        if let Ok(r) = page.tree.client_rect(root_id) {
                            if r[2] > 0.0 || r[3] > 0.0 {
                                root_rect = r;
                            }
                        }
                    }
                }
            }
        }
        let t_rect = if connected && target_id.document() == page.main {
            page.tree.client_rect(target_id).unwrap_or([0.0; 4])
        } else {
            [0.0; 4]
        };
        Ok((now_ms, root_rect, t_rect))
    })?;

    // Expand root_rect by rootMargin (top, right, bottom, left).
    let top_m = root_margin[0].resolve(base_root_rect[3]);
    let right_m = root_margin[1].resolve(base_root_rect[2]);
    let bottom_m = root_margin[2].resolve(base_root_rect[3]);
    let left_m = root_margin[3].resolve(base_root_rect[2]);
    let r_left = base_root_rect[0] - left_m;
    let r_top = base_root_rect[1] - top_m;
    let r_right = base_root_rect[0] + base_root_rect[2] + right_m;
    let r_bottom = base_root_rect[1] + base_root_rect[3] + bottom_m;
    let expanded_root = [
        r_left,
        r_top,
        (r_right - r_left).max(0.0),
        (r_bottom - r_top).max(0.0),
    ];

    let (is_intersecting, intersection_ratio, inter_rect) = if !connected {
        (false, 0.0, [0.0; 4])
    } else {
        let t_left = target_rect[0];
        let t_top = target_rect[1];
        let t_right = t_left + target_rect[2];
        let t_bottom = t_top + target_rect[3];
        let i_left = t_left.max(r_left);
        let i_top = t_top.max(r_top);
        let i_right = t_right.min(r_right);
        let i_bottom = t_bottom.min(r_bottom);
        if i_left <= i_right && i_top <= i_bottom {
            let iw = i_right - i_left;
            let ih = i_bottom - i_top;
            let target_area = target_rect[2].max(0.0) * target_rect[3].max(0.0);
            let ratio = if target_area > 0.0 {
                ((iw * ih) / target_area).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (true, ratio, [i_left, i_top, iw, ih])
        } else {
            (false, 0.0, [0.0; 4])
        }
    };

    let root_bounds = dom_rect::new_readonly(agent, expanded_root)?;
    with_root(agent, root_bounds, |agent| {
        let bounding_client_rect = dom_rect::new_readonly(agent, target_rect)?;
        with_root(agent, bounding_client_rect, |agent| {
            let intersection_rect = dom_rect::new_readonly(agent, inter_rect)?;
            with_root(agent, intersection_rect, |agent| {
                let proto = prototype(agent, INTERSECTION_OBSERVER_ENTRY)?;
                let entry_obj = agent.new_traced_host_state(
                    INTERSECTION_OBSERVER_ENTRY,
                    proto,
                    IntersectionEntryState {
                        time: time_ms,
                        root_bounds,
                        bounding_client_rect,
                        intersection_rect,
                        is_intersecting,
                        intersection_ratio,
                        target,
                    },
                    0,
                    Some(trace_io_entry),
                )?;
                Ok(Value::object(entry_obj))
            })
        })
    })
}

fn register_active_io(agent: &mut Agent, observer: Value) -> JsResult<()> {
    with_page(agent, |agent, page| {
        let list_val = page.modern_web.objects.get(agent, SLOT_IO_OBSERVERS)?;
        let list = PrivateArray::from_value(list_val).expect("io observers array");
        let len = list.len(agent)?;
        for i in 0..len {
            if list.get(agent, i)? == observer {
                return Ok(());
            }
        }
        if (len as usize) >= MAX_INTERSECTION_OBSERVERS {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "maximum active IntersectionObserver limit reached",
            )?));
        }
        list.set(agent, len, observer)?;
        Ok(())
    })
}

fn unregister_active_io(agent: &mut Agent, observer: Value) -> JsResult<()> {
    with_page(agent, |agent, page| {
        let list_val = page.modern_web.objects.get(agent, SLOT_IO_OBSERVERS)?;
        let list = PrivateArray::from_value(list_val).expect("io observers array");
        let len = list.len(agent)?;
        let mut kept = Vec::new();
        for i in 0..len {
            let item = list.get(agent, i)?;
            if item != observer {
                kept.try_reserve(1).map_err(|_| OutOfMemory)?;
                kept.push(item);
            }
        }
        let replacement = PrivateArray::new(agent, &kept)?;
        page.modern_web
            .objects
            .set(agent, SLOT_IO_OBSERVERS, replacement.value())
    })
}

fn schedule_io_delivery(agent: &mut Agent) -> JsResult<()> {
    let deliver_fn = with_page(agent, |agent, page| {
        if page.modern_web.io_queued.replace(true) {
            return Ok(None);
        }
        Ok(Some(page.modern_web.objects.get(agent, SLOT_IO_DELIVER)?))
    })?;
    if let Some(deliver_fn) = deliver_fn {
        agent.enqueue_microtask(deliver_fn, Value::UNDEFINED)?;
    }
    Ok(())
}

fn deliver_intersection_observers(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let snapshot = with_page(agent, |agent, page| {
        page.modern_web.io_queued.set(false);
        let list_val = page.modern_web.objects.get(agent, SLOT_IO_OBSERVERS)?;
        let list = PrivateArray::from_value(list_val).expect("io observers array");
        let len = list.len(agent)?;
        let mut out = Vec::new();
        out.try_reserve_exact(len as usize)
            .map_err(|_| OutOfMemory)?;
        for i in 0..len {
            out.push(list.get(agent, i)?);
        }
        Ok(out)
    })?;
    if snapshot.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let holder = PrivateArray::new(agent, &snapshot)?;
    with_root(agent, holder.value(), |agent| {
        for observer in snapshot {
            let Some(st_rc) = observer.as_object().and_then(|o| {
                agent.host_state::<RefCell<IntersectionObserverState>>(o, INTERSECTION_OBSERVER)
            }) else {
                continue;
            };
            let (callback, records) = {
                let mut st = st_rc.borrow_mut();
                if st.records.is_empty() {
                    continue;
                }
                (st.callback, std::mem::take(&mut st.records))
            };
            let entries_arr = Value::object(agent.create_array_from_list(&records)?);
            with_root(agent, entries_arr, |agent| {
                if let Err(err) = agent.call(callback, observer, &[entries_arr, observer]) {
                    match err {
                        Abrupt::Throw(thrown) => events::report_callback_error(agent, thrown)?,
                        other => return Err(other),
                    }
                }
                Ok(())
            })?;
        }
        Ok(Value::UNDEFINED)
    })
}

fn io_observe(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = io_state(agent, this)?;
    let target = required_arg(agent, args, 0)?;
    let (target_id, connected) = require_element_target(agent, target)?;
    {
        let st = st_rc.borrow();
        if st.targets.contains(&target) {
            return Ok(Value::UNDEFINED);
        }
        if st.targets.len() >= MAX_TARGETS_PER_OBSERVER {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "IntersectionObserver target limit reached",
            )?));
        }
    }
    register_active_io(agent, this)?;
    let (root, margin) = {
        let st = st_rc.borrow();
        (st.root, st.root_margin)
    };
    let entry = compute_intersection_entry(agent, root, margin, target, target_id, connected)?;
    {
        let mut st = st_rc.borrow_mut();
        st.targets.try_reserve(1).map_err(|_| OutOfMemory)?;
        st.targets.push(target);
        st.records.try_reserve(1).map_err(|_| OutOfMemory)?;
        st.records.push(entry);
    }
    schedule_io_delivery(agent)?;
    Ok(Value::UNDEFINED)
}

fn io_unobserve(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = io_state(agent, this)?;
    let target = required_arg(agent, args, 0)?;
    let _ = require_element_target(agent, target)?;
    let empty = {
        let mut st = st_rc.borrow_mut();
        st.targets.retain(|&t| t != target);
        st.targets.is_empty() && st.records.is_empty()
    };
    if empty {
        unregister_active_io(agent, this)?;
    }
    Ok(Value::UNDEFINED)
}

fn io_disconnect(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st_rc = io_state(agent, this)?;
    {
        let mut st = st_rc.borrow_mut();
        st.targets.clear();
        st.records.clear();
    }
    unregister_active_io(agent, this)?;
    Ok(Value::UNDEFINED)
}

fn io_take_records(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st_rc = io_state(agent, this)?;
    let (records, should_unregister) = {
        let mut st = st_rc.borrow_mut();
        let taken = std::mem::take(&mut st.records);
        let empty = st.targets.is_empty();
        (taken, empty)
    };
    if should_unregister {
        unregister_active_io(agent, this)?;
    }
    let arr = agent.create_array_from_list(&records)?;
    Ok(Value::object(arr))
}

// ============================================================================
// 2. XMLHttpRequest
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum XhrResponseType {
    Default,
    Text,
    Json,
    ArrayBuffer,
    Blob,
}

impl XhrResponseType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Default => "",
            Self::Text => "text",
            Self::Json => "json",
            Self::ArrayBuffer => "arraybuffer",
            Self::Blob => "blob",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "" => Some(Self::Default),
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "arraybuffer" => Some(Self::ArrayBuffer),
            "blob" => Some(Self::Blob),
            _ => None,
        }
    }
}

struct XhrState {
    ready_state: u16,
    send_flag: bool,
    generation: u64,
    method: String,
    url: Option<Url>,
    is_async: bool,
    request_headers: Vec<(String, Vec<u8>)>,
    override_mime: Option<String>,
    timeout: u32,
    with_credentials: bool,
    response_type: XhrResponseType,
    status: u16,
    status_text: String,
    response_url: String,
    response_headers: Vec<(String, Vec<u8>)>,
    response_bytes: Vec<u8>,
    pending_body: Option<Vec<u8>>,
    cached_response: Option<Value>,
    pending_fetch_token: Option<u64>,
}

impl Default for XhrState {
    fn default() -> Self {
        Self {
            ready_state: XHR_UNSENT,
            send_flag: false,
            generation: 0,
            method: String::new(),
            url: None,
            is_async: true,
            request_headers: Vec::new(),
            override_mime: None,
            timeout: 0,
            with_credentials: false,
            response_type: XhrResponseType::Default,
            status: 0,
            status_text: String::new(),
            response_url: String::new(),
            response_headers: Vec::new(),
            response_bytes: Vec::new(),
            pending_body: None,
            cached_response: None,
            pending_fetch_token: None,
        }
    }
}

fn trace_xhr(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    let Some(cell) = state.downcast_ref::<RefCell<XhrState>>() else {
        return;
    };
    if let Some(cached) = cell.borrow().cached_response {
        visit(cached);
    }
}

fn install_xhr(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        XHR_EVENT_TARGET,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            events::install_named_handlers(
                agent,
                proto,
                &[
                    "loadstart",
                    "progress",
                    "abort",
                    "error",
                    "load",
                    "timeout",
                    "loadend",
                ],
            )
        },
    )?;
    install_interface(
        agent,
        XHR,
        Some(XHR_EVENT_TARGET),
        construct_xhr,
        0,
        &[
            ("readyState", "get readyState", xhr_ready_state),
            ("status", "get status", xhr_status),
            ("statusText", "get statusText", xhr_status_text),
            ("responseURL", "get responseURL", xhr_response_url),
            ("responseText", "get responseText", xhr_response_text),
            ("response", "get response", xhr_response),
        ],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "responseType",
                xhr_get_response_type,
                Some(xhr_set_response_type),
            )?;
            define_accessor(
                agent,
                proto,
                "timeout",
                xhr_get_timeout,
                Some(xhr_set_timeout),
            )?;
            define_accessor(
                agent,
                proto,
                "withCredentials",
                xhr_get_with_credentials,
                Some(xhr_set_with_credentials),
            )?;
            define_method(agent, proto, "open", xhr_open, 2)?;
            define_method(agent, proto, "setRequestHeader", xhr_set_request_header, 2)?;
            define_method(agent, proto, "send", xhr_send, 0)?;
            define_method(agent, proto, "abort", xhr_abort, 0)?;
            define_method(agent, proto, "overrideMimeType", xhr_override_mime_type, 1)?;
            define_method(
                agent,
                proto,
                "getResponseHeader",
                xhr_get_response_header,
                1,
            )?;
            define_method(
                agent,
                proto,
                "getAllResponseHeaders",
                xhr_get_all_response_headers,
                0,
            )?;
            events::install_named_handlers(agent, proto, &["readystatechange"])
        },
    )?;
    let proto = prototype(agent, XHR)?;
    let ctor_key = PropertyKey::String(agent.names.constructor);
    let ctor = agent
        .get(proto, ctor_key)?
        .as_object()
        .expect("XMLHttpRequest constructor");
    for (name, val) in [
        ("UNSENT", XHR_UNSENT),
        ("OPENED", XHR_OPENED),
        ("HEADERS_RECEIVED", XHR_HEADERS_RECEIVED),
        ("LOADING", XHR_LOADING),
        ("DONE", XHR_DONE),
    ] {
        let key = agent.heap.key(name)?;
        let desc = PropertyDescriptor::data_with(Value::number(f64::from(val)), false, true, false);
        agent.define_property_or_throw(proto, key, desc)?;
        agent.define_property_or_throw(ctor, key, desc)?;
    }
    Ok(())
}

fn construct_xhr(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("XMLHttpRequest requires new");
    };
    let proto = agent.host_prototype_from_new_target(XHR, new_target)?;
    let obj = agent.new_traced_host_state(
        XHR,
        proto,
        RefCell::new(XhrState::default()),
        0,
        Some(trace_xhr),
    )?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        events::register_target(agent, val)?;
        Ok(val)
    })
}

fn xhr_state(agent: &mut Agent, value: Value) -> JsResult<Rc<RefCell<XhrState>>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<RefCell<XhrState>>(o, XHR))
    {
        Some(st) => Ok(st),
        None => agent.type_error("expected an XMLHttpRequest"),
    }
}

fn is_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn is_valid_header_value(bytes: &[u8]) -> bool {
    !bytes.iter().any(|&b| b == 0 || b == b'\r' || b == b'\n')
}

fn xhr_ready_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        xhr_state(agent, this)?.borrow().ready_state,
    )))
}

fn xhr_status(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        xhr_state(agent, this)?.borrow().status,
    )))
}

fn xhr_status_text(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let text = xhr_state(agent, this)?.borrow().status_text.clone();
    agent.string(&text)
}

fn xhr_response_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = xhr_state(agent, this)?.borrow().response_url.clone();
    agent.string(&url)
}

fn xhr_get_response_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let rt = xhr_state(agent, this)?.borrow().response_type.as_str();
    agent.string(rt)
}

fn xhr_set_response_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    let sid = coerce_string(agent, raw)?;
    let text = agent.heap.string(sid).to_text();
    let Some(parsed) = XhrResponseType::from_str(&text) else {
        return Ok(Value::UNDEFINED);
    };
    let mut st = st_rc.borrow_mut();
    if st.ready_state == XHR_LOADING || st.ready_state == XHR_DONE {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "InvalidStateError",
            "cannot set responseType in LOADING or DONE state",
        )?));
    }
    if !st.is_async && parsed != XhrResponseType::Default {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "InvalidAccessError",
            "responseType cannot be changed for synchronous XMLHttpRequest",
        )?));
    }
    st.response_type = parsed;
    Ok(Value::UNDEFINED)
}

fn xhr_get_timeout(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        xhr_state(agent, this)?.borrow().timeout,
    )))
}

fn xhr_set_timeout(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let ms = to_unsigned_long(agent, val, IntegerConversion::Wrap)?;
    let mut st = st_rc.borrow_mut();
    if !st.is_async && ms != 0 {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "InvalidAccessError",
            "timeout cannot be set for synchronous XMLHttpRequest",
        )?));
    }
    st.timeout = ms;
    Ok(Value::UNDEFINED)
}

fn xhr_get_with_credentials(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(
        xhr_state(agent, this)?.borrow().with_credentials,
    ))
}

fn xhr_set_with_credentials(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let flag = agent.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
    let mut st = st_rc.borrow_mut();
    if (st.ready_state != XHR_UNSENT && st.ready_state != XHR_OPENED) || st.send_flag {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "InvalidStateError",
            "cannot set withCredentials after send()",
        )?));
    }
    st.with_credentials = flag;
    Ok(Value::UNDEFINED)
}

fn xhr_response_text(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let bytes = {
        let st = st_rc.borrow();
        if !matches!(
            st.response_type,
            XhrResponseType::Default | XhrResponseType::Text
        ) {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "InvalidStateError",
                "responseText is only available when responseType is '' or 'text'",
            )?));
        }
        if st.ready_state != XHR_LOADING && st.ready_state != XHR_DONE {
            return agent.string("");
        }
        st.response_bytes.clone()
    };
    let text = String::from_utf8_lossy(&bytes);
    agent.string(&text)
}

fn xhr_response(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let (rt, ready_state, cached) = {
        let st = st_rc.borrow();
        (st.response_type, st.ready_state, st.cached_response)
    };
    if matches!(rt, XhrResponseType::Default | XhrResponseType::Text) {
        return xhr_response_text(agent, this, &[]);
    }
    if ready_state != XHR_DONE {
        return Ok(Value::NULL);
    }
    if let Some(val) = cached {
        return Ok(val);
    }
    let (bytes, mime) = {
        let st = st_rc.borrow();
        let mime = st
            .override_mime
            .clone()
            .or_else(|| {
                st.response_headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
            })
            .unwrap_or_default();
        (st.response_bytes.clone(), mime)
    };
    let computed = match rt {
        XhrResponseType::Json => {
            let text = String::from_utf8_lossy(&bytes);
            let units: Vec<u16> = text.encode_utf16().collect();
            match agent.parse_json(&units) {
                Ok(v) => v,
                Err(Abrupt::Throw(_)) => Value::NULL,
                Err(other) => return Err(other),
            }
        }
        XhrResponseType::ArrayBuffer => {
            let owner = this.as_object().expect("XMLHttpRequest object");
            agent.new_web_array_buffer(owner, &bytes)?
        }
        XhrResponseType::Blob => blob::from_bytes(agent, bytes, mime)?,
        XhrResponseType::Default | XhrResponseType::Text => unreachable!("handled above"),
    };
    st_rc.borrow_mut().cached_response = Some(computed);
    Ok(computed)
}

fn xhr_base_url(agent: &mut Agent) -> JsResult<Option<Url>> {
    with_page(agent, |_, page| {
        if let Some(fetch) = page.fetch.borrow().as_ref() {
            if let Some(url) = fetch.base_url() {
                return Ok(Some(url));
            }
        }
        let current = page.modern_web.current_url();
        if current.serialize() != "about:blank" {
            return Ok(Some(current));
        }
        Ok(None)
    })
}

fn xhr_open(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let method_arg = required_arg(agent, args, 0)?;
    let url_arg = required_arg(agent, args, 1)?;
    let method_raw = to_usv_string(agent, method_arg)?;
    if !is_http_token(&method_raw) {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "invalid HTTP method",
        )?));
    }
    if is_forbidden_method(&method_raw) {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SecurityError",
            "forbidden HTTP method",
        )?));
    }
    let method = normalize_method(&method_raw);
    let url_raw = to_usv_string(agent, url_arg)?;
    let base = xhr_base_url(agent)?;
    let Ok(parsed_url) = Url::parse(&url_raw, base.as_ref()) else {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "invalid URL in XMLHttpRequest.open()",
        )?));
    };
    let is_async = match args.get(2) {
        None => true,
        Some(&v) if v == Value::UNDEFINED => true,
        Some(&v) => agent.to_boolean(v),
    };
    let needs_event = {
        let mut st = st_rc.borrow_mut();
        if !is_async && (st.timeout != 0 || st.response_type != XhrResponseType::Default) {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "InvalidAccessError",
                "synchronous XMLHttpRequest cannot have timeout or responseType",
            )?));
        }
        let prev = st.ready_state;
        st.generation = st.generation.wrapping_add(1);
        st.send_flag = false;
        st.method = method;
        st.url = Some(parsed_url);
        st.is_async = is_async;
        st.request_headers.clear();
        st.status = 0;
        st.status_text.clear();
        st.response_url.clear();
        st.response_headers.clear();
        st.response_bytes.clear();
        st.pending_body = None;
        st.cached_response = None;
        st.ready_state = XHR_OPENED;
        prev != XHR_OPENED
    };
    if needs_event {
        let _ = events::fire_plain_at_object(agent, this, "readystatechange", 0)?;
    }
    Ok(Value::UNDEFINED)
}

fn xhr_set_request_header(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let name_arg = required_arg(agent, args, 0)?;
    let val_arg = required_arg(agent, args, 1)?;
    let name = to_usv_string(agent, name_arg)?;
    let val_raw = to_usv_string(agent, val_arg)?;
    let val_trimmed = val_raw.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
    {
        let st = st_rc.borrow();
        if st.ready_state != XHR_OPENED || st.send_flag {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "InvalidStateError",
                "setRequestHeader() requires OPENED state before send()",
            )?));
        }
    }
    if !is_http_token(&name) || !is_valid_header_value(val_trimmed.as_bytes()) {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "invalid HTTP header name or value",
        )?));
    }
    // Per XHR §4.6.2, forbidden request headers are silently ignored.
    if is_forbidden_request_header(&name, val_trimmed.as_bytes()) {
        return Ok(Value::UNDEFINED);
    }
    let mut st = st_rc.borrow_mut();
    if let Some((_, existing)) = st
        .request_headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(&name))
    {
        existing.extend_from_slice(b", ");
        existing.extend_from_slice(val_trimmed.as_bytes());
    } else {
        if st.request_headers.len() >= MAX_XHR_HEADERS {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "too many request headers",
            )?));
        }
        st.request_headers
            .push((name, val_trimmed.as_bytes().to_vec()));
    }
    Ok(Value::UNDEFINED)
}

fn xhr_override_mime_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let mime_arg = required_arg(agent, args, 0)?;
    let mime = to_usv_string(agent, mime_arg)?;
    let mut st = st_rc.borrow_mut();
    if st.ready_state == XHR_LOADING || st.ready_state == XHR_DONE {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "InvalidStateError",
            "overrideMimeType() cannot be called in LOADING or DONE state",
        )?));
    }
    st.override_mime = Some(mime);
    Ok(Value::UNDEFINED)
}

fn extract_xhr_body(
    agent: &mut Agent,
    value: Value,
) -> JsResult<(Option<Vec<u8>>, Option<String>)> {
    if value.is_nullish() {
        return Ok((None, None));
    }
    if let Some(data) = blob::find(agent, value) {
        let ct = if data.media_type.is_empty() {
            None
        } else {
            Some(data.media_type.clone())
        };
        return Ok((Some(data.bytes.clone()), ct));
    }
    if let Some(obj) = value.as_object() {
        if agent.is_array_buffer(value) || agent.web_view(value).is_some() {
            let bytes = agent.web_buffer_bytes(obj).to_vec();
            return Ok((Some(bytes), None));
        }
    }
    let text = to_usv_string(agent, value)?;
    Ok((
        Some(text.into_bytes()),
        Some("text/plain;charset=UTF-8".to_owned()),
    ))
}

fn fire_xhr_progress(
    agent: &mut Agent,
    xhr: Value,
    kind: &str,
    computable: bool,
    loaded: u64,
    total: u64,
) -> JsResult<()> {
    let ev = events::progress_event(agent, kind, computable, loaded as f64, total as f64)?;
    let _ = events::fire_at_object(agent, xhr, ev)?;
    Ok(())
}

fn complete_xhr_transfer(agent: &mut Agent, xhr: Value, expected_gen: u64) -> JsResult<()> {
    let st_rc = xhr_state(agent, xhr)?;
    let (request, url) = {
        let mut st = st_rc.borrow_mut();
        if st.generation != expected_gen || !st.send_flag {
            return Ok(());
        }
        let Some(url) = st.url.clone() else {
            st.send_flag = false;
            return Ok(());
        };
        let credentials = if st.with_credentials {
            "include".to_owned()
        } else {
            "same-origin".to_owned()
        };
        let req = ScriptRequest {
            method: st.method.clone(),
            url: url.clone(),
            headers: st.request_headers.clone(),
            body: st.pending_body.take(),
            mode: "cors".to_owned(),
            credentials,
            redirect: "follow".to_owned(),
            referrer_policy: String::new(),
        };
        (req, url)
    };

    let response = if url.scheme() == "blob" {
        super::blob_url::fetch(agent, &url, &request.method)?
    } else {
        let host = with_page(agent, |_, page| Ok(page.fetch.borrow().clone()))?;
        match host {
            Some(host) => host.fetch(request).ok(),
            None => None,
        }
    };

    deliver_xhr_response(agent, xhr, expected_gen, response)
}

pub(super) fn finish_async_xhr_transfer(
    agent: &mut Agent,
    xhr: Value,
    expected_gen: u64,
    outcome: Result<Box<super::fetch::ScriptResponse>, super::fetch::NetworkFailure>,
) -> JsResult<()> {
    if let Ok(st_rc) = xhr_state(agent, xhr) {
        st_rc.borrow_mut().pending_fetch_token = None;
    }
    deliver_xhr_response(agent, xhr, expected_gen, outcome.ok().map(|resp| *resp))
}

fn deliver_xhr_response(
    agent: &mut Agent,
    xhr: Value,
    expected_gen: u64,
    response: Option<super::fetch::ScriptResponse>,
) -> JsResult<()> {
    let st_rc = xhr_state(agent, xhr)?;
    {
        let st = st_rc.borrow();
        if st.generation != expected_gen || !st.send_flag {
            return Ok(());
        }
    }

    let Some(resp) = response else {
        {
            let mut st = st_rc.borrow_mut();
            if st.generation != expected_gen {
                return Ok(());
            }
            st.send_flag = false;
            st.status = 0;
            st.status_text.clear();
            st.response_url.clear();
            st.response_headers.clear();
            st.response_bytes.clear();
            st.cached_response = None;
            st.ready_state = XHR_DONE;
        }
        let _ = events::fire_plain_at_object(agent, xhr, "readystatechange", 0)?;
        fire_xhr_progress(agent, xhr, "error", false, 0, 0)?;
        fire_xhr_progress(agent, xhr, "loadend", false, 0, 0)?;
        return Ok(());
    };

    let body_bytes = if let Some(reader) = resp.reader {
        match read_script_body(reader.as_ref()) {
            Ok(b) => b,
            Err(_) => {
                {
                    let mut st = st_rc.borrow_mut();
                    if st.generation != expected_gen {
                        return Ok(());
                    }
                    st.send_flag = false;
                    st.status = 0;
                    st.status_text.clear();
                    st.response_url.clear();
                    st.response_headers.clear();
                    st.response_bytes.clear();
                    st.cached_response = None;
                    st.ready_state = XHR_DONE;
                }
                let _ = events::fire_plain_at_object(agent, xhr, "readystatechange", 0)?;
                fire_xhr_progress(agent, xhr, "error", false, 0, 0)?;
                fire_xhr_progress(agent, xhr, "loadend", false, 0, 0)?;
                return Ok(());
            }
        }
    } else {
        resp.body
    };

    let total = body_bytes.len() as u64;
    {
        let mut st = st_rc.borrow_mut();
        if st.generation != expected_gen {
            return Ok(());
        }
        st.status = resp.status;
        st.status_text = String::from_utf8_lossy(&resp.status_text).into_owned();
        st.response_url = resp
            .url
            .map(|u| u.serialize_without_fragment())
            .unwrap_or_default();
        st.response_headers = resp
            .headers
            .into_iter()
            .filter(|(name, _)| !is_forbidden_response_header_name(name))
            .collect();
        st.response_bytes = body_bytes;
        st.cached_response = None;
        st.ready_state = XHR_HEADERS_RECEIVED;
    }
    let _ = events::fire_plain_at_object(agent, xhr, "readystatechange", 0)?;
    if st_rc.borrow().generation != expected_gen {
        return Ok(());
    }
    st_rc.borrow_mut().ready_state = XHR_LOADING;
    let _ = events::fire_plain_at_object(agent, xhr, "readystatechange", 0)?;
    if st_rc.borrow().generation != expected_gen {
        return Ok(());
    }
    fire_xhr_progress(agent, xhr, "progress", total > 0, total, total)?;
    if st_rc.borrow().generation != expected_gen {
        return Ok(());
    }
    {
        let mut st = st_rc.borrow_mut();
        st.send_flag = false;
        st.ready_state = XHR_DONE;
    }
    let _ = events::fire_plain_at_object(agent, xhr, "readystatechange", 0)?;
    if st_rc.borrow().generation != expected_gen {
        return Ok(());
    }
    fire_xhr_progress(agent, xhr, "load", total > 0, total, total)?;
    if st_rc.borrow().generation != expected_gen {
        return Ok(());
    }
    fire_xhr_progress(agent, xhr, "loadend", total > 0, total, total)?;
    Ok(())
}

fn xhr_async_deliver(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let payload = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(arr) = PrivateArray::from_value(payload) else {
        return Ok(Value::UNDEFINED);
    };
    let xhr = arr.get(agent, 0)?;
    let expected_gen = arr.get(agent, 1)?.as_number().unwrap_or(0.0) as u64;
    complete_xhr_transfer(agent, xhr, expected_gen)?;
    Ok(Value::UNDEFINED)
}

fn xhr_async_fail(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let payload = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(arr) = PrivateArray::from_value(payload) else {
        return Ok(Value::UNDEFINED);
    };
    let xhr = arr.get(agent, 0)?;
    let expected_gen = arr.get(agent, 1)?.as_number().unwrap_or(0.0) as u64;
    deliver_xhr_response(agent, xhr, expected_gen, None)?;
    Ok(Value::UNDEFINED)
}

fn xhr_send(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let (method, is_async) = {
        let st = st_rc.borrow();
        if st.ready_state != XHR_OPENED || st.send_flag {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "InvalidStateError",
                "send() requires OPENED state and no active send",
            )?));
        }
        (st.method.clone(), st.is_async)
    };
    let body_arg = args.first().copied().unwrap_or(Value::NULL);
    let (body_bytes, default_ct) = if method == "GET" || method == "HEAD" {
        (None, None)
    } else {
        extract_xhr_body(agent, body_arg)?
    };
    let generation = {
        let mut st = st_rc.borrow_mut();
        if let Some(ct) = default_ct {
            let has_ct = st
                .request_headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
            if !has_ct && st.request_headers.len() < MAX_XHR_HEADERS {
                st.request_headers
                    .push(("Content-Type".to_owned(), ct.into_bytes()));
            }
        }
        st.send_flag = true;
        st.generation = st.generation.wrapping_add(1);
        st.pending_body = body_bytes;
        st.generation
    };
    if is_async {
        fire_xhr_progress(agent, this, "loadstart", false, 0, 0)?;
        if st_rc.borrow().generation == generation {
            let async_req = {
                let st = st_rc.borrow();
                st.url.as_ref().and_then(|url| {
                    if url.scheme() == "blob" {
                        return None;
                    }
                    let credentials = if st.with_credentials {
                        "include".to_owned()
                    } else {
                        "same-origin".to_owned()
                    };
                    Some(ScriptRequest {
                        method: st.method.clone(),
                        url: url.clone(),
                        headers: st.request_headers.clone(),
                        body: st.pending_body.clone(),
                        mode: "cors".to_owned(),
                        credentials,
                        redirect: "follow".to_owned(),
                        referrer_policy: String::new(),
                    })
                })
            };
            let host = with_page(agent, |_, page| Ok(page.fetch.borrow().clone()))?;
            if let (Some(req), Some(host)) = (async_req, host) {
                if let Some(started) = host.start_fetch(req) {
                    st_rc.borrow_mut().pending_body = None;
                    if let Ok(id) = started {
                        if let Some(token) =
                            super::fetch::register_pending_xhr(agent, this, generation, id, host)?
                        {
                            st_rc.borrow_mut().pending_fetch_token = Some(token);
                            return Ok(Value::UNDEFINED);
                        }
                    }
                    let fail =
                        Value::object(agent.new_native_function(xhr_async_fail, "xhrFail", 1)?);
                    let payload =
                        PrivateArray::new(agent, &[this, Value::number(generation as f64)])?;
                    agent.enqueue_microtask(fail, payload.value())?;
                    return Ok(Value::UNDEFINED);
                }
            }
            let deliver =
                Value::object(agent.new_native_function(xhr_async_deliver, "xhrDeliver", 1)?);
            let payload = PrivateArray::new(agent, &[this, Value::number(generation as f64)])?;
            agent.enqueue_microtask(deliver, payload.value())?;
        }
    } else {
        complete_xhr_transfer(agent, this, generation)?;
    }
    Ok(Value::UNDEFINED)
}

fn xhr_abort(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let (fire_events, pending_token) = {
        let mut st = st_rc.borrow_mut();
        let active = (st.ready_state == XHR_OPENED && st.send_flag)
            || st.ready_state == XHR_HEADERS_RECEIVED
            || st.ready_state == XHR_LOADING;
        let token = st.pending_fetch_token.take();
        st.generation = st.generation.wrapping_add(1);
        st.send_flag = false;
        st.pending_body = None;
        st.status = 0;
        st.status_text.clear();
        st.response_url.clear();
        st.response_headers.clear();
        st.response_bytes.clear();
        st.cached_response = None;
        if active {
            st.ready_state = XHR_DONE;
            (true, token)
        } else {
            st.ready_state = XHR_UNSENT;
            (false, token)
        }
    };
    if let Some(token) = pending_token {
        super::fetch::cancel_pending_xhr(agent, token)?;
    }
    if fire_events {
        let _ = events::fire_plain_at_object(agent, this, "readystatechange", 0)?;
        fire_xhr_progress(agent, this, "abort", false, 0, 0)?;
        fire_xhr_progress(agent, this, "loadend", false, 0, 0)?;
        st_rc.borrow_mut().ready_state = XHR_UNSENT;
    }
    Ok(Value::UNDEFINED)
}

fn xhr_get_response_header(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let name_arg = required_arg(agent, args, 0)?;
    let name = to_usv_string(agent, name_arg)?;
    let st = st_rc.borrow();
    if st.ready_state < XHR_HEADERS_RECEIVED || is_forbidden_response_header_name(&name) {
        return Ok(Value::NULL);
    }
    let mut parts: Vec<String> = Vec::new();
    for (k, v) in &st.response_headers {
        if k.eq_ignore_ascii_case(&name) {
            parts.push(String::from_utf8_lossy(v).into_owned());
        }
    }
    if parts.is_empty() {
        return Ok(Value::NULL);
    }
    let joined = parts.join(", ");
    agent.string(&joined)
}

fn xhr_get_all_response_headers(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let st_rc = xhr_state(agent, this)?;
    let st = st_rc.borrow();
    if st.ready_state < XHR_HEADERS_RECEIVED {
        return agent.string("");
    }
    let mut entries: Vec<(String, String)> = st
        .response_headers
        .iter()
        .filter(|(k, _)| !is_forbidden_response_header_name(k))
        .map(|(k, v)| {
            (
                k.to_ascii_lowercase(),
                String::from_utf8_lossy(v).into_owned(),
            )
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (k, v) in entries {
        out.push_str(&k);
        out.push_str(": ");
        out.push_str(&v);
        out.push_str("\r\n");
    }
    agent.string(&out)
}

// ============================================================================
// 3. History, Location, PopStateEvent, HashChangeEvent
// ============================================================================

struct PopStateExtra {
    state: Value,
}

fn trace_pop_state_extra(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(ex) = state.downcast_ref::<PopStateExtra>() {
        visit(ex.state);
    }
}

struct HashChangeExtra {
    old_url: String,
    new_url: String,
}

fn install_history_and_location(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        POP_STATE_EVENT,
        Some("Event"),
        construct_pop_state_event,
        1,
        &[("state", "get state", pop_state_event_state)],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        HASH_CHANGE_EVENT,
        Some("Event"),
        construct_hash_change_event,
        1,
        &[
            ("oldURL", "get oldURL", hash_change_old_url),
            ("newURL", "get newURL", hash_change_new_url),
        ],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        HISTORY,
        None,
        illegal_constructor,
        0,
        &[
            ("length", "get length", history_length),
            ("state", "get state", history_state),
        ],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "scrollRestoration",
                history_get_scroll_restoration,
                Some(history_set_scroll_restoration),
            )?;
            define_method(agent, proto, "pushState", history_push_state, 2)?;
            define_method(agent, proto, "replaceState", history_replace_state, 2)?;
            define_method(agent, proto, "back", history_back, 0)?;
            define_method(agent, proto, "forward", history_forward, 0)?;
            define_method(agent, proto, "go", history_go, 0)
        },
    )?;
    install_interface(
        agent,
        LOCATION,
        None,
        illegal_constructor,
        0,
        &[
            ("origin", "get origin", location_origin),
            ("protocol", "get protocol", location_protocol),
            ("host", "get host", location_host),
            ("hostname", "get hostname", location_hostname),
            ("port", "get port", location_port),
            ("pathname", "get pathname", location_pathname),
            ("search", "get search", location_search),
        ],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "href",
                location_get_href,
                Some(location_set_href),
            )?;
            define_accessor(
                agent,
                proto,
                "hash",
                location_get_hash,
                Some(location_set_hash),
            )?;
            define_method(agent, proto, "toString", location_get_href, 0)?;
            define_method(agent, proto, "assign", location_assign, 1)?;
            define_method(agent, proto, "replace", location_replace, 1)?;
            define_method(agent, proto, "reload", location_reload, 0)
        },
    )?;

    let window_proto = prototype(agent, "Window")?;
    define_accessor(agent, window_proto, "history", window_history, None)?;
    define_accessor(
        agent,
        window_proto,
        "location",
        window_location,
        Some(set_window_location),
    )?;
    events::install_named_handlers(agent, window_proto, &["popstate", "hashchange"])?;

    let doc_proto = prototype(agent, "Document")?;
    define_accessor(
        agent,
        doc_proto,
        "location",
        document_location,
        Some(set_window_location),
    )?;
    Ok(())
}

fn construct_pop_state_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("PopStateEvent requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    let init = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let state_val = if let Some(obj) = init.as_object() {
        let k = agent.heap.key("state")?;
        let v = agent.get(obj, k)?;
        if v == Value::UNDEFINED {
            Value::NULL
        } else {
            v
        }
    } else {
        Value::NULL
    };
    let flags = events::init_options(agent, init)?;
    let extra = agent.new_traced_host_state(
        POP_STATE_EVENT,
        agent.intrinsics.object_prototype,
        PopStateExtra { state: state_val },
        0,
        Some(trace_pop_state_extra),
    )?;
    with_root(agent, event_type, |agent| {
        with_root(agent, Value::object(extra), |agent| {
            let proto = agent.host_prototype_from_new_target(POP_STATE_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::NULL,
                Value::object(extra),
            )
        })
    })
}

fn pop_state_event_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    match extra
        .as_object()
        .and_then(|o| agent.host_state::<PopStateExtra>(o, POP_STATE_EVENT))
    {
        Some(ex) => Ok(ex.state),
        None => agent.type_error("expected a PopStateEvent"),
    }
}

fn construct_hash_change_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("HashChangeEvent requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    let init = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let (old_url, new_url) = if let Some(obj) = init.as_object() {
        let old_k = agent.heap.key("oldURL")?;
        let old_v = agent.get(obj, old_k)?;
        let old_s = if old_v == Value::UNDEFINED {
            String::new()
        } else {
            to_usv_string(agent, old_v)?
        };
        let new_k = agent.heap.key("newURL")?;
        let new_v = agent.get(obj, new_k)?;
        let new_s = if new_v == Value::UNDEFINED {
            String::new()
        } else {
            to_usv_string(agent, new_v)?
        };
        (old_s, new_s)
    } else {
        (String::new(), String::new())
    };
    let flags = events::init_options(agent, init)?;
    let extra = agent.new_traced_host_state(
        HASH_CHANGE_EVENT,
        agent.intrinsics.object_prototype,
        HashChangeExtra { old_url, new_url },
        0,
        None,
    )?;
    with_root(agent, event_type, |agent| {
        with_root(agent, Value::object(extra), |agent| {
            let proto = agent.host_prototype_from_new_target(HASH_CHANGE_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::NULL,
                Value::object(extra),
            )
        })
    })
}

fn hash_change_extra(agent: &mut Agent, this: Value) -> JsResult<Rc<HashChangeExtra>> {
    let extra = events::event_extra_value(agent, this)?;
    match extra
        .as_object()
        .and_then(|o| agent.host_state::<HashChangeExtra>(o, HASH_CHANGE_EVENT))
    {
        Some(ex) => Ok(ex),
        None => agent.type_error("expected a HashChangeEvent"),
    }
}

fn hash_change_old_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = hash_change_extra(agent, this)?.old_url.clone();
    agent.string(&s)
}

fn hash_change_new_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = hash_change_extra(agent, this)?.new_url.clone();
    agent.string(&s)
}

fn fire_popstate(agent: &mut Agent, state_val: Value) -> JsResult<()> {
    let window_val = with_page(agent, |_, page| Ok(page.window))?;
    let extra = agent.new_traced_host_state(
        POP_STATE_EVENT,
        agent.intrinsics.object_prototype,
        PopStateExtra { state: state_val },
        0,
        Some(trace_pop_state_extra),
    )?;
    with_root(agent, Value::object(extra), |agent| {
        let ev = events::trusted_event_with_extra(
            agent,
            POP_STATE_EVENT,
            "popstate",
            0,
            Value::NULL,
            Value::object(extra),
        )?;
        let _ = events::fire_at_object(agent, window_val, ev)?;
        Ok(())
    })
}

fn fire_hashchange(agent: &mut Agent, old_url: String, new_url: String) -> JsResult<()> {
    let window_val = with_page(agent, |_, page| Ok(page.window))?;
    let extra = agent.new_traced_host_state(
        HASH_CHANGE_EVENT,
        agent.intrinsics.object_prototype,
        HashChangeExtra { old_url, new_url },
        0,
        None,
    )?;
    with_root(agent, Value::object(extra), |agent| {
        let ev = events::trusted_event_with_extra(
            agent,
            HASH_CHANGE_EVENT,
            "hashchange",
            0,
            Value::NULL,
            Value::object(extra),
        )?;
        let _ = events::fire_at_object(agent, window_val, ev)?;
        Ok(())
    })
}

fn window_history(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        page.modern_web.objects.get(agent, SLOT_HISTORY)
    })
}

fn window_location(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        page.modern_web.objects.get(agent, SLOT_LOCATION)
    })
}

fn document_location(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let doc_id = super::require_receiver(
        agent,
        this,
        |kind| matches!(kind, NodeKind::Document),
        "expected a Document receiver",
    )?;
    with_page(agent, |agent, page| {
        if doc_id.document() == page.main {
            page.modern_web.objects.get(agent, SLOT_LOCATION)
        } else {
            Ok(Value::NULL)
        }
    })
}

fn set_window_location(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    navigate_location(agent, raw, false)
}

fn require_history(agent: &mut Agent, this: Value) -> JsResult<()> {
    let expected = with_page(agent, |agent, page| {
        page.modern_web.objects.get(agent, SLOT_HISTORY)
    })?;
    if this != expected {
        return agent.type_error("expected a History receiver");
    }
    Ok(())
}

fn require_location(agent: &mut Agent, this: Value) -> JsResult<()> {
    let expected = with_page(agent, |agent, page| {
        page.modern_web.objects.get(agent, SLOT_LOCATION)
    })?;
    if this != expected {
        return agent.type_error("expected a Location receiver");
    }
    Ok(())
}

fn history_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_history(agent, this)?;
    with_page(agent, |_, page| {
        Ok(Value::number(
            page.modern_web.history_entries.borrow().len() as f64,
        ))
    })
}

fn history_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_history(agent, this)?;
    with_page(agent, |agent, page| {
        page.modern_web.objects.get(agent, SLOT_HISTORY_STATE)
    })
}

fn history_get_scroll_restoration(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_history(agent, this)?;
    let manual = with_page(agent, |_, page| {
        Ok(page.modern_web.scroll_restoration_manual.get())
    })?;
    agent.string(if manual { "manual" } else { "auto" })
}

fn history_set_scroll_restoration(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    require_history(agent, this)?;
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    let sid = coerce_string(agent, raw)?;
    let text = agent.heap.string(sid).to_text();
    let manual = match text.as_str() {
        "auto" => false,
        "manual" => true,
        _ => return Ok(Value::UNDEFINED),
    };
    with_page(agent, |_, page| {
        page.modern_web.scroll_restoration_manual.set(manual);
        Ok(Value::UNDEFINED)
    })
}

fn is_same_origin_for_history(current: &Url, target: &Url) -> bool {
    if current.scheme() == "file" && target.scheme() == "file" {
        return true;
    }
    let cur_origin = current.origin();
    let tgt_origin = target.origin();
    !cur_origin.is_opaque() && cur_origin == tgt_origin
}

fn history_mutate_state(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
    push: bool,
) -> JsResult<Value> {
    require_history(agent, this)?;
    let data = required_arg(agent, args, 0)?;
    let _unused = required_arg(agent, args, 1)?;
    let url_arg = args.get(2).copied().unwrap_or(Value::UNDEFINED);

    // Structured-clone the state data (throws DataCloneError for non-cloneable values).
    let serialized = if data == Value::NULL || data == Value::UNDEFINED {
        None
    } else {
        Some(structured_clone::serialize_with_transfer(agent, data, &[])?.value)
    };

    let current_url = with_page(agent, |_, page| Ok(page.modern_web.current_url()))?;
    let next_url = if url_arg.is_nullish() {
        current_url.clone()
    } else {
        let raw = to_usv_string(agent, url_arg)?;
        if raw.is_empty() {
            current_url.clone()
        } else {
            let Ok(parsed) = Url::parse(&raw, Some(&current_url)) else {
                return Err(Abrupt::Throw(dom_exception::new(
                    agent,
                    "SecurityError",
                    "failed to resolve URL in History state update",
                )?));
            };
            if !is_same_origin_for_history(&current_url, &parsed) {
                return Err(Abrupt::Throw(dom_exception::new(
                    agent,
                    "SecurityError",
                    "cannot push or replace history state with a cross-origin URL",
                )?));
            }
            parsed
        }
    };

    let cached_val = match &serialized {
        Some(s) => structured_clone::deserialize_with_transfer(agent, s, Vec::new())?.0,
        None => Value::NULL,
    };

    with_root(agent, cached_val, |agent| {
        with_page(agent, |agent, page| {
            let mut entries = page.modern_web.history_entries.borrow_mut();
            let idx = page.modern_web.history_index.get();
            if push {
                entries.truncate(idx + 1);
                if entries.len() >= MAX_HISTORY_ENTRIES {
                    entries.remove(0);
                }
                entries.push(HistoryEntry {
                    url: next_url,
                    state: serialized,
                });
                page.modern_web
                    .history_index
                    .set(entries.len().saturating_sub(1));
            } else if let Some(entry) = entries.get_mut(idx) {
                entry.url = next_url;
                entry.state = serialized;
            }
            drop(entries);
            page.modern_web
                .objects
                .set(agent, SLOT_HISTORY_STATE, cached_val)?;
            Ok(Value::UNDEFINED)
        })
    })
}

fn history_push_state(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    history_mutate_state(agent, this, args, true)
}

fn history_replace_state(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    history_mutate_state(agent, this, args, false)
}

fn history_traverse(agent: &mut Agent, delta: i32) -> JsResult<Value> {
    if delta == 0 {
        return Ok(Value::UNDEFINED);
    }
    let transition = with_page(agent, |_, page| {
        let entries = page.modern_web.history_entries.borrow();
        let current = page.modern_web.history_index.get();
        let target = (current as isize).checked_add(delta as isize);
        let Some(target) = target.filter(|&i| i >= 0 && (i as usize) < entries.len()) else {
            return Ok(None);
        };
        let target = target as usize;
        let old_url = entries[current].url.serialize();
        let new_url = entries[target].url.serialize();
        let serialized = entries[target].state.clone();
        page.modern_web.history_index.set(target);
        Ok(Some((old_url, new_url, serialized)))
    })?;
    let Some((old_url, new_url, serialized)) = transition else {
        return Ok(Value::UNDEFINED);
    };
    let state_val = match &serialized {
        Some(s) => structured_clone::deserialize_with_transfer(agent, s, Vec::new())?.0,
        None => Value::NULL,
    };
    with_root(agent, state_val, |agent| {
        with_page(agent, |agent, page| {
            page.modern_web
                .objects
                .set(agent, SLOT_HISTORY_STATE, state_val)
        })?;
        fire_popstate(agent, state_val)?;
        let old_base = old_url.split('#').next().unwrap_or(&old_url);
        let new_base = new_url.split('#').next().unwrap_or(&new_url);
        if old_url != new_url && old_base == new_base {
            fire_hashchange(agent, old_url, new_url)?;
        }
        Ok(Value::UNDEFINED)
    })
}

fn history_back(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_history(agent, this)?;
    history_traverse(agent, -1)
}

fn history_forward(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_history(agent, this)?;
    history_traverse(agent, 1)
}

fn history_go(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_history(agent, this)?;
    let delta = match args.first() {
        None => 0,
        Some(&v) if v == Value::UNDEFINED => 0,
        Some(&v) => to_long(agent, v, IntegerConversion::Wrap)?,
    };
    history_traverse(agent, delta)
}

fn location_url(agent: &mut Agent, this: Value) -> JsResult<Url> {
    require_location(agent, this)?;
    with_page(agent, |_, page| Ok(page.modern_web.current_url()))
}

fn location_get_href(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    agent.string(&url.serialize())
}

fn location_origin(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    agent.string(&url.origin().serialize())
}

fn location_protocol(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    agent.string(&format!("{}:", url.scheme()))
}

fn location_host(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    let host = match (url.host(), url.port()) {
        (Some(h), Some(p)) => format!("{}:{p}", h.serialize()),
        (Some(h), None) => h.serialize(),
        (None, _) => String::new(),
    };
    agent.string(&host)
}

fn location_hostname(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    let hostname = url.host().map_or_else(String::new, |h| h.serialize());
    agent.string(&hostname)
}

fn location_port(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    let port = url.port().map_or_else(String::new, |p| p.to_string());
    agent.string(&port)
}

fn location_pathname(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    agent.string(&url.pathname())
}

fn location_search(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    let search = match url.query() {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    agent.string(&search)
}

fn location_get_hash(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let url = location_url(agent, this)?;
    let hash = match url.fragment() {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    agent.string(&hash)
}

fn navigate_location(agent: &mut Agent, raw_arg: Value, replace: bool) -> JsResult<Value> {
    let raw = to_usv_string(agent, raw_arg)?;
    let current = with_page(agent, |_, page| Ok(page.modern_web.current_url()))?;
    let Ok(next) = Url::parse(&raw, Some(&current)) else {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "SyntaxError",
            "invalid URL for Location navigation",
        )?));
    };
    let old_str = current.serialize();
    let new_str = next.serialize();
    let hash_only = old_str != new_str
        && old_str.split('#').next().unwrap_or(&old_str)
            == new_str.split('#').next().unwrap_or(&new_str);
    with_page(agent, |agent, page| {
        let mut entries = page.modern_web.history_entries.borrow_mut();
        let idx = page.modern_web.history_index.get();
        if replace {
            if let Some(entry) = entries.get_mut(idx) {
                entry.url = next;
                entry.state = None;
            }
        } else {
            entries.truncate(idx + 1);
            if entries.len() >= MAX_HISTORY_ENTRIES {
                entries.remove(0);
            }
            entries.push(HistoryEntry {
                url: next,
                state: None,
            });
            page.modern_web
                .history_index
                .set(entries.len().saturating_sub(1));
        }
        drop(entries);
        page.modern_web
            .objects
            .set(agent, SLOT_HISTORY_STATE, Value::NULL)
    })?;
    if hash_only {
        fire_hashchange(agent, old_str, new_str)?;
    }
    Ok(Value::UNDEFINED)
}

fn location_set_href(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_location(agent, this)?;
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    navigate_location(agent, raw, false)
}

fn location_set_hash(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let current = location_url(agent, this)?;
    let raw = to_usv_string(agent, args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let trimmed = raw.strip_prefix('#').unwrap_or(&raw);
    let base = current.serialize_without_fragment();
    let target = if trimmed.is_empty() {
        base
    } else {
        format!("{base}#{trimmed}")
    };
    let target_val = agent.string(&target)?;
    navigate_location(agent, target_val, false)
}

fn location_assign(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_location(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    navigate_location(agent, raw, false)
}

fn location_replace(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_location(agent, this)?;
    let raw = required_arg(agent, args, 0)?;
    navigate_location(agent, raw, true)
}

fn location_reload(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_location(agent, this)?;
    Ok(Value::UNDEFINED)
}

// ============================================================================
// 4. CSS Namespace (CSS.supports & CSS.escape)
// ============================================================================

fn install_css_namespace(agent: &mut Agent) -> JsResult<()> {
    let css = agent.new_object()?;
    let tag = Value::string(agent.heap.intern_str("CSS")?);
    agent.define_property_or_throw(
        css,
        PropertyKey::Symbol(agent.symbols.to_string_tag),
        PropertyDescriptor::data_with(tag, false, false, true),
    )?;
    define_method(agent, css, "supports", css_supports, 1)?;
    define_method(agent, css, "escape", css_escape, 1)?;
    let global = agent.intrinsics.global;
    let key = agent.heap.key("CSS")?;
    agent.define_property_or_throw(
        global,
        key,
        PropertyDescriptor::data_with(Value::object(css), true, false, true),
    )
}

fn supports_declaration_text(decl_text: &str, allow_important: bool) -> bool {
    if decl_text.len() > MAX_CSS_SUPPORTS_BYTES {
        return false;
    }
    let limits = CssLimits {
        max_diagnostics: 0,
        max_input_bytes: MAX_CSS_SUPPORTS_BYTES,
        ..CssLimits::default()
    };
    let Ok(parser) = CssParser::new(limits, Default::default()) else {
        return false;
    };
    let Ok(parsed) = parser.declaration(decl_text) else {
        return false;
    };
    let Some(decl) = parsed.value else {
        return false;
    };
    if !allow_important && decl.important {
        return false;
    }
    parse_declaration(&decl).is_ok()
}

fn supports_selector_text(sel_text: &str) -> bool {
    if sel_text.is_empty() || sel_text.len() > MAX_CSS_SUPPORTS_BYTES {
        return false;
    }
    let limits = CssLimits {
        max_diagnostics: 0,
        max_input_bytes: MAX_CSS_SUPPORTS_BYTES,
        ..CssLimits::default()
    };
    let Ok(parser) = CssParser::new(limits, Default::default()) else {
        return false;
    };
    match parser.selector_list(sel_text, &NamespaceMap::default()) {
        Ok(parsed) => parsed.value.is_ok(),
        Err(_) => false,
    }
}

/// Find the byte index of the closing `)` matching the opening `(` at `bytes[0]`,
/// respecting CSS strings, escapes, and nested parentheses.
fn find_matching_paren(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'(') {
        return None;
    }
    let mut depth: usize = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => {
                i += 2;
                continue;
            }
            b'"' | b'\'' => quote = Some(b),
            b'(' => {
                depth = depth.checked_add(1)?;
                if depth > MAX_CSS_SUPPORTS_DEPTH {
                    return None;
                }
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn strip_ascii_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    if s.len() < kw.len() {
        return None;
    }
    let prefix = s.get(..kw.len())?;
    if !prefix.eq_ignore_ascii_case(kw) {
        return None;
    }
    let rest = &s[kw.len()..];
    // Keyword must be followed by whitespace or `(` (e.g. `not(` or `not (`).
    let first = rest.as_bytes().first().copied()?;
    if first.is_ascii_whitespace() || first == b'(' {
        Some(rest.trim_start())
    } else {
        None
    }
}

/// Evaluate a `<supports-condition>` string with bounded recursion depth.
fn eval_supports_condition(input: &str, depth: usize) -> Option<bool> {
    if depth > MAX_CSS_SUPPORTS_DEPTH || input.len() > MAX_CSS_SUPPORTS_BYTES {
        return None;
    }
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    // `not <supports-in-parens>`
    if let Some(rest) = strip_ascii_keyword(s, "not") {
        let (val, tail) = eval_supports_in_parens(rest, depth + 1)?;
        if tail.trim().is_empty() {
            return Some(!val);
        }
        return None;
    }
    let (first_val, mut rest) = eval_supports_in_parens(s, depth + 1)?;
    rest = rest.trim_start();
    if rest.is_empty() {
        return Some(first_val);
    }
    let mut mode: Option<bool> = None; // Some(true) = AND, Some(false) = OR
    let mut acc = first_val;
    while !rest.is_empty() {
        let is_and = if let Some(after) = strip_ascii_keyword(rest, "and") {
            rest = after;
            true
        } else {
            let after = strip_ascii_keyword(rest, "or")?;
            rest = after;
            false
        };
        match mode {
            None => mode = Some(is_and),
            Some(prev) if prev != is_and => return None, // Mixing `and` and `or` without parens is invalid.
            Some(_) => {}
        }
        let (rhs, tail) = eval_supports_in_parens(rest, depth + 1)?;
        if is_and {
            acc = acc && rhs;
        } else {
            acc = acc || rhs;
        }
        rest = tail.trim_start();
    }
    Some(acc)
}

fn eval_supports_in_parens(input: &str, depth: usize) -> Option<(bool, &str)> {
    if depth > MAX_CSS_SUPPORTS_DEPTH {
        return None;
    }
    let s = input.trim_start();
    // `selector(...)`
    if s.len() >= 9
        && s.get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case("selector("))
    {
        let paren_part = &s[8..];
        let end = find_matching_paren(paren_part)?;
        let inner = &paren_part[1..end];
        let rest = &paren_part[end + 1..];
        return Some((supports_selector_text(inner.trim()), rest));
    }
    // `(...)`
    if s.starts_with('(') {
        let end = find_matching_paren(s)?;
        let inner = s[1..end].trim();
        let rest = &s[end + 1..];
        if inner.is_empty() {
            return Some((false, rest));
        }
        // Check if inner is a nested `<supports-condition>` (starts with `(`, `not `, or `selector(`).
        if inner.starts_with('(')
            || strip_ascii_keyword(inner, "not").is_some()
            || (inner.len() >= 9
                && inner
                    .get(..9)
                    .is_some_and(|p| p.eq_ignore_ascii_case("selector(")))
        {
            if let Some(nested) = eval_supports_condition(inner, depth + 1) {
                return Some((nested, rest));
            }
        }
        return Some((supports_declaration_text(inner, true), rest));
    }
    None
}

fn css_supports(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let first = required_arg(agent, args, 0)?;
    if args.len() >= 2 {
        let prop_id = coerce_string(agent, first)?;
        let prop = agent.heap.string(prop_id).to_text();
        let val_id = coerce_string(agent, args[1])?;
        let val = agent.heap.string(val_id).to_text();
        if prop.contains(':') || prop.contains(';') || prop.contains('{') || prop.contains('}') {
            return Ok(Value::FALSE);
        }
        let combined = format!("{prop}: {val}");
        return Ok(Value::boolean(supports_declaration_text(&combined, false)));
    }
    let cond_id = coerce_string(agent, first)?;
    let cond = agent.heap.string(cond_id).to_text();
    if let Some(result) = eval_supports_condition(&cond, 0) {
        return Ok(Value::boolean(result));
    }
    // CSS Conditional Rules 3 §4.1: retry wrapped in parentheses (handles `CSS.supports("display: grid")`).
    let wrapped = format!("({cond})");
    Ok(Value::boolean(
        eval_supports_condition(&wrapped, 0).unwrap_or(false),
    ))
}

/// `CSS.escape(ident)` following CSSOM §2.1.
fn css_escape(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let arg = required_arg(agent, args, 0)?;
    let sid = coerce_string(agent, arg)?;
    let text = agent.heap.string(sid).to_text();
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let first = chars.first().copied();
    let mut out = String::with_capacity(text.len());
    for (i, ch) in chars.into_iter().enumerate() {
        let cp = ch as u32;
        if cp == 0 {
            out.push('\u{FFFD}');
        } else if (0x0001..=0x001F).contains(&cp)
            || cp == 0x007F
            || (i == 0 && ch.is_ascii_digit())
            || (i == 1 && ch.is_ascii_digit() && first == Some('-'))
        {
            out.push('\\');
            out.push_str(&format!("{cp:x}"));
            out.push(' ');
        } else if i == 0 && ch == '-' && len == 1 {
            out.push_str("\\-");
        } else if cp >= 0x80 || ch == '-' || ch == '_' || ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    agent.string(&out)
}

// ============================================================================
// 5. requestIdleCallback / cancelIdleCallback & IdleDeadline
// ============================================================================

struct IdleDeadlineState {
    did_timeout: bool,
    deadline_ms: f64,
}

fn install_idle_callback(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        IDLE_DEADLINE,
        None,
        illegal_constructor,
        0,
        &[("didTimeout", "get didTimeout", idle_did_timeout)],
        |agent, proto| define_method(agent, proto, "timeRemaining", idle_time_remaining, 0),
    )?;
    let global = agent.intrinsics.global;
    define_method(
        agent,
        global,
        "requestIdleCallback",
        request_idle_callback,
        1,
    )?;
    define_method(agent, global, "cancelIdleCallback", cancel_idle_callback, 1)
}

fn idle_deadline_state(agent: &mut Agent, value: Value) -> JsResult<Rc<IdleDeadlineState>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<IdleDeadlineState>(o, IDLE_DEADLINE))
    {
        Some(st) => Ok(st),
        None => agent.type_error("expected an IdleDeadline"),
    }
}

fn idle_did_timeout(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(
        idle_deadline_state(agent, this)?.did_timeout,
    ))
}

fn idle_time_remaining(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let deadline_ms = idle_deadline_state(agent, this)?.deadline_ms;
    let now_ms = with_page(agent, |_, page| Ok(page.now.get().as_secs_f64() * 1000.0))?;
    let remaining = (deadline_ms - now_ms).clamp(0.0, 50.0);
    Ok(Value::number(remaining))
}

fn run_idle_datum(agent: &mut Agent, datum: Value) -> JsResult<()> {
    let Some(record) = PrivateArray::from_value(datum) else {
        return Ok(());
    };
    let id = record.get(agent, 0)?.as_number().unwrap_or(0.0) as u32;
    let callback = record.get(agent, 1)?;
    let timeout_ms = record.get(agent, 2)?.as_number().unwrap_or(-1.0);
    let (cancelled, now_ms) = with_page(agent, |_, page| {
        let cur = page.modern_web.idle_pending_count.get();
        page.modern_web
            .idle_pending_count
            .set(cur.saturating_sub(1));
        let was_cancelled = page.modern_web.idle_cancelled.borrow_mut().remove(&id);
        let now_ms = page.now.get().as_secs_f64() * 1000.0;
        Ok((was_cancelled, now_ms))
    })?;
    if cancelled {
        return Ok(());
    }
    let did_timeout = timeout_ms == 0.0;
    let deadline_ms = if did_timeout { now_ms } else { now_ms + 50.0 };
    let proto = prototype(agent, IDLE_DEADLINE)?;
    let deadline_obj = agent.new_traced_host_state(
        IDLE_DEADLINE,
        proto,
        IdleDeadlineState {
            did_timeout,
            deadline_ms,
        },
        0,
        None,
    )?;
    let deadline_val = Value::object(deadline_obj);
    with_root(agent, deadline_val, |agent| {
        if let Err(err) = agent.call(callback, Value::UNDEFINED, &[deadline_val]) {
            match err {
                Abrupt::Throw(thrown) => events::report_callback_error(agent, thrown)?,
                other => return Err(other),
            }
        }
        Ok(())
    })
}

fn run_idle_microtask(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let datum = args.first().copied().unwrap_or(Value::UNDEFINED);
    run_idle_datum(agent, datum)?;
    Ok(Value::UNDEFINED)
}

fn request_idle_callback(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    window::receiver(agent, this)?;
    let callback = required_arg(agent, args, 0)?;
    if !agent.is_callable(callback) {
        return agent.type_error("requestIdleCallback callback must be callable");
    }
    let mut timeout_ms: f64 = -1.0;
    if let Some(&opts) = args.get(1) {
        if !opts.is_nullish() {
            let Some(obj) = opts.as_object() else {
                return agent.type_error("IdleRequestOptions must be an object");
            };
            let k = agent.heap.key("timeout")?;
            let v = agent.get(obj, k)?;
            if v != Value::UNDEFINED {
                let ms = to_unsigned_long(agent, v, IntegerConversion::Wrap)?;
                timeout_ms = f64::from(ms);
            }
        }
    }
    let id = with_page(agent, |agent, page| {
        let count = page.modern_web.idle_pending_count.get();
        if count >= MAX_IDLE_CALLBACKS {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "QuotaExceededError",
                "maximum pending requestIdleCallback limit reached",
            )?));
        }
        let id = page.modern_web.next_idle_id.get();
        let next = id.checked_add(1).unwrap_or(1);
        page.modern_web.next_idle_id.set(next);
        page.modern_web.idle_pending_count.set(count + 1);
        Ok(id)
    })?;
    let datum = PrivateArray::new(
        agent,
        &[
            Value::number(f64::from(id)),
            callback,
            Value::number(timeout_ms),
        ],
    )?;
    with_root(agent, datum.value(), |agent| {
        if !window::queue_native_task(agent, run_idle_datum, datum.value())? {
            let runner =
                Value::object(agent.new_native_function(run_idle_microtask, "runIdle", 1)?);
            agent.enqueue_microtask(runner, datum.value())?;
        }
        Ok(Value::number(f64::from(id)))
    })
}

fn cancel_idle_callback(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    window::receiver(agent, this)?;
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    let id = to_unsigned_long(agent, raw, IntegerConversion::Wrap)?;
    with_page(agent, |_, page| {
        if id != 0 {
            let mut cancelled = page.modern_web.idle_cancelled.borrow_mut();
            if cancelled.len() < MAX_IDLE_CALLBACKS * 2 {
                cancelled.insert(id);
            }
        }
        Ok(Value::UNDEFINED)
    })
}

// ============================================================================
// 6. Crypto (crypto.randomUUID & crypto.getRandomValues)
// ============================================================================

fn install_crypto(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        CRYPTO,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "randomUUID", crypto_random_uuid, 0)?;
            define_method(agent, proto, "getRandomValues", crypto_get_random_values, 1)
        },
    )?;
    let global = agent.intrinsics.global;
    define_accessor(agent, global, "crypto", global_crypto, None)
}

fn global_crypto(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        page.modern_web.objects.get(agent, SLOT_CRYPTO)
    })
}

fn require_crypto(agent: &mut Agent, this: Value) -> JsResult<()> {
    let expected = with_page(agent, |agent, page| {
        page.modern_web.objects.get(agent, SLOT_CRYPTO)
    })?;
    if this != expected {
        return agent.type_error("expected a Crypto receiver");
    }
    Ok(())
}

/// Fill `out` with cryptographically strong OS entropy in safe Rust, seeded per call
/// via `rustic_net::crypto::SigningKey::generate()` (`ring::rand::SystemRandom`) and
/// expanded with `rustic_net::crypto::sha256` counter blocks.
fn fill_os_random_bytes(out: &mut [u8]) {
    if out.is_empty() {
        return;
    }
    let seed = if let Ok((_, pkcs8)) = rustic_net::crypto::SigningKey::generate() {
        rustic_net::crypto::sha256(&pkcs8)
    } else {
        let rs = std::collections::hash_map::RandomState::new();
        let mut fallback = [0u8; 32];
        for (idx, chunk) in fallback.chunks_exact_mut(8).enumerate() {
            let mut h = rs.build_hasher();
            h.write_usize(idx);
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos()),
            );
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
        rustic_net::crypto::sha256(&fallback)
    };
    let mut block_input = [0u8; 40];
    block_input[..32].copy_from_slice(&seed);
    let mut counter: u64 = 0;
    for chunk in out.chunks_mut(32) {
        block_input[32..40].copy_from_slice(&counter.to_le_bytes());
        let digest = rustic_net::crypto::sha256(&block_input);
        chunk.copy_from_slice(&digest[..chunk.len()]);
        counter = counter.wrapping_add(1);
    }
}

fn crypto_random_uuid(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_crypto(agent, this)?;
    let mut bytes = [0u8; 16];
    fill_os_random_bytes(&mut bytes);
    // RFC 4122 §4.4 version 4 and variant 10xx.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = rustic_net::crypto::hex(&bytes);
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    );
    agent.string(&uuid)
}

fn crypto_get_random_values(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_crypto(agent, this)?;
    let array = required_arg(agent, args, 0)?;
    let Some(view) = agent.web_view(array) else {
        return agent.type_error("getRandomValues requires an integer TypedArray");
    };
    // Integer TypedArray kinds in rustic-js WebViewKind::Typed:
    // 0=Int8, 1=Uint8, 2=Uint8Clamped, 3=Int16, 4=Uint16, 5=Int32, 6=Uint32,
    // 10=BigInt64, 11=BigUint64.
    // Float16(7), Float32(8), Float64(9) and DataView throw TypeMismatchError.
    let is_integer_typed = matches!(view.kind, WebViewKind::Typed(0..=6 | 10..=11));
    if !is_integer_typed {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "TypeMismatchError",
            "getRandomValues only accepts integer TypedArray views",
        )?));
    }
    if view.byte_length > MAX_RANDOM_VALUE_BYTES {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "QuotaExceededError",
            "getRandomValues byteLength exceeds 65536 bytes",
        )?));
    }
    if view.byte_length > 0 {
        let mut bytes = vec![0u8; view.byte_length];
        fill_os_random_bytes(&mut bytes);
        let u8_view = agent.new_web_view(
            WebViewKind::Typed(1),
            view.buffer,
            view.byte_offset,
            view.byte_length,
        )?;
        agent.write_web_uint8_array(u8_view, &bytes)?;
    }
    Ok(array)
}

// ============================================================================
// 7. W3C Storage Access API (`web.login`)
// ============================================================================

fn resolved_promise(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    agent.resolve_host_promise(promise, value)?;
    Ok(Value::object(promise))
}

fn rejected_promise(agent: &mut Agent, reason: Value) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    agent.reject_host_promise(promise, reason);
    Ok(Value::object(promise))
}

fn install_storage_access_api(agent: &mut Agent) -> JsResult<()> {
    let doc_proto = prototype(agent, "Document")?;
    define_method(
        agent,
        doc_proto,
        "hasStorageAccess",
        document_has_storage_access,
        0,
    )?;
    define_method(
        agent,
        doc_proto,
        "requestStorageAccess",
        document_request_storage_access,
        0,
    )?;
    define_method(
        agent,
        doc_proto,
        "requestStorageAccessFor",
        document_request_storage_access_for,
        1,
    )?;
    Ok(())
}

/// `Document.prototype.hasStorageAccess()` (W3C Storage Access API §3.2).
fn document_has_storage_access(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let has_access = with_page(agent, |_, page| {
        let url = page.modern_web.current_url();
        let trustworthy = matches!(url.scheme(), "https" | "http");
        Ok(trustworthy
            && (page.modern_web.storage_access_granted.get() || !url.origin().is_opaque()))
    })?;
    resolved_promise(agent, Value::boolean(has_access))
}

/// `Document.prototype.requestStorageAccess()` (W3C Storage Access API §3.3).
fn document_request_storage_access(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (already_granted, is_secure) = with_page(agent, |_, page| {
        let url = page.modern_web.current_url();
        let secure = url.scheme() == "https"
            || url
                .host()
                .is_some_and(|h| matches!(h.serialize().as_str(), "localhost" | "127.0.0.1"));
        Ok((page.modern_web.storage_access_granted.get(), secure))
    })?;
    if !is_secure {
        let err = dom_exception::new(
            agent,
            "NotAllowedError",
            "requestStorageAccess requires a secure context",
        )?;
        return rejected_promise(agent, err);
    }
    if !already_granted && !super::activation::has_transient(agent) {
        let err = dom_exception::new(
            agent,
            "NotAllowedError",
            "requestStorageAccess requires transient user activation",
        )?;
        return rejected_promise(agent, err);
    }
    with_page(agent, |_, page| {
        page.modern_web.storage_access_granted.set(true);
        Ok(())
    })?;
    resolved_promise(agent, Value::UNDEFINED)
}

/// `Document.prototype.requestStorageAccessFor(requestedOrigin)` (rSAFor).
fn document_request_storage_access_for(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let raw_arg = required_arg(agent, args, 0)?;
    let sid = coerce_string(agent, raw_arg)?;
    let requested = agent.heap.string(sid).to_text();
    let Ok(parsed) = Url::parse(&requested, None) else {
        let err = agent.throw(ErrorKind::TypeError, "invalid requestedOrigin URL");
        let reason = match err {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, reason);
    };
    if parsed.scheme() != "https" {
        let err = dom_exception::new(
            agent,
            "NotAllowedError",
            "requestStorageAccessFor requires an https origin",
        )?;
        return rejected_promise(agent, err);
    }
    if !super::activation::has_transient(agent) {
        let err = dom_exception::new(
            agent,
            "NotAllowedError",
            "requestStorageAccessFor requires transient user activation",
        )?;
        return rejected_promise(agent, err);
    }
    with_page(agent, |_, page| {
        let mut origins = page.modern_web.storage_access_origins.borrow_mut();
        if origins.len() < 128 {
            origins.insert(parsed.origin().serialize());
        }
        Ok(())
    })?;
    resolved_promise(agent, Value::UNDEFINED)
}
