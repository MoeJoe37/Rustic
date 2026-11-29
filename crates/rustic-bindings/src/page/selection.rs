//! The Selection API (W3C Selection API, 2024-11 Working Draft):
//! `Selection`, `window.getSelection()` and `document.getSelection()`.
//!
//! The main document has one selection. Its range is an ordinary live
//! `Range` object (so `getRangeAt(0)` keeps returning the same object and
//! the DOM's mutation steps move it), held with a host root for as long as
//! it is the selection's range. Direction is kept beside it: forwards,
//! backwards or directionless (after `addRange`). Every change to the
//! selection, through these methods, through the range's own methods or
//! through editing, queues one `selectionchange` task at the document.
//!
//! Documents without a browsing context (created by `createHTMLDocument`
//! and the like) have no selection: `getSelection()` returns `null` there.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::time::Duration;

use rustic_dom::{BoundaryPoint, NodeId, NodeKind};
use rustic_js::runtime::{Agent, HostRoot, JsResult, NativeFn, Value};

use super::events::define_method;
use super::ranges::{new_live, points, position};
use super::traversal::{node_of, read_doc, wrap_node};
use super::window::TimerHandler;
use super::{creation, illegal_constructor, install_interface, prototype, with_page};

const SELECTION: &str = "Selection";

/// How the selection was made.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Direction {
    /// Anchor at the start, focus at the end.
    #[default]
    Forwards,
    /// Anchor at the end, focus at the start.
    Backwards,
    /// Set by `addRange`: anchor at the start, `direction` is "none".
    Directionless,
}

/// The page's selection state.
#[derive(Debug, Default)]
pub(super) struct SelectionState {
    /// The `Selection` object, created on first use.
    object: RefCell<Option<(Value, HostRoot)>>,
    /// The selection's range, when it has one.
    range: RefCell<Option<(Value, HostRoot)>>,
    direction: Cell<Direction>,
    /// A `selectionchange` task is queued and has not run.
    queued: Cell<bool>,
    /// The native function the queued task calls.
    task: RefCell<Option<(Value, HostRoot)>>,
}

impl SelectionState {
    fn range(&self) -> Option<Value> {
        self.range.borrow().as_ref().map(|(value, _)| *value)
    }
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        SELECTION,
        None,
        illegal_constructor,
        0,
        &[
            ("anchorNode", "get anchorNode", anchor_node),
            ("anchorOffset", "get anchorOffset", anchor_offset),
            ("focusNode", "get focusNode", focus_node),
            ("focusOffset", "get focusOffset", focus_offset),
            ("isCollapsed", "get isCollapsed", is_collapsed),
            ("rangeCount", "get rangeCount", range_count),
            ("type", "get type", selection_type),
            ("direction", "get direction", direction),
        ],
        |agent, proto| {
            for (name, method, length) in [
                ("getRangeAt", get_range_at as NativeFn, 1),
                ("addRange", add_range, 1),
                ("removeRange", remove_range, 1),
                ("removeAllRanges", remove_all_ranges, 0),
                ("empty", remove_all_ranges, 0),
                ("collapse", collapse, 1),
                ("setPosition", collapse, 1),
                ("collapseToStart", collapse_to::<true>, 0),
                ("collapseToEnd", collapse_to::<false>, 0),
                ("extend", extend, 1),
                ("setBaseAndExtent", set_base_and_extent, 4),
                ("selectAllChildren", select_all_children, 1),
                ("modify", modify, 0),
                ("deleteFromDocument", delete_from_document, 0),
                ("containsNode", contains_node, 1),
                ("toString", to_string, 0),
            ] {
                define_method(agent, proto, name, method, length)?;
            }
            Ok(())
        },
    )?;
    let window = agent.intrinsics.global;
    define_method(agent, window, "getSelection", window_get_selection, 0)?;
    let document = prototype(agent, "Document")?;
    define_method(agent, document, "getSelection", document_get_selection, 0)
}

/// The page's `Selection` object, created on first use.
pub(super) fn object(agent: &mut Agent) -> JsResult<Value> {
    if let Some(object) = with_page(agent, |_, page| {
        Ok(page.selection.object.borrow().as_ref().map(|(v, _)| *v))
    })? {
        return Ok(object);
    }
    let proto = prototype(agent, SELECTION)?;
    let object = Value::object(agent.new_object_with(Some(proto))?);
    let root = agent.root(object)?;
    with_page(agent, |_, page| {
        *page.selection.object.borrow_mut() = Some((object, root));
        Ok(object)
    })
}

