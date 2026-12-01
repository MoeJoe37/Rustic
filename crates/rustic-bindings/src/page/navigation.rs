//! Navigation API (HTML §7.2.7): `window.navigation`, `Navigation`,
//! `NavigationHistoryEntry`, `NavigateEvent`, `NavigationDestination`,
//! `NavigationTransition`, and `NavigationCurrentEntryChangeEvent`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustic_js::runtime::{
    Abrupt, Agent, JsResult, ObjectId, PropertyDescriptor, Serialized, Value,
};
use rustic_url::Url;

use super::events::{self, define_method, with_root};
use super::structured_clone;
use super::{illegal_constructor, install_interface, prototype, required_arg, with_page};
use crate::dom_exception;
use crate::webidl::{coerce_string, to_usv_string};

const NAVIGATION: &str = "Navigation";
const HISTORY_ENTRY: &str = "NavigationHistoryEntry";
const DESTINATION: &str = "NavigationDestination";
const NAVIGATE_EVENT: &str = "NavigateEvent";
const TRANSITION: &str = "NavigationTransition";
const CURRENT_ENTRY_CHANGE_EVENT: &str = "NavigationCurrentEntryChangeEvent";

const MAX_NAV_ENTRIES: usize = 1024;

#[derive(Clone)]
struct EntryData {
    key: String,
    id: String,
    url: String,
    state: Option<Serialized>,
    same_document: bool,
}

impl std::fmt::Debug for EntryData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EntryData")
            .field("key", &self.key)
            .field("id", &self.id)
            .field("url", &self.url)
            .field("same_document", &self.same_document)
            .finish_non_exhaustive()
    }
}

/// Page-level Navigation API state.
#[derive(Debug)]
pub(super) struct NavigationState {
    object: Value,
    entries: RefCell<Vec<EntryData>>,
    current_index: Cell<usize>,
    next_seq: Cell<u64>,
    transition: Cell<Value>,
}

impl NavigationState {
    pub(super) fn new(agent: &mut Agent, initial_url: &str) -> JsResult<Self> {
        let proto = prototype(agent, NAVIGATION)?;
        let obj = agent.new_traced_host_state(NAVIGATION, proto, (), 0, None)?;
        let object = Value::object(obj);
        agent.root(object)?;
        let url = if initial_url.is_empty() {
            "about:blank".to_owned()
        } else {
            initial_url.to_owned()
        };
        let initial = EntryData {
            key: "nav-key-1".to_owned(),
            id: "nav-id-1".to_owned(),
            url,
            state: None,
            same_document: true,
        };
        Ok(Self {
            object,
            entries: RefCell::new(vec![initial]),
            current_index: Cell::new(0),
            next_seq: Cell::new(2),
            transition: Cell::new(Value::NULL),
        })
    }

    pub(super) fn object(&self) -> Value {
        self.object
    }

    fn alloc_key_and_id(&self) -> (String, String) {
        let n = self.next_seq.get();
        self.next_seq.set(n.saturating_add(1));
        (format!("nav-key-{n}"), format!("nav-id-{n}"))
    }

    fn alloc_id(&self) -> String {
        let n = self.next_seq.get();
        self.next_seq.set(n.saturating_add(1));
        format!("nav-id-{n}")
    }
}

struct HistoryEntryObject {
    key: String,
    id: String,
    url: String,
    index: i64,
    same_document: bool,
    state: Option<Serialized>,
}

struct DestinationObject {
    key: String,
    id: String,
    url: String,
    index: i64,
    same_document: bool,
    state: Option<Serialized>,
}

struct TransitionObject {
    navigation_type: String,
    from: Value,
    finished: Value,
}

fn trace_transition(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(t) = state.downcast_ref::<TransitionObject>() {
        visit(t.from);
        visit(t.finished);
    }
}

struct NavigateEventExtra {
    navigation_type: String,
    destination: Value,
    can_intercept: bool,
    user_initiated: bool,
    hash_change: bool,
    signal: Value,
    form_data: Value,
    download_request: Value,
    info: Value,
    has_ua_visual_transition: bool,
    intercepted: Cell<bool>,
    handlers: RefCell<Vec<Value>>,
    scrolled: Cell<bool>,
}

fn trace_navigate_event_extra(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(ex) = state.downcast_ref::<NavigateEventExtra>() {
        visit(ex.destination);
        visit(ex.signal);
        visit(ex.form_data);
        visit(ex.download_request);
        visit(ex.info);
        for &h in ex.handlers.borrow().iter() {
            visit(h);
        }
    }
}

struct CurrentEntryChangeExtra {
    navigation_type: Value,
    from: Value,
}

