//! `window.matchMedia()` and `MediaQueryList` (CSSOM View §4.2).
//!
//! A list's query is parsed once with the CSS media query parser and
//! evaluated against [`super::PageTree::media_environment`]. The host calls
//! [`super::evaluate_media_queries`] at each rendering opportunity ("evaluate
//! media queries and report changes"), which fires `change` at every list
//! whose result changed since it was created or last reported.
//!
//! Lists are tracked through `WeakRef`s, so an unreferenced list is
//! collected. A list with a `change` listener or `onchange` handler is also
//! held strongly until its listeners are gone, so the common
//! `matchMedia(q).addEventListener("change", f)` keeps working without a
//! script reference, as in Blink and Gecko.

use std::cell::Cell;
use std::rc::Rc;

use rustic_css::{CssLimits, CssParser, MediaEnvironment};
use rustic_js::runtime::{Abrupt, Agent, JsResult, Value};

use super::events::{self, PrivateArray, define_method, with_root};
use super::{illegal_constructor, install_interface, prototype, required_arg, with_page};
use crate::webidl::coerce_string;

const LIST: &str = "MediaQueryList";
/// Lists held for change events at once; older weak entries are dropped
/// when they die, so the bound only matters for pages that keep every
/// list alive.
const MAX_TRACKED: u32 = 4096;

struct ListState {
    /// The serialized query list.
    media: String,
    query: rustic_css::MediaQueryList,
    /// The result last reported to script.
    matches: Cell<bool>,
}

/// The page's lists: `[weak refs array, strongly held array]`.
#[derive(Debug)]
pub(super) struct MediaQueries {
    storage: PrivateArray,
}

impl MediaQueries {
    pub(super) fn new(agent: &mut Agent) -> JsResult<Self> {
        let weak = PrivateArray::new(agent, &[])?;
        let strong = PrivateArray::new(agent, &[])?;
        let storage = PrivateArray::new(agent, &[weak.value(), strong.value()])?;
        agent.root(storage.value())?;
        Ok(Self { storage })
    }

    fn lists(&self, agent: &mut Agent) -> JsResult<(PrivateArray, PrivateArray)> {
        let weak = PrivateArray::from_value(self.storage.get(agent, 0)?).expect("weak lists");
        let strong = PrivateArray::from_value(self.storage.get(agent, 1)?).expect("held lists");
        Ok((weak, strong))
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        LIST,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("media", "get media", media),
            ("matches", "get matches", matches),
        ],
        |agent, proto| {
            define_method(agent, proto, "addListener", add_listener, 1)?;
            define_method(agent, proto, "removeListener", remove_listener, 1)?;
            events::install_named_handlers(agent, proto, &["change"])
        },
    )?;
    let global = agent.intrinsics.global;
    define_method(agent, global, "matchMedia", match_media, 1)
}

fn find(agent: &Agent, value: Value) -> Option<Rc<ListState>> {
    agent.host_state(value.as_object()?, LIST)
}

fn state(agent: &mut Agent, value: Value) -> JsResult<Rc<ListState>> {
    match find(agent, value) {
        Some(state) => Ok(state),
        None => agent.type_error("expected a MediaQueryList"),
    }
}

fn environment(agent: &mut Agent) -> JsResult<MediaEnvironment> {
    with_page(agent, |_, page| Ok(page.tree.media_environment()))
}

/// `window.matchMedia(query)`.
fn match_media(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let query = required_arg(agent, args, 0)?;
    let query = coerce_string(agent, query)?;
    let text = agent.heap.string(query).to_text();
    let limits = CssLimits {
        max_diagnostics: 0,
        ..CssLimits::default()
    };
    if let Some(left) = agent.step_budget() {
        let cost = (text.len().min(limits.max_input_bytes) as u64).div_ceil(64);
        let Some(remaining) = left.checked_sub(cost) else {
            agent.set_step_budget(Some(0));
            return Err(Abrupt::Cancelled);
        };
        agent.set_step_budget(Some(remaining));
    }
    let parser = CssParser::new(limits, Default::default()).expect("valid default CSS limits");
    let parsed = match parser.media_query_list(&text) {
        Ok(parsed) => parsed.value,
        Err(rustic_css::CssError::AllocationFailed) => return Err(Abrupt::OutOfMemory),
        Err(rustic_css::CssError::Cancelled) => return Err(Abrupt::Cancelled),
        // Input beyond the parser's limits matches nothing, like `not all`.
        Err(_) => {
            CssParser::new(CssLimits::default(), Default::default())
                .expect("valid default CSS limits")
                .media_query_list("not all")
                .map_err(|_| Abrupt::OutOfMemory)?
                .value
        }
    };
    let environment = environment(agent)?;
    let state = ListState {
        media: parsed.to_string(),
        matches: Cell::new(parsed.matches(&environment)),
        query: parsed,
    };
    let footprint = state.media.capacity();
    let proto = prototype(agent, LIST)?;
    let object = agent.new_host_state(LIST, proto, state, footprint)?;
    let value = Value::object(object);
    with_root(agent, value, |agent| {
        events::register_target(agent, value)?;
        track(agent, value)?;
        Ok(value)
    })
}