fn window_get_selection(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    object(agent)
}

fn document_get_selection(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let document = node_of(agent, this)?;
    let main = with_page(agent, |_, page| Ok(page.main))?;
    if document.document() != main {
        return Ok(Value::NULL);
    }
    object(agent)
}

fn receiver(agent: &mut Agent, this: Value) -> JsResult<()> {
    let ours = with_page(agent, |_, page| {
        Ok(page.selection.object.borrow().as_ref().map(|(v, _)| *v))
    })?;
    if ours == Some(this) {
        Ok(())
    } else {
        agent.type_error("expected a Selection receiver")
    }
}

/// The selection's range object.
pub(super) fn range(agent: &mut Agent) -> JsResult<Option<Value>> {
    with_page(agent, |_, page| Ok(page.selection.range()))
}

/// The selection's boundary points (start, end) and direction.
pub(super) fn current(
    agent: &mut Agent,
) -> JsResult<Option<(BoundaryPoint, BoundaryPoint, Direction)>> {
    let Some(range) = range(agent)? else {
        return Ok(None);
    };
    let (start, end) = points(agent, range)?;
    let direction = with_page(agent, |_, page| Ok(page.selection.direction.get()))?;
    Ok(Some((start, end, direction)))
}

/// (anchor, focus) of the selection.
fn anchor_focus(agent: &mut Agent) -> JsResult<Option<(BoundaryPoint, BoundaryPoint)>> {
    Ok(
        current(agent)?.map(|(start, end, direction)| match direction {
            Direction::Backwards => (end, start),
            _ => (start, end),
        }),
    )
}

/// Make `range` (a `Range` object, or `None`) the selection's range.
fn set_range(agent: &mut Agent, range: Option<Value>, direction: Direction) -> JsResult<()> {
    let root = match range {
        Some(range) => Some((range, agent.root(range)?)),
        None => None,
    };
    let old = with_page(agent, |_, page| {
        page.selection.direction.set(direction);
        Ok(std::mem::replace(
            &mut *page.selection.range.borrow_mut(),
            root,
        ))
    })?;
    let changed = old.as_ref().map(|(v, _)| *v) != range || range.is_some();
    if let Some((_, root)) = old {
        agent.unroot(root);
    }
    if changed {
        queue_change(agent)?;
    }
    Ok(())
}

/// Select `start..end` with a new range (editing and the user).
pub(super) fn select(
    agent: &mut Agent,
    start: BoundaryPoint,
    end: BoundaryPoint,
    direction: Direction,
) -> JsResult<()> {
    // Keep the range object when there is one, as user selection does.
    if let Some(range) = range(agent)? {
        with_page(agent, |_, page| {
            page.selection.direction.set(direction);
            Ok(())
        })?;
        return super::ranges::store(agent, range, start, end);
    }
    let proto = prototype(agent, "Range")?;
    let range = new_live(agent, proto, start, end)?;
    set_range(agent, Some(range), direction)
}

/// Collapse the selection to `point`.
pub(super) fn collapse_at(agent: &mut Agent, point: BoundaryPoint) -> JsResult<()> {
    select(agent, point, point, Direction::Forwards)
}

/// Clear the selection.
pub(super) fn clear(agent: &mut Agent) -> JsResult<()> {
    set_range(agent, None, Direction::Forwards)
}

/// Called after any live range changed: a change to the selection's range
/// queues `selectionchange`.
pub(super) fn range_changed(agent: &mut Agent, range: Value) -> JsResult<()> {
    if with_page(agent, |_, page| Ok(page.selection.range() == Some(range)))? {
        queue_change(agent)?;
    }
    Ok(())
}

/// Queue one `selectionchange` task at the document (coalesced until it
/// runs). Without a scheduler there is no task loop, so nothing fires.
fn queue_change(agent: &mut Agent) -> JsResult<()> {
    let queued = with_page(agent, |_, page| {
        Ok(page.selection.queued.replace(true) || page.scheduler.is_none())
    })?;
    if queued {
        return Ok(());
    }
    let task = with_page(agent, |_, page| {
        Ok(page.selection.task.borrow().as_ref().map(|(v, _)| *v))
    })?;
    let task = match task {
        Some(task) => task,
        None => {
            let function =
                Value::object(agent.new_native_function(fire_change, "selectionchange", 0)?);
            let root = agent.root(function)?;
            with_page(agent, |_, page| {
                *page.selection.task.borrow_mut() = Some((function, root));
                Ok(())
            })?;
            function
        }
    };
    let scheduler = with_page(agent, |_, page| Ok(page.scheduler.clone()))?;
    if let Some(scheduler) = scheduler {
        scheduler.set_timer(
            agent,
            TimerHandler::Function(task, &[]),
            Duration::ZERO,
            false,
        )?;
    }
    Ok(())
}