fn trace_change_extra(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(ex) = state.downcast_ref::<CurrentEntryChangeExtra>() {
        visit(ex.navigation_type);
        visit(ex.from);
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    // NavigationHistoryEntry
    install_interface(
        agent,
        HISTORY_ENTRY,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("url", "get url", entry_url),
            ("key", "get key", entry_key),
            ("id", "get id", entry_id),
            ("index", "get index", entry_index),
            ("sameDocument", "get sameDocument", entry_same_document),
        ],
        |agent, proto| {
            define_method(agent, proto, "getState", entry_get_state, 0)?;
            events::install_named_handlers(agent, proto, &["dispose"])
        },
    )?;

    // NavigationDestination
    install_interface(
        agent,
        DESTINATION,
        None,
        illegal_constructor,
        0,
        &[
            ("url", "get url", dest_url),
            ("key", "get key", dest_key),
            ("id", "get id", dest_id),
            ("index", "get index", dest_index),
            ("sameDocument", "get sameDocument", dest_same_document),
        ],
        |agent, proto| define_method(agent, proto, "getState", dest_get_state, 0),
    )?;

    // NavigationTransition
    install_interface(
        agent,
        TRANSITION,
        None,
        illegal_constructor,
        0,
        &[
            ("navigationType", "get navigationType", transition_type),
            ("from", "get from", transition_from),
            ("finished", "get finished", transition_finished),
        ],
        |_, _| Ok(()),
    )?;

    // NavigateEvent
    install_interface(
        agent,
        NAVIGATE_EVENT,
        Some("Event"),
        construct_navigate_event,
        2,
        &[
            ("navigationType", "get navigationType", nav_ev_type),
            ("destination", "get destination", nav_ev_destination),
            ("canIntercept", "get canIntercept", nav_ev_can_intercept),
            ("userInitiated", "get userInitiated", nav_ev_user_initiated),
            ("hashChange", "get hashChange", nav_ev_hash_change),
            ("signal", "get signal", nav_ev_signal),
            ("formData", "get formData", nav_ev_form_data),
            (
                "downloadRequest",
                "get downloadRequest",
                nav_ev_download_request,
            ),
            ("info", "get info", nav_ev_info),
            (
                "hasUAVisualTransition",
                "get hasUAVisualTransition",
                nav_ev_has_ua_visual_transition,
            ),
        ],
        |agent, proto| {
            define_method(agent, proto, "intercept", nav_ev_intercept, 0)?;
            define_method(agent, proto, "scroll", nav_ev_scroll, 0)
        },
    )?;

    // NavigationCurrentEntryChangeEvent
    install_interface(
        agent,
        CURRENT_ENTRY_CHANGE_EVENT,
        Some("Event"),
        construct_current_entry_change_event,
        2,
        &[
            ("navigationType", "get navigationType", change_ev_type),
            ("from", "get from", change_ev_from),
        ],
        |_, _| Ok(()),
    )?;

    // Navigation
    install_interface(
        agent,
        NAVIGATION,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("currentEntry", "get currentEntry", nav_current_entry),
            ("transition", "get transition", nav_transition),
            ("canGoBack", "get canGoBack", nav_can_go_back),
            ("canGoForward", "get canGoForward", nav_can_go_forward),
        ],
        |agent, proto| {
            define_method(agent, proto, "entries", nav_entries, 0)?;
            define_method(
                agent,
                proto,
                "updateCurrentEntry",
                nav_update_current_entry,
                1,
            )?;
            define_method(agent, proto, "navigate", nav_navigate, 1)?;
            define_method(agent, proto, "reload", nav_reload, 0)?;
            define_method(agent, proto, "traverseTo", nav_traverse_to, 1)?;
            define_method(agent, proto, "back", nav_back, 0)?;
            define_method(agent, proto, "forward", nav_forward, 0)?;
            events::install_named_handlers(
                agent,
                proto,
                &[
                    "navigate",
                    "navigatesuccess",
                    "navigateerror",
                    "currententrychange",
                ],
            )
        },
    )?;

    // window.navigation getter on Window
    let window = prototype(agent, "Window")?;
    let get = Value::object(agent.new_native_function(window_navigation, "get navigation", 0)?);
    let key = agent.heap.key("navigation")?;
    agent.define_property_or_throw(
        window,
        key,
        PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
    )
}

fn window_navigation(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| Ok(page.navigation.object))
}

// ---- Helpers ---------------------------------------------------------------

fn make_history_entry(agent: &mut Agent, data: &EntryData, index: usize) -> JsResult<Value> {
    let proto = prototype(agent, HISTORY_ENTRY)?;
    let obj = agent.new_traced_host_state(
        HISTORY_ENTRY,
        proto,
        HistoryEntryObject {
            key: data.key.clone(),
            id: data.id.clone(),
            url: data.url.clone(),
            index: index as i64,
            same_document: data.same_document,
            state: data.state.clone(),
        },
        0,
        None,
    )?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        events::register_target(agent, val)?;
        Ok(val)
    })
}