/// Remember a new list through a `WeakRef`.
fn track(agent: &mut Agent, list: Value) -> JsResult<()> {
    let weak = Value::object(agent.new_weak_ref(list)?);
    with_root(agent, weak, |agent| {
        let mut lists = with_page(agent, |agent, page| page.media_queries.lists(agent))?.0;
        if lists.len(agent)? >= MAX_TRACKED {
            compact(agent, lists)?;
            lists = with_page(agent, |agent, page| page.media_queries.lists(agent))?.0;
        }
        let length = lists.len(agent)?;
        if length < MAX_TRACKED {
            lists.set(agent, length, weak)?;
        }
        Ok(())
    })
}

/// Replace the weak entries with the live ones; returns them.
fn compact(agent: &mut Agent, lists: PrivateArray) -> JsResult<Vec<Value>> {
    let length = lists.len(agent)?;
    let mut live = Vec::new();
    for index in 0..length {
        let entry = lists.get(agent, index)?;
        let Some(weak) = entry.as_object() else {
            continue;
        };
        if agent.weak_ref_deref(weak) != Value::UNDEFINED {
            live.push(entry);
        }
    }
    let replacement = PrivateArray::new(agent, &live)?;
    with_page(agent, |agent, page| {
        page.media_queries
            .storage
            .set(agent, 0, replacement.value())
    })?;
    Ok(live)
}

/// An event listener or handler was added to `target`: hold a list
/// strongly while it can observe changes.
pub(in crate::page) fn listener_added(agent: &mut Agent, target: Value) -> JsResult<()> {
    if find(agent, target).is_none() {
        return Ok(());
    }
    with_page(agent, |agent, page| {
        let (_, held) = page.media_queries.lists(agent)?;
        let length = held.len(agent)?;
        for index in 0..length {
            if held.get(agent, index)? == target {
                return Ok(());
            }
        }
        if length < MAX_TRACKED {
            held.set(agent, length, target)?;
        }
        Ok(())
    })
}

fn media(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    agent.string(&state.media)
}

fn matches(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let environment = environment(agent)?;
    Ok(Value::boolean(state.query.matches(&environment)))
}

/// The legacy `addListener(callback)`: `addEventListener("change", ...)`.
fn add_listener(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    forward(agent, this, args, "addEventListener")
}

/// The legacy `removeListener(callback)`.
fn remove_listener(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    forward(agent, this, args, "removeEventListener")
}

fn forward(agent: &mut Agent, this: Value, args: &[Value], name: &str) -> JsResult<Value> {
    state(agent, this)?;
    let callback = args.first().copied().unwrap_or(Value::NULL);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    // EventTarget's own method, not a property script may have replaced.
    let target = prototype(agent, events::TARGET)?;
    let key = agent.heap.key(name)?;
    let method = agent.get(target, key)?;
    let kind = agent.string("change")?;
    agent.call(method, this, &[kind, callback])?;
    Ok(Value::UNDEFINED)
}

/// CSSOM View "evaluate media queries and report changes": fire `change`
/// at each live list whose result differs from the one last reported, in
/// creation order.
pub(super) fn evaluate(agent: &mut Agent) -> JsResult<()> {
    let (weak, held) = with_page(agent, |agent, page| page.media_queries.lists(agent))?;
    let live = compact(agent, weak)?;
    // Release strongly held lists whose listeners are gone.
    let length = held.len(agent)?;
    let mut still_held = Vec::new();
    for index in 0..length {
        let list = held.get(agent, index)?;
        if events::has_listeners(agent, list)? {
            still_held.push(list);
        }
    }
    let replacement = PrivateArray::new(agent, &still_held)?;
    with_page(agent, |agent, page| {
        page.media_queries
            .storage
            .set(agent, 1, replacement.value())
    })?;
    let mut lists = Vec::new();
    for weak in live {
        let list = agent.weak_ref_deref(weak.as_object().expect("a WeakRef"));
        if list != Value::UNDEFINED {
            lists.push(list);
        }
    }
    if lists.is_empty() {
        return Ok(());
    }
    let environment = environment(agent)?;
    let retained = PrivateArray::new(agent, &lists)?;
    with_root(agent, retained.value(), |agent| {
        for list in lists {
            let Some(state) = find(agent, list) else {
                continue;
            };
            let now = state.query.matches(&environment);
            if now == state.matches.replace(now) {
                continue;
            }
            events::fire_media_change(agent, list, &state.media, now)?;
        }
        Ok(())
    })
}