fn fire_change(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let document = with_page(agent, |_, page| {
        page.selection.queued.set(false);
        Ok(page.root)
    })?;
    super::events::fire_plain(agent, document, "selectionchange", false)?;
    Ok(Value::UNDEFINED)
}

fn exception(agent: &mut Agent, name: &str, message: &str) -> rustic_js::runtime::Abrupt {
    creation::exception(agent, name, message)
}

fn point_value(agent: &mut Agent, point: Option<BoundaryPoint>, node: bool) -> JsResult<Value> {
    match point {
        Some(point) if node => wrap_node(agent, point.node),
        Some(point) => Ok(Value::number(f64::from(point.offset))),
        None if node => Ok(Value::NULL),
        None => Ok(Value::number(0.0)),
    }
}

fn anchor_node(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let point = anchor_focus(agent)?.map(|(a, _)| a);
    point_value(agent, point, true)
}

fn anchor_offset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let point = anchor_focus(agent)?.map(|(a, _)| a);
    point_value(agent, point, false)
}

fn focus_node(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let point = anchor_focus(agent)?.map(|(_, f)| f);
    point_value(agent, point, true)
}

fn focus_offset(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let point = anchor_focus(agent)?.map(|(_, f)| f);
    point_value(agent, point, false)
}

fn is_collapsed(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    Ok(Value::boolean(
        current(agent)?.is_none_or(|(start, end, _)| start == end),
    ))
}

fn range_count(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    Ok(Value::number(if range(agent)?.is_some() {
        1.0
    } else {
        0.0
    }))
}

fn selection_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let name = match current(agent)? {
        None => "None",
        Some((start, end, _)) if start == end => "Caret",
        Some(_) => "Range",
    };
    agent.string(name)
}

fn direction(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let name = match current(agent)? {
        None => "none",
        Some((start, end, _)) if start == end => "none",
        Some((_, _, Direction::Directionless)) => "none",
        Some((_, _, Direction::Forwards)) => "forward",
        Some((_, _, Direction::Backwards)) => "backward",
    };
    agent.string(name)
}

fn get_range_at(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let index = super::required_arg(agent, args, 0)?;
    let index = agent.to_number(index)?;
    let index = if index.is_finite() {
        index.trunc().rem_euclid(4_294_967_296.0)
    } else {
        0.0
    };
    match range(agent)? {
        Some(range) if index == 0.0 => Ok(range),
        _ => Err(exception(
            agent,
            "IndexSizeError",
            "the selection has no range at that index",
        )),
    }
}

/// Whether `node`'s root is the main document.
fn in_document(agent: &mut Agent, node: NodeId) -> JsResult<bool> {
    let main = with_page(agent, |_, page| Ok(page.main))?;
    if node.document() != main {
        return Ok(false);
    }
    read_doc(agent, node, |d| {
        super::events::reaches_root(d, node, || Ok(())).unwrap_or(false)
            && super::ranges::root_of(d, node) == d.root()
    })
}

fn add_range(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let value = super::required_arg(agent, args, 0)?;
    let (start, _) = points(agent, value)?;
    if range(agent)?.is_some() || !in_document(agent, start.node)? {
        return Ok(Value::UNDEFINED);
    }
    set_range(agent, Some(value), Direction::Directionless)?;
    Ok(Value::UNDEFINED)
}

fn remove_range(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let value = super::required_arg(agent, args, 0)?;
    points(agent, value)?;
    if range(agent)? == Some(value) {
        clear(agent)?;
        return Ok(Value::UNDEFINED);
    }
    Err(exception(
        agent,
        "NotFoundError",
        "the range is not in the selection",
    ))
}

fn remove_all_ranges(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    if range(agent)?.is_some() {
        clear(agent)?;
    }
    Ok(Value::UNDEFINED)
}

/// A node argument that may be null (`Node?`).
fn nullable_node(agent: &mut Agent, args: &[Value], at: usize) -> JsResult<Option<NodeId>> {
    match args.get(at).copied().unwrap_or(Value::UNDEFINED) {
        value if value.is_nullish() => Ok(None),
        value => node_of(agent, value).map(Some),
    }
}