fn make_destination(
    agent: &mut Agent,
    key: String,
    id: String,
    url: String,
    index: i64,
    same_document: bool,
    state: Option<Serialized>,
) -> JsResult<Value> {
    let proto = prototype(agent, DESTINATION)?;
    let obj = agent.new_traced_host_state(
        DESTINATION,
        proto,
        DestinationObject {
            key,
            id,
            url,
            index,
            same_document,
            state,
        },
        0,
        None,
    )?;
    Ok(Value::object(obj))
}

fn deserialize_state(agent: &mut Agent, state: &Option<Serialized>) -> JsResult<Value> {
    let Some(serialized) = state else {
        return Ok(Value::UNDEFINED);
    };
    let (val, _) = structured_clone::deserialize_with_transfer(agent, serialized, Vec::new())?;
    Ok(val)
}

fn serialize_state(agent: &mut Agent, value: Value) -> JsResult<Option<Serialized>> {
    if value == Value::UNDEFINED {
        return Ok(None);
    }
    let s = structured_clone::serialize_with_transfer(agent, value, &[])?;
    Ok(Some(s.value))
}

fn make_result_object(agent: &mut Agent, committed: Value, finished: Value) -> JsResult<Value> {
    let obj = agent.new_object()?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        let k1 = agent.heap.key("committed")?;
        agent.set(obj, k1, committed, true)?;
        let k2 = agent.heap.key("finished")?;
        agent.set(obj, k2, finished, true)?;
        Ok(val)
    })
}

fn rejected_nav_result(agent: &mut Agent, err: Value) -> JsResult<Value> {
    let p1 = Value::object(agent.promise_rejected_with(err)?);
    let p2 = Value::object(agent.promise_rejected_with(err)?);
    with_root(agent, p1, |agent| {
        with_root(agent, p2, |agent| make_result_object(agent, p1, p2))
    })
}

fn opt(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<Value> {
    match obj {
        Some(o) => {
            let k = agent.heap.key(name)?;
            agent.get(o, k)
        }
        None => Ok(Value::UNDEFINED),
    }
}

fn new_abort_signal(agent: &mut Agent) -> JsResult<(Value, Value)> {
    let ctor_key = agent.heap.key("AbortController")?;
    let global = agent.intrinsics.global;
    let ctor = agent.get(global, ctor_key)?;
    let ctrl = agent.construct(ctor, &[])?;
    with_root(agent, ctrl, |agent| {
        let sig_key = agent.heap.key("signal")?;
        let sig = agent.get(ctrl.as_object().expect("AbortController"), sig_key)?;
        Ok((ctrl, sig))
    })
}

fn resolve_nav_url(base: &str, raw: &str) -> Result<String, ()> {
    let base_url = Url::parse(base, None).ok();
    Url::parse(raw, base_url.as_ref())
        .map(|u| u.serialize())
        .map_err(|_| ())
}

fn is_hash_change(from_url: &str, to_url: &str) -> bool {
    let from_base = from_url.split('#').next().unwrap_or(from_url);
    let to_base = to_url.split('#').next().unwrap_or(to_url);
    from_url != to_url && from_base == to_base
}

// ---- NavigationHistoryEntry getters ----------------------------------------

fn this_entry(agent: &mut Agent, value: Value) -> JsResult<Rc<HistoryEntryObject>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<HistoryEntryObject>(o, HISTORY_ENTRY))
    {
        Some(e) => Ok(e),
        None => agent.type_error("expected a NavigationHistoryEntry"),
    }
}

fn entry_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = this_entry(agent, this)?;
    agent.string(&e.url)
}

fn entry_key(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = this_entry(agent, this)?;
    agent.string(&e.key)
}

fn entry_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = this_entry(agent, this)?;
    agent.string(&e.id)
}

fn entry_index(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(this_entry(agent, this)?.index as f64))
}

fn entry_same_document(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(this_entry(agent, this)?.same_document))
}

fn entry_get_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let e = this_entry(agent, this)?;
    deserialize_state(agent, &e.state)
}

// ---- NavigationDestination getters -----------------------------------------

fn this_dest(agent: &mut Agent, value: Value) -> JsResult<Rc<DestinationObject>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<DestinationObject>(o, DESTINATION))
    {
        Some(d) => Ok(d),
        None => agent.type_error("expected a NavigationDestination"),
    }
}

fn dest_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_dest(agent, this)?;
    agent.string(&d.url)
}

fn dest_key(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_dest(agent, this)?;
    agent.string(&d.key)
}

fn dest_id(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_dest(agent, this)?;
    agent.string(&d.id)
}

fn dest_index(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(this_dest(agent, this)?.index as f64))
}

fn dest_same_document(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(this_dest(agent, this)?.same_document))
}

fn dest_get_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let d = this_dest(agent, this)?;
    deserialize_state(agent, &d.state)
}

// ---- NavigationTransition getters ------------------------------------------

fn this_transition(agent: &mut Agent, value: Value) -> JsResult<Rc<TransitionObject>> {
    match value
        .as_object()
        .and_then(|o| agent.host_state::<TransitionObject>(o, TRANSITION))
    {
        Some(t) => Ok(t),
        None => agent.type_error("expected a NavigationTransition"),
    }
}

fn transition_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let t = this_transition(agent, this)?;
    agent.string(&t.navigation_type)
}

fn transition_from(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this_transition(agent, this)?.from)
}

fn transition_finished(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(this_transition(agent, this)?.finished)
}

// ---- NavigateEvent ---------------------------------------------------------

fn nav_ev_extra(agent: &mut Agent, this: Value) -> JsResult<Rc<NavigateEventExtra>> {
    let extra = events::event_extra_value(agent, this)?;
    match extra
        .as_object()
        .and_then(|o| agent.host_state::<NavigateEventExtra>(o, NAVIGATE_EVENT))
    {
        Some(ex) => Ok(ex),
        None => agent.type_error("expected a NavigateEvent"),
    }
}

fn construct_navigate_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("NavigateEvent requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    let init = required_arg(agent, args, 1)?;
    let Some(obj) = init.as_object() else {
        return agent.type_error("NavigateEventInit must be an object");
    };
    let destination = opt(agent, Some(obj), "destination")?;
    if this_dest(agent, destination).is_err() {
        return agent.type_error("NavigateEventInit.destination must be a NavigationDestination");
    }
    let signal = opt(agent, Some(obj), "signal")?;
    if !super::abort::is_signal(agent, signal) {
        return agent.type_error("NavigateEventInit.signal must be an AbortSignal");
    }
    let nav_type_v = opt(agent, Some(obj), "navigationType")?;
    let navigation_type = if nav_type_v == Value::UNDEFINED {
        "push".to_owned()
    } else {
        let s = coerce_string(agent, nav_type_v)?;
        agent.heap.string(s).to_text()
    };
    let v_can = opt(agent, Some(obj), "canIntercept")?;
    let can_intercept = agent.to_boolean(v_can);
    let v_user = opt(agent, Some(obj), "userInitiated")?;
    let user_initiated = agent.to_boolean(v_user);
    let v_hash = opt(agent, Some(obj), "hashChange")?;
    let hash_change = agent.to_boolean(v_hash);
    let form_data = opt(agent, Some(obj), "formData")?;
    let form_data = if form_data == Value::UNDEFINED {
        Value::NULL
    } else {
        form_data
    };
    let download_request = opt(agent, Some(obj), "downloadRequest")?;
    let download_request = if download_request.is_nullish() {
        Value::NULL
    } else {
        Value::string(coerce_string(agent, download_request)?)
    };
    let info = opt(agent, Some(obj), "info")?;
    let v_ua = opt(agent, Some(obj), "hasUAVisualTransition")?;
    let has_ua_visual_transition = agent.to_boolean(v_ua);
    let flags = events::init_options(agent, init)?;
    let extra_obj = agent.new_traced_host_state(
        NAVIGATE_EVENT,
        agent.intrinsics.object_prototype,
        NavigateEventExtra {
            navigation_type,
            destination,
            can_intercept,
            user_initiated,
            hash_change,
            signal,
            form_data,
            download_request,
            info,
            has_ua_visual_transition,
            intercepted: Cell::new(false),
            handlers: RefCell::default(),
            scrolled: Cell::new(false),
        },
        0,
        Some(trace_navigate_event_extra),
    )?;
    with_root(agent, event_type, |agent| {
        with_root(agent, Value::object(extra_obj), |agent| {
            let proto = agent.host_prototype_from_new_target(NAVIGATE_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::NULL,
                Value::object(extra_obj),
            )
        })
    })
}

fn nav_ev_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let s = nav_ev_extra(agent, this)?.navigation_type.clone();
    agent.string(&s)
}
fn nav_ev_destination(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(nav_ev_extra(agent, this)?.destination)
}
fn nav_ev_can_intercept(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(nav_ev_extra(agent, this)?.can_intercept))
}
fn nav_ev_user_initiated(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(nav_ev_extra(agent, this)?.user_initiated))
}
fn nav_ev_hash_change(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(nav_ev_extra(agent, this)?.hash_change))
}
fn nav_ev_signal(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(nav_ev_extra(agent, this)?.signal)
}
fn nav_ev_form_data(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(nav_ev_extra(agent, this)?.form_data)
}
fn nav_ev_download_request(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(nav_ev_extra(agent, this)?.download_request)
}
fn nav_ev_info(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(nav_ev_extra(agent, this)?.info)
}
fn nav_ev_has_ua_visual_transition(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(
        nav_ev_extra(agent, this)?.has_ua_visual_transition,
    ))
}