fn offset_arg(agent: &mut Agent, args: &[Value], at: usize) -> JsResult<u32> {
    let value = args.get(at).copied().unwrap_or(Value::UNDEFINED);
    let number = agent.to_number(value)?;
    Ok(if number.is_finite() {
        number.trunc().rem_euclid(4_294_967_296.0) as u32
    } else {
        0
    })
}

/// Validate (node, offset) as a boundary point: doctypes are invalid node
/// types and the offset must not exceed the node's length.
fn checked_point(agent: &mut Agent, node: NodeId, offset: u32) -> JsResult<BoundaryPoint> {
    let (doctype, length) = read_doc(agent, node, |d| {
        (
            matches!(
                d.node(node).map(|n| n.kind()),
                Ok(NodeKind::DocumentType(_))
            ),
            d.node_length(node).unwrap_or(0),
        )
    })?;
    if doctype {
        return Err(exception(
            agent,
            "InvalidNodeTypeError",
            "a doctype cannot hold a selection boundary",
        ));
    }
    if offset as usize > length {
        return Err(exception(
            agent,
            "IndexSizeError",
            "the offset is past the node's length",
        ));
    }
    Ok(BoundaryPoint { node, offset })
}

/// Replace the range with a new `Range` object (as the specification's
/// "set this's range to newRange" steps do).
fn replace(
    agent: &mut Agent,
    start: BoundaryPoint,
    end: BoundaryPoint,
    direction: Direction,
) -> JsResult<()> {
    let proto = prototype(agent, "Range")?;
    let range = new_live(agent, proto, start, end)?;
    set_range(agent, Some(range), direction)
}

fn collapse(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let Some(node) = nullable_node(agent, args, 0)? else {
        if range(agent)?.is_some() {
            clear(agent)?;
        }
        return Ok(Value::UNDEFINED);
    };
    let offset = offset_arg(agent, args, 1)?;
    let point = checked_point(agent, node, offset)?;
    if in_document(agent, node)? {
        replace(agent, point, point, Direction::Forwards)?;
    }
    Ok(Value::UNDEFINED)
}

fn collapse_to<const START: bool>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let Some((start, end, _)) = current(agent)? else {
        return Err(exception(
            agent,
            "InvalidStateError",
            "the selection is empty",
        ));
    };
    let point = if START { start } else { end };
    replace(agent, point, point, Direction::Forwards)?;
    Ok(Value::UNDEFINED)
}

fn order(agent: &mut Agent, a: BoundaryPoint, b: BoundaryPoint) -> JsResult<Ordering> {
    read_doc(agent, a.node, |d| position(d, a, b))
}

fn same_root(agent: &mut Agent, a: NodeId, b: NodeId) -> JsResult<bool> {
    if a.document() != b.document() {
        return Ok(false);
    }
    read_doc(agent, a, |d| {
        super::ranges::root_of(d, a) == super::ranges::root_of(d, b)
    })
}

fn extend(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let value = super::required_arg(agent, args, 0)?;
    let node = node_of(agent, value)?;
    let offset = offset_arg(agent, args, 1)?;
    if !in_document(agent, node)? {
        return Ok(Value::UNDEFINED);
    }
    let Some((anchor, _)) = anchor_focus(agent)? else {
        return Err(exception(
            agent,
            "InvalidStateError",
            "the selection is empty",
        ));
    };
    let focus = checked_point(agent, node, offset)?;
    extend_to(agent, anchor, focus)?;
    Ok(Value::UNDEFINED)
}

/// Selection API `extend()` steps from `anchor` to `focus`.
fn extend_to(agent: &mut Agent, anchor: BoundaryPoint, focus: BoundaryPoint) -> JsResult<()> {
    if !same_root(agent, anchor.node, focus.node)? {
        return replace(agent, focus, focus, Direction::Forwards);
    }
    if order(agent, anchor, focus)? == Ordering::Greater {
        replace(agent, focus, anchor, Direction::Backwards)
    } else {
        replace(agent, anchor, focus, Direction::Forwards)
    }
}

/// Move the focus to `focus`, keeping the anchor (editing with Shift).
pub(super) fn extend_focus(agent: &mut Agent, focus: BoundaryPoint) -> JsResult<()> {
    let Some((anchor, _)) = anchor_focus(agent)? else {
        return collapse_at(agent, focus);
    };
    let backward = order(agent, anchor, focus)? == Ordering::Greater;
    let (start, end, direction) = if backward {
        (focus, anchor, Direction::Backwards)
    } else {
        (anchor, focus, Direction::Forwards)
    };
    select(agent, start, end, direction)
}