fn nav_ev_intercept(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let ex = nav_ev_extra(agent, this)?;
    if !ex.can_intercept {
        let err = dom_exception::new(
            agent,
            "SecurityError",
            "This navigation cannot be intercepted",
        )?;
        return Err(Abrupt::Throw(err));
    }
    let options = args.first().copied().unwrap_or(Value::UNDEFINED);
    if let Some(obj) = options.as_object() {
        let handler = opt(agent, Some(obj), "handler")?;
        if handler != Value::UNDEFINED {
            if !agent.is_callable(handler) {
                return agent.type_error("intercept handler must be a function");
            }
            ex.handlers.borrow_mut().push(handler);
        }
    } else if !options.is_nullish() {
        return agent.type_error("intercept options must be an object");
    }
    ex.intercepted.set(true);
    Ok(Value::UNDEFINED)
}

fn nav_ev_scroll(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let ex = nav_ev_extra(agent, this)?;
    if !ex.intercepted.get() {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "scroll() may only be called on an intercepted NavigateEvent",
        )?;
        return Err(Abrupt::Throw(err));
    }
    ex.scrolled.set(true);
    Ok(Value::UNDEFINED)
}

// ---- NavigationCurrentEntryChangeEvent -------------------------------------

fn construct_current_entry_change_event(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("NavigationCurrentEntryChangeEvent requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(coerce_string(agent, event_type)?);
    let init = required_arg(agent, args, 1)?;
    let Some(obj) = init.as_object() else {
        return agent.type_error("NavigationCurrentEntryChangeEventInit must be an object");
    };
    let from = opt(agent, Some(obj), "from")?;
    if this_entry(agent, from).is_err() {
        return agent.type_error("from must be a NavigationHistoryEntry");
    }
    let nav_type_v = opt(agent, Some(obj), "navigationType")?;
    let navigation_type = if nav_type_v.is_nullish() {
        Value::NULL
    } else {
        Value::string(coerce_string(agent, nav_type_v)?)
    };
    let flags = events::init_options(agent, init)?;
    let extra_obj = agent.new_traced_host_state(
        CURRENT_ENTRY_CHANGE_EVENT,
        agent.intrinsics.object_prototype,
        CurrentEntryChangeExtra {
            navigation_type,
            from,
        },
        0,
        Some(trace_change_extra),
    )?;
    with_root(agent, event_type, |agent| {
        with_root(agent, Value::object(extra_obj), |agent| {
            let proto =
                agent.host_prototype_from_new_target(CURRENT_ENTRY_CHANGE_EVENT, new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::NULL,
                Value::object(extra_obj),
            )
        })
    })
}

fn change_ev_extra(agent: &mut Agent, this: Value) -> JsResult<Rc<CurrentEntryChangeExtra>> {
    let extra = events::event_extra_value(agent, this)?;
    match extra
        .as_object()
        .and_then(|o| agent.host_state::<CurrentEntryChangeExtra>(o, CURRENT_ENTRY_CHANGE_EVENT))
    {
        Some(ex) => Ok(ex),
        None => agent.type_error("expected a NavigationCurrentEntryChangeEvent"),
    }
}

fn change_ev_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(change_ev_extra(agent, this)?.navigation_type)
}

fn change_ev_from(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(change_ev_extra(agent, this)?.from)
}

// ---- Navigation methods & properties ---------------------------------------

fn nav_entries(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let snapshot: Vec<EntryData> = with_page(agent, |_, page| {
        Ok(page.navigation.entries.borrow().clone())
    })?;
    let mut vals = Vec::with_capacity(snapshot.len());
    for (i, entry) in snapshot.iter().enumerate() {
        vals.push(make_history_entry(agent, entry, i)?);
    }
    let arr = agent.create_array_from_list(&vals)?;
    Ok(Value::object(arr))
}

fn nav_current_entry(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let current = with_page(agent, |_, page| {
        let idx = page.navigation.current_index.get();
        Ok(page
            .navigation
            .entries
            .borrow()
            .get(idx)
            .cloned()
            .map(|e| (idx, e)))
    })?;
    match current {
        Some((idx, entry)) => make_history_entry(agent, &entry, idx),
        None => Ok(Value::NULL),
    }
}

fn nav_transition(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| Ok(page.navigation.transition.get()))
}

fn nav_can_go_back(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let can = with_page(agent, |_, page| Ok(page.navigation.current_index.get() > 0))?;
    Ok(Value::boolean(can))
}

fn nav_can_go_forward(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let can = with_page(agent, |_, page| {
        let len = page.navigation.entries.borrow().len();
        Ok(page.navigation.current_index.get().saturating_add(1) < len)
    })?;
    Ok(Value::boolean(can))
}

fn fire_current_entry_change(
    agent: &mut Agent,
    nav_type: Option<&str>,
    from: Value,
) -> JsResult<()> {
    let nav_obj = with_page(agent, |_, page| Ok(page.navigation.object))?;
    let navigation_type = match nav_type {
        Some(t) => agent.string(t)?,
        None => Value::NULL,
    };
    let extra_obj = agent.new_traced_host_state(
        CURRENT_ENTRY_CHANGE_EVENT,
        agent.intrinsics.object_prototype,
        CurrentEntryChangeExtra {
            navigation_type,
            from,
        },
        0,
        Some(trace_change_extra),
    )?;
    with_root(agent, Value::object(extra_obj), |agent| {
        let ev = events::trusted_event_with_extra(
            agent,
            CURRENT_ENTRY_CHANGE_EVENT,
            "currententrychange",
            0,
            Value::NULL,
            Value::object(extra_obj),
        )?;
        let _ = events::fire_at_object(agent, nav_obj, ev)?;
        Ok(())
    })
}

fn nav_update_current_entry(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let options = required_arg(agent, args, 0)?;
    let Some(obj) = options.as_object() else {
        return agent.type_error("updateCurrentEntry options must be an object");
    };
    let state_val = opt(agent, Some(obj), "state")?;
    let serialized = serialize_state(agent, state_val)?;
    let from = nav_current_entry(agent, Value::UNDEFINED, &[])?;
    with_page(agent, |_, page| {
        let idx = page.navigation.current_index.get();
        if let Some(entry) = page.navigation.entries.borrow_mut().get_mut(idx) {
            entry.state = serialized;
        }
        Ok(())
    })?;
    fire_current_entry_change(agent, None, from)?;
    Ok(Value::UNDEFINED)
}

enum NavTarget {
    PushOrReplace {
        url: String,
        replace: bool,
        state: Option<Serialized>,
    },
    Reload {
        state: Option<Serialized>,
    },
    Traverse {
        target_index: usize,
    },
}

fn perform_navigation(
    agent: &mut Agent,
    nav_type: &str,
    target: NavTarget,
    info: Value,
) -> JsResult<Value> {
    let (nav_obj, from_entry_data, from_index) = with_page(agent, |_, page| {
        let idx = page.navigation.current_index.get();
        let entry = page.navigation.entries.borrow()[idx].clone();
        Ok((page.navigation.object, entry, idx))
    })?;
    let from_js = make_history_entry(agent, &from_entry_data, from_index)?;

    let (dest_key, dest_id, dest_url, dest_index, dest_state) = match &target {
        NavTarget::PushOrReplace {
            url,
            replace,
            state,
        } => {
            let (k, id) = with_page(agent, |_, page| {
                if *replace {
                    Ok((from_entry_data.key.clone(), page.navigation.alloc_id()))
                } else {
                    Ok(page.navigation.alloc_key_and_id())
                }
            })?;
            let idx = if *replace {
                from_index as i64
            } else {
                (from_index + 1) as i64
            };
            (k, id, url.clone(), idx, state.clone())
        }
        NavTarget::Reload { state } => {
            let id = with_page(agent, |_, page| Ok(page.navigation.alloc_id()))?;
            let st = state.clone().or_else(|| from_entry_data.state.clone());
            (
                from_entry_data.key.clone(),
                id,
                from_entry_data.url.clone(),
                from_index as i64,
                st,
            )
        }
        NavTarget::Traverse { target_index } => {
            let entry = with_page(agent, |_, page| {
                Ok(page.navigation.entries.borrow()[*target_index].clone())
            })?;
            (
                entry.key,
                entry.id,
                entry.url,
                *target_index as i64,
                entry.state,
            )
        }
    };

    let hash_change = is_hash_change(&from_entry_data.url, &dest_url);
    let destination = make_destination(
        agent,
        dest_key.clone(),
        dest_id.clone(),
        dest_url.clone(),
        dest_index,
        true,
        dest_state.clone(),
    )?;
    let (_abort_ctrl, signal) = new_abort_signal(agent)?;

    let extra_obj = agent.new_traced_host_state(
        NAVIGATE_EVENT,
        agent.intrinsics.object_prototype,
        NavigateEventExtra {
            navigation_type: nav_type.to_owned(),
            destination,
            can_intercept: true,
            user_initiated: false,
            hash_change,
            signal,
            form_data: Value::NULL,
            download_request: Value::NULL,
            info,
            has_ua_visual_transition: false,
            intercepted: Cell::new(false),
            handlers: RefCell::default(),
            scrolled: Cell::new(false),
        },
        0,
        Some(trace_navigate_event_extra),
    )?;
    let extra_val = Value::object(extra_obj);

    with_root(agent, from_js, |agent| {
        with_root(agent, extra_val, |agent| {
            let ev = events::trusted_event_with_extra(
                agent,
                NAVIGATE_EVENT,
                "navigate",
                events::CANCELABLE_FLAG,
                Value::NULL,
                extra_val,
            )?;
            let not_canceled = events::fire_at_object(agent, nav_obj, ev)?;
            if !not_canceled {
                let err = dom_exception::new(
                    agent,
                    "AbortError",
                    "Navigation was aborted by preventDefault()",
                )?;
                return rejected_nav_result(agent, err);
            }

            // Commit the new history state
            let committed_idx = with_page(agent, |_, page| {
                let mut entries = page.navigation.entries.borrow_mut();
                let new_idx = match target {
                    NavTarget::PushOrReplace {
                        url,
                        replace,
                        state,
                    } => {
                        if replace {
                            let idx = page.navigation.current_index.get();
                            entries[idx] = EntryData {
                                key: dest_key,
                                id: dest_id,
                                url,
                                state,
                                same_document: true,
                            };
                            idx
                        } else {
                            let idx = page.navigation.current_index.get();
                            entries.truncate(idx.saturating_add(1));
                            if entries.len() >= MAX_NAV_ENTRIES {
                                entries.remove(0);
                            }
                            entries.push(EntryData {
                                key: dest_key,
                                id: dest_id,
                                url,
                                state,
                                same_document: true,
                            });
                            let next = entries.len().saturating_sub(1);
                            page.navigation.current_index.set(next);
                            next
                        }
                    }
                    NavTarget::Reload { state } => {
                        let idx = page.navigation.current_index.get();
                        let st = state.or_else(|| entries[idx].state.clone());
                        entries[idx].id = dest_id;
                        entries[idx].state = st;
                        idx
                    }
                    NavTarget::Traverse { target_index } => {
                        page.navigation.current_index.set(target_index);
                        target_index
                    }
                };
                Ok(new_idx)
            })?;

            let committed_data = with_page(agent, |_, page| {
                Ok(page.navigation.entries.borrow()[committed_idx].clone())
            })?;
            let committed_entry = make_history_entry(agent, &committed_data, committed_idx)?;
            fire_current_entry_change(agent, Some(nav_type), from_js)?;

            let handlers: Vec<Value> = agent
                .host_state::<NavigateEventExtra>(extra_obj, NAVIGATE_EVENT)
                .map(|ex| ex.handlers.borrow().clone())
                .unwrap_or_default();

            let committed_promise = Value::object(agent.promise_resolved_with(committed_entry)?);
            let finished_promise = Value::object(agent.new_host_promise()?);

            let trans_proto = prototype(agent, TRANSITION)?;
            let trans_obj = agent.new_traced_host_state(
                TRANSITION,
                trans_proto,
                TransitionObject {
                    navigation_type: nav_type.to_owned(),
                    from: from_js,
                    finished: finished_promise,
                },
                0,
                Some(trace_transition),
            )?;
            with_page(agent, |_, page| {
                page.navigation.transition.set(Value::object(trans_obj));
                Ok(())
            })?;

            // Run any intercept() handlers sequentially; resolve or reject finished.
            let mut failed: Option<Value> = None;
            let mut pending_promises: Vec<Value> = Vec::new();
            for handler in handlers {
                match agent.call(handler, Value::UNDEFINED, &[]) {
                    Ok(v) => {
                        let p = Value::object(agent.promise_from_value(v)?);
                        pending_promises.push(p);
                    }
                    Err(Abrupt::Throw(err)) => {
                        failed = Some(err);
                        break;
                    }
                    Err(other) => return Err(other),
                }
            }

            if let Some(err) = failed {
                with_page(agent, |_, page| {
                    page.navigation.transition.set(Value::NULL);
                    Ok(())
                })?;
                if let Some(p_obj) = finished_promise.as_object() {
                    agent.reject_host_promise(p_obj, err);
                }
                let _ = events::fire_plain_at_object(agent, nav_obj, "navigateerror", 0)?;
            } else if pending_promises.is_empty() {
                with_page(agent, |_, page| {
                    page.navigation.transition.set(Value::NULL);
                    Ok(())
                })?;
                if let Some(p_obj) = finished_promise.as_object() {
                    agent.resolve_host_promise(p_obj, committed_entry)?;
                }
                let _ = events::fire_plain_at_object(agent, nav_obj, "navigatesuccess", 0)?;
            } else {
                // Use Promise.all on handler promises
                let arr = Value::object(agent.create_array_from_list(&pending_promises)?);
                let promise_key = agent.heap.key("Promise")?;
                let p_ctor = agent.get(agent.intrinsics.global, promise_key)?;
                let all_key = agent.heap.key("all")?;
                let all_fn = agent.get(p_ctor.as_object().expect("Promise"), all_key)?;
                let all_p = agent.call(all_fn, p_ctor, &[arr])?;
                let on_ok = Value::object(agent.new_host_closure(
                    nav_finish_ok,
                    "",
                    1,
                    &[finished_promise, committed_entry, nav_obj],
                )?);
                let on_err = Value::object(agent.new_host_closure(
                    nav_finish_err,
                    "",
                    1,
                    &[finished_promise, nav_obj],
                )?);
                if let Some(all_obj) = all_p.as_object() {
                    agent.upon_host_promise(all_obj, on_ok, on_err)?;
                }
            }

            make_result_object(agent, committed_promise, finished_promise)
        })
    })
}