/// The selection's (anchor, focus), for editing.
pub(super) fn anchor_and_focus(
    agent: &mut Agent,
) -> JsResult<Option<(BoundaryPoint, BoundaryPoint)>> {
    anchor_focus(agent)
}

fn set_base_and_extent(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let a = super::required_arg(agent, args, 0)?;
    let anchor_node = node_of(agent, a)?;
    let anchor_offset = offset_arg(agent, args, 1)?;
    let f = super::required_arg(agent, args, 2)?;
    let focus_node = node_of(agent, f)?;
    let focus_offset = offset_arg(agent, args, 3)?;
    let anchor = checked_point(agent, anchor_node, anchor_offset)?;
    let focus = checked_point(agent, focus_node, focus_offset)?;
    if !in_document(agent, anchor_node)? || !in_document(agent, focus_node)? {
        return Ok(Value::UNDEFINED);
    }
    extend_to(agent, anchor, focus)?;
    Ok(Value::UNDEFINED)
}

fn select_all_children(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let value = super::required_arg(agent, args, 0)?;
    let node = node_of(agent, value)?;
    checked_point(agent, node, 0)?;
    if !in_document(agent, node)? {
        return Ok(Value::UNDEFINED);
    }
    let children = read_doc(agent, node, |d| {
        d.children(node).map(|c| c.count()).unwrap_or(0)
    })?;
    let children = u32::try_from(children).unwrap_or(u32::MAX);
    replace(
        agent,
        BoundaryPoint { node, offset: 0 },
        BoundaryPoint {
            node,
            offset: children,
        },
        Direction::Forwards,
    )?;
    Ok(Value::UNDEFINED)
}

/// `modify(alter, direction, granularity)`: "move" or "extend" by
/// "character" or "word" forwards or backwards, or to the line or
/// paragraph boundary, through the editing caret model (no layout lines:
/// "line" granularities use the enclosing block, TD-230).
fn modify(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let mut words = Vec::new();
    for at in 0..3 {
        let value = args.get(at).copied().unwrap_or(Value::UNDEFINED);
        let text = crate::webidl::to_dom_string(
            agent,
            value,
            crate::webidl::DomStringConversion::Default,
        )?;
        words.push(String::from_utf16_lossy(text.as_units()).to_ascii_lowercase());
    }
    let extend = match words[0].as_str() {
        "move" => false,
        "extend" => true,
        _ => return Ok(Value::UNDEFINED),
    };
    let forward = match words[1].as_str() {
        "forward" | "right" => true,
        "backward" | "left" => false,
        _ => return Ok(Value::UNDEFINED),
    };
    let unit = match words[2].as_str() {
        "character" => super::editing::CaretUnit::Character,
        "word" => super::editing::CaretUnit::Word,
        "line" | "lineboundary" | "paragraph" | "paragraphboundary" | "sentence"
        | "sentenceboundary" => super::editing::CaretUnit::Block,
        "documentboundary" => super::editing::CaretUnit::Document,
        _ => return Ok(Value::UNDEFINED),
    };
    super::editing::move_caret(agent, forward, extend, unit)?;
    Ok(Value::UNDEFINED)
}

fn delete_from_document(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    if let Some(range) = range(agent)? {
        super::range_content::delete_contents(agent, range, &[])?;
    }
    Ok(Value::UNDEFINED)
}

fn contains_node(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    let value = super::required_arg(agent, args, 0)?;
    let node = node_of(agent, value)?;
    let partial = match args.get(1) {
        Some(&value) => agent.to_boolean(value),
        None => false,
    };
    let Some((start, end, _)) = current(agent)? else {
        return Ok(Value::FALSE);
    };
    if !same_root(agent, node, start.node)? {
        return Ok(Value::FALSE);
    }
    let length = read_doc(agent, node, |d| d.node_length(node).unwrap_or(0))?;
    let length = u32::try_from(length).unwrap_or(u32::MAX);
    let begin = BoundaryPoint { node, offset: 0 };
    let finish = BoundaryPoint {
        node,
        offset: length,
    };
    let contained = if partial {
        order(agent, start, finish)? != Ordering::Greater
            && order(agent, end, begin)? != Ordering::Less
    } else {
        order(agent, start, begin)? != Ordering::Greater
            && order(agent, end, finish)? != Ordering::Less
    };
    Ok(Value::boolean(contained))
}

fn to_string(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    receiver(agent, this)?;
    match range(agent)? {
        Some(range) => super::ranges::to_string(agent, range, &[]),
        None => agent.string(""),
    }
}