fn nav_finish_ok(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let finished = agent.host_capture(0);
    let entry = agent.host_capture(1);
    let nav_obj = agent.host_capture(2);
    with_page(agent, |_, page| {
        page.navigation.transition.set(Value::NULL);
        Ok(())
    })?;
    if let Some(p_obj) = finished.as_object() {
        agent.resolve_host_promise(p_obj, entry)?;
    }
    let _ = events::fire_plain_at_object(agent, nav_obj, "navigatesuccess", 0)?;
    Ok(Value::UNDEFINED)
}

fn nav_finish_err(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let finished = agent.host_capture(0);
    let nav_obj = agent.host_capture(1);
    let reason = args.first().copied().unwrap_or(Value::UNDEFINED);
    with_page(agent, |_, page| {
        page.navigation.transition.set(Value::NULL);
        Ok(())
    })?;
    if let Some(p_obj) = finished.as_object() {
        agent.reject_host_promise(p_obj, reason);
    }
    let _ = events::fire_plain_at_object(agent, nav_obj, "navigateerror", 0)?;
    Ok(Value::UNDEFINED)
}

fn nav_navigate(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let raw_url = required_arg(agent, args, 0)?;
    let url_str = to_usv_string(agent, raw_url)?;
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let opt_obj = options.as_object();
    let history_val = opt(agent, opt_obj, "history")?;
    let history = if history_val == Value::UNDEFINED {
        "auto".to_owned()
    } else {
        let s = coerce_string(agent, history_val)?;
        agent.heap.string(s).to_text()
    };
    let replace = match history.as_str() {
        "auto" | "push" => false,
        "replace" => true,
        _ => return agent.type_error("history option must be 'auto', 'push', or 'replace'"),
    };
    let info = opt(agent, opt_obj, "info")?;
    let state_val = opt(agent, opt_obj, "state")?;
    let state = match serialize_state(agent, state_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(err)) => return rejected_nav_result(agent, err),
        Err(other) => return Err(other),
    };
    let base_url = with_page(agent, |_, page| {
        let idx = page.navigation.current_index.get();
        Ok(page.navigation.entries.borrow()[idx].url.clone())
    })?;
    let resolved = match resolve_nav_url(&base_url, &url_str) {
        Ok(u) => u,
        Err(()) => {
            let err = dom_exception::new(agent, "SyntaxError", "Invalid navigation URL")?;
            return rejected_nav_result(agent, err);
        }
    };
    let nav_type = if replace { "replace" } else { "push" };
    perform_navigation(
        agent,
        nav_type,
        NavTarget::PushOrReplace {
            url: resolved,
            replace,
            state,
        },
        info,
    )
}

fn nav_reload(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let options = args.first().copied().unwrap_or(Value::UNDEFINED);
    let opt_obj = options.as_object();
    let info = opt(agent, opt_obj, "info")?;
    let state_val = opt(agent, opt_obj, "state")?;
    let state = match serialize_state(agent, state_val) {
        Ok(s) => s,
        Err(Abrupt::Throw(err)) => return rejected_nav_result(agent, err),
        Err(other) => return Err(other),
    };
    perform_navigation(agent, "reload", NavTarget::Reload { state }, info)
}

fn nav_traverse_to(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let key_val = required_arg(agent, args, 0)?;
    let key_s = coerce_string(agent, key_val)?;
    let key = agent.heap.string(key_s).to_text();
    let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let info = opt(agent, options.as_object(), "info")?;
    let found = with_page(agent, |_, page| {
        Ok(page
            .navigation
            .entries
            .borrow()
            .iter()
            .position(|e| e.key == key))
    })?;
    let Some(target_index) = found else {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "No NavigationHistoryEntry found for the given key",
        )?;
        return rejected_nav_result(agent, err);
    };
    perform_navigation(
        agent,
        "traverse",
        NavTarget::Traverse { target_index },
        info,
    )
}

fn nav_back(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let options = args.first().copied().unwrap_or(Value::UNDEFINED);
    let info = opt(agent, options.as_object(), "info")?;
    let current = with_page(agent, |_, page| Ok(page.navigation.current_index.get()))?;
    if current == 0 {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot go back from the first navigation entry",
        )?;
        return rejected_nav_result(agent, err);
    }
    perform_navigation(
        agent,
        "traverse",
        NavTarget::Traverse {
            target_index: current - 1,
        },
        info,
    )
}

fn nav_forward(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let options = args.first().copied().unwrap_or(Value::UNDEFINED);
    let info = opt(agent, options.as_object(), "info")?;
    let (current, len) = with_page(agent, |_, page| {
        Ok((
            page.navigation.current_index.get(),
            page.navigation.entries.borrow().len(),
        ))
    })?;
    if current.saturating_add(1) >= len {
        let err = dom_exception::new(
            agent,
            "InvalidStateError",
            "Cannot go forward from the last navigation entry",
        )?;
        return rejected_nav_result(agent, err);
    }
    perform_navigation(
        agent,
        "traverse",
        NavTarget::Traverse {
            target_index: current + 1,
        },
        info,
    )
}
