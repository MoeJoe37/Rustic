//! Editing hosts (HTML §6.8 "Editing"): `contenteditable`, `designMode`,
//! user editing through keys and input methods, `execCommand` and undo.
//!
//! An element is editable when its nearest `contenteditable` ancestor is
//! in the true or plaintext-only state (or the document is in design
//! mode); the editing host is the outermost editable element of that run.
//! Editing hosts are focusable. While one holds the selection, keys edit
//! it the way the three engines agree on: printable keys insert text,
//! Backspace and Delete remove a code point or join blocks, Enter splits
//! the paragraph, Shift+Enter inserts a line break, arrows, Home and End
//! move the caret, and Ctrl/Cmd shortcuts select all, undo, redo and
//! toggle bold, italic and underline. Each user edit fires a cancelable
//! `beforeinput` and then `input` at the host (Input Events Level 2).
//!
//! The document algorithms live in [`ops`]; `execCommand` in [`commands`];
//! the undo history in [`undo`].

use std::cell::{Cell, RefCell};

use rustic_dom::{BoundaryPoint, Document, NodeId, NodeKind};
use rustic_js::runtime::{Agent, JsResult, NativeFn, PropertyDescriptor, Value};

use super::events::{
    composition_event, define_method, fire_trusted, input_event, with_root, CompositionStep,
    KeyInput,
};
use super::selection::{self, Direction};
use super::traversal::{node_of, read_doc, wrap_node};
use super::{creation, prototype, with_page};

pub(super) mod commands;
pub(super) mod ops;
pub(super) mod undo;

pub(super) use ops::CaretUnit;

/// The editing state of a host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Mode {
    /// Rich text (`contenteditable` true, or design mode).
    Rich,
    /// `contenteditable=plaintext-only`: text and line breaks only.
    PlainText,
}

/// The page's editing state.
#[derive(Debug, Default)]
pub(super) struct Editing {
    design_mode: Cell<bool>,
    /// The `defaultParagraphSeparator`: true for `p`, false for `div`.
    paragraph_p: Cell<bool>,
    /// `styleWithCSS` (reported, not used: formatting uses elements).
    style_with_css: Cell<bool>,
    /// The active composition: host and composed range.
    composition: Cell<Option<(NodeId, BoundaryPoint, BoundaryPoint)>>,
    pub(super) history: RefCell<undo::History>,
}

impl Editing {
    pub(super) fn separator(&self) -> &'static str {
        if self.paragraph_p.get() {
            "p"
        } else {
            "div"
        }
    }
}

/// `contenteditable` state of one element: true, plaintext-only, false or
/// inherit (absent or invalid).
fn attribute_state(document: &Document, node: NodeId) -> Option<Option<Mode>> {
    let Ok(NodeKind::Element(element)) = document.node(node).map(|n| n.kind()) else {
        return None;
    };
    let value = element.attributes().iter().find_map(|a| {
        (a.name().namespace().is_none() && a.name().local() == "contenteditable").then(|| a.value())
    })?;
    let text = String::from_utf16_lossy(value.as_units()).to_ascii_lowercase();
    match text.as_str() {
        "" | "true" => Some(Some(Mode::Rich)),
        "plaintext-only" => Some(Some(Mode::PlainText)),
        "false" => Some(None),
        _ => None,
    }
}

/// The editing host of `node` (an inclusive ancestor) and its mode, from
/// `contenteditable` attributes alone.
pub(super) fn host_of(document: &Document, node: NodeId) -> Option<(NodeId, Mode)> {
    let mut at = if matches!(
        document.node(node).map(|n| n.kind()),
        Ok(NodeKind::Element(_))
    ) {
        Some(node)
    } else {
        ops::parent(document, node)
    };
    let mut found: Option<(NodeId, Mode)> = None;
    while let Some(id) = at {
        match attribute_state(document, id) {
            Some(Some(mode)) => found = Some((id, mode)),
            Some(None) => return found,
            None if found.is_some() => {
                // An inheriting element above an editable one: it is
                // editable only if something above it makes it so.
            }
            None => {}
        }
        let parent = ops::parent(document, id);
        if found.is_some() {
            // Keep climbing while the parent run stays editable.
            let parent_editable = parent.is_some_and(|p| inherits_editable(document, p));
            if !parent_editable {
                return found;
            }
        }
        at = parent
            .filter(|&p| matches!(document.node(p).map(|n| n.kind()), Ok(NodeKind::Element(_))));
    }
    found
}

/// Whether `node` is editable through an ancestor `contenteditable`.
fn inherits_editable(document: &Document, node: NodeId) -> bool {
    let mut at = Some(node);
    while let Some(id) = at {
        match attribute_state(document, id) {
            Some(Some(_)) => return true,
            Some(None) => return false,
            None => {}
        }
        at = ops::parent(document, id);
    }
    false
}

/// An assistive technology's "set value" on an editing host: replace the
/// host's content with `text` as a user edit (`insertReplacementText`).
/// Returns `false` when `target` is not in an editing host.
pub(in crate::page) fn assistive_set_value(
    agent: &mut Agent,
    target: NodeId,
    text: &[u16],
) -> JsResult<bool> {
    let Some((host, _)) = host(agent, target)? else {
        return Ok(false);
    };
    let (start, end) = read_doc(agent, host, |d| {
        (ops::start_of(d, host), ops::end_of(d, host))
    })?;
    selection::select(agent, start, end, Direction::Forwards)?;
    insert(agent, host, text, "insertReplacementText")?;
    Ok(true)
}

/// An assistive technology's "set selection" on an editing host, as
/// UTF-16 offsets into the host's text (see [`accessible_host`]).
/// Returns `false` when `target` is not in an editing host.
pub(in crate::page) fn assistive_select(
    agent: &mut Agent,
    target: NodeId,
    anchor: u32,
    focus: u32,
) -> JsResult<bool> {
    let Some((host, _)) = host(agent, target)? else {
        return Ok(false);
    };
    let points = read_doc(agent, host, |document| {
        let point = |offset: u32| {
            let mut before = 0usize;
            if let Ok(walk) = document.walk(host) {
                for (id, _) in walk {
                    if let Ok(NodeKind::Text(text)) = document.node(id).map(|n| n.kind()) {
                        let len = text.as_units().len();
                        if before + len >= offset as usize {
                            let at = u32::try_from(offset as usize - before).unwrap_or(0);
                            return BoundaryPoint {
                                node: id,
                                offset: at,
                            };
                        }
                        before += len;
                    }
                }
            }
            ops::end_of(document, host)
        };
        (point(anchor), point(focus))
    })?;
    let (a, f) = points;
    selection::collapse_at(agent, a)?;
    selection::extend_focus(agent, f)?;
    Ok(true)
}

/// An editing host, its text and the selection in it (see
/// [`accessible_host`]).
pub(in crate::page) type AccessibleHost = (NodeId, String, (u32, u32));

/// The editing host holding the selection's focus, its text (the text
/// of its text descendants in tree order) and the selection as (anchor,
/// focus) UTF-16 offsets into that text, for the accessibility tree.
pub(in crate::page) fn accessible_host(agent: &mut Agent) -> JsResult<Option<AccessibleHost>> {
    let Some((anchor, focus)) = super::selection::anchor_and_focus(agent)? else {
        return Ok(None);
    };
    read_doc(agent, focus.node, |document| {
        let (host, _) = host_of(document, focus.node)?;
        if host_of(document, anchor.node).map(|(h, _)| h) != Some(host) {
            return None;
        }
        let mut text: Vec<u16> = Vec::new();
        let mut at = [None, None];
        for (id, _) in document.walk(host).ok()? {
            let Ok(NodeKind::Text(value)) = document.node(id).map(|n| n.kind()) else {
                continue;
            };
            for (k, point) in [anchor, focus].into_iter().enumerate() {
                if at[k].is_none() {
                    if point.node == id {
                        at[k] = Some(text.len() + point.offset as usize);
                    } else if super::ranges::position(
                        document,
                        point,
                        BoundaryPoint {
                            node: id,
                            offset: 0,
                        },
                    )
                    .is_le()
                    {
                        at[k] = Some(text.len());
                    }
                }
            }
            text.extend_from_slice(value.as_units());
        }
        let end = text.len();
        let offset =
            |v: Option<usize>| u32::try_from(v.unwrap_or(end).min(end)).unwrap_or(u32::MAX);
        Some((
            host,
            String::from_utf16_lossy(&text),
            (offset(at[0]), offset(at[1])),
        ))
    })
}

/// Whether `node` is an editing host by attribute (for focusability).
pub(super) fn is_editing_host(document: &Document, node: NodeId) -> bool {
    host_of(document, node).is_some_and(|(host, _)| host == node)
}

/// The editing host of `node`, including design mode (whose host is the
/// document element).
pub(super) fn host(agent: &mut Agent, node: NodeId) -> JsResult<Option<(NodeId, Mode)>> {
    let (main, design) = with_page(agent, |_, page| {
        Ok((page.main, page.editing.design_mode.get()))
    })?;
    if node.document() != main {
        return Ok(None);
    }
    read_doc(agent, node, |d| {
        if let Some(found) = host_of(d, node) {
            return Some(found);
        }
        if !design || !super::events::connected(d, node) {
            return None;
        }
        let element = d
            .children(d.root())
            .ok()?
            .find(|&c| matches!(d.node(c).map(|n| n.kind()), Ok(NodeKind::Element(_))))?;
        Some((element, Mode::Rich))
    })
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    let element = prototype(agent, "HTMLElement")?;
    accessor(
        agent,
        element,
        "contentEditable",
        content_editable,
        Some(set_content_editable),
    )?;
    accessor(
        agent,
        element,
        "isContentEditable",
        is_content_editable,
        None,
    )?;
    let document = prototype(agent, "Document")?;
    accessor(
        agent,
        document,
        "designMode",
        design_mode,
        Some(set_design_mode),
    )?;
    for (name, method, length) in [
        ("execCommand", commands::exec_command as NativeFn, 1),
        ("queryCommandEnabled", commands::query_enabled, 1),
        ("queryCommandIndeterm", commands::query_indeterm, 1),
        ("queryCommandState", commands::query_state, 1),
        ("queryCommandSupported", commands::query_supported, 1),
        ("queryCommandValue", commands::query_value, 1),
    ] {
        define_method(agent, document, name, method, length)?;
    }
    Ok(())
}

fn accessor(
    agent: &mut Agent,
    object: rustic_js::runtime::ObjectId,
    name: &str,
    get: NativeFn,
    set: Option<NativeFn>,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(get, &format!("get {name}"), 0)?);
    let set = match set {
        Some(set) => Value::object(agent.new_native_function(set, &format!("set {name}"), 1)?),
        None => Value::UNDEFINED,
    };
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        object,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

fn content_editable(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let state = read_doc(agent, node, |d| attribute_state(d, node))?;
    let name = match state {
        Some(Some(Mode::Rich)) => "true",
        Some(Some(Mode::PlainText)) => "plaintext-only",
        Some(None) => "false",
        None => "inherit",
    };
    agent.string(name)
}

/// Call `object[name](...args)`.
pub(super) fn call_method(
    agent: &mut Agent,
    object: Value,
    name: &str,
    args: &[Value],
) -> JsResult<Value> {
    let Some(target) = object.as_object() else {
        return agent.type_error("expected an object");
    };
    let key = agent.heap.key(name)?;
    let function = agent.get(target, key)?;
    agent.call(function, object, args)
}

fn set_content_editable(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    node_of(agent, this)?;
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let text =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    let lower = String::from_utf16_lossy(text.as_units()).to_ascii_lowercase();
    let name = agent.string("contenteditable")?;
    with_root(agent, name, |agent| match lower.as_str() {
        "inherit" => call_method(agent, this, "removeAttribute", &[name]).map(drop),
        "true" | "false" | "plaintext-only" => {
            let value = agent.string(&lower)?;
            call_method(agent, this, "setAttribute", &[name, value]).map(drop)
        }
        _ => Err(creation::exception(
            agent,
            "SyntaxError",
            "contentEditable must be true, false, plaintext-only or inherit",
        )),
    })?;
    Ok(Value::UNDEFINED)
}

fn is_content_editable(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let connected = read_doc(agent, node, |d| super::events::connected(d, node))?;
    Ok(Value::boolean(connected && host(agent, node)?.is_some()))
}

fn design_mode(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    node_of(agent, this)?;
    let on = with_page(agent, |_, page| Ok(page.editing.design_mode.get()))?;
    agent.string(if on { "on" } else { "off" })
}

fn set_design_mode(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let document = node_of(agent, this)?;
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let text =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    let lower = String::from_utf16_lossy(text.as_units()).to_ascii_lowercase();
    let main = with_page(agent, |_, page| Ok(page.main))?;
    if document.document() != main || !matches!(lower.as_str(), "on" | "off") {
        return Ok(Value::UNDEFINED);
    }
    let on = lower == "on";
    let was = with_page(agent, |_, page| Ok(page.editing.design_mode.replace(on)))?;
    if on && !was {
        // Turning design mode on resets the selection to the start.
        let start = read_doc(agent, document, |d| d.root())?;
        selection::collapse_at(
            agent,
            BoundaryPoint {
                node: start,
                offset: 0,
            },
        )?;
    }
    Ok(Value::UNDEFINED)
}

/// The selection when it lies in `host`: (start, end).
pub(super) fn selection_in(
    agent: &mut Agent,
    host: NodeId,
) -> JsResult<Option<(BoundaryPoint, BoundaryPoint)>> {
    let Some((start, end, _)) = selection::current(agent)? else {
        return Ok(None);
    };
    let inside = read_doc(agent, host, |d| {
        d.is_inclusive_descendant(start.node, host) && d.is_inclusive_descendant(end.node, host)
    })?;
    Ok(inside.then_some((start, end)))
}

/// An editing host gained focus: put the caret at its start unless the
/// selection is already inside it.
pub(super) fn focused(agent: &mut Agent, node: NodeId) -> JsResult<()> {
    let Some((host, _)) = host(agent, node)? else {
        return Ok(());
    };
    if host != node || selection_in(agent, host)?.is_some() {
        return Ok(());
    }
    let start = read_doc(agent, host, |d| ops::start_of(d, host))?;
    selection::collapse_at(agent, start)
}

/// Run a document edit inside `host` on the selection; sets the caret it
/// returns and records undo history.
pub(super) fn apply(
    agent: &mut Agent,
    host: NodeId,
    edit: impl FnOnce(
        &mut Document,
        NodeId,
        BoundaryPoint,
        BoundaryPoint,
    ) -> Result<BoundaryPoint, rustic_dom::DomError>,
) -> JsResult<bool> {
    let Some((start, end)) = selection_in(agent, host)? else {
        return Ok(false);
    };
    undo::record(agent, host, start, end)?;
    let caret = with_page(agent, |agent, page| {
        page.write(agent, page.main, |agent, document| {
            edit(document, host, start, end)
                .map_err(|error| super::dom_exception::from_dom_error(agent, error))
        })
    })?;
    let valid = read_doc(agent, host, |d| {
        d.is_inclusive_descendant(caret.node, host)
            && caret.offset as usize <= d.node_length(caret.node).unwrap_or(0)
    })?;
    let caret = if valid {
        caret
    } else {
        read_doc(agent, host, |d| ops::end_of(d, host))?
    };
    selection::collapse_at(agent, caret)?;
    Ok(true)
}

/// A user edit: cancelable `beforeinput`, the edit, then `input`, all at
/// the host. Returns whether the key was consumed (also when canceled).
fn user_edit(
    agent: &mut Agent,
    host: NodeId,
    input_type: &str,
    data: Option<&[u16]>,
    edit: impl FnOnce(
        &mut Document,
        NodeId,
        BoundaryPoint,
        BoundaryPoint,
    ) -> Result<BoundaryPoint, rustic_dom::DomError>,
) -> JsResult<bool> {
    let target = wrap_node(agent, host)?;
    with_root(agent, target, |agent| {
        let before = input_event(agent, "beforeinput", input_type, data, false)?;
        if !fire_trusted(agent, target, before)? {
            return Ok(true);
        }
        // Listeners may have moved the selection or changed the document.
        if !apply(agent, host, edit)? {
            return Ok(true);
        }
        let after = input_event(agent, "input", input_type, data, false)?;
        fire_trusted(agent, target, after)?;
        Ok(true)
    })
}

/// Replace the selection with `text`.
pub(super) fn replace_selection_with_text(
    document: &mut Document,
    host: NodeId,
    start: BoundaryPoint,
    end: BoundaryPoint,
    text: &[u16],
) -> Result<BoundaryPoint, rustic_dom::DomError> {
    let caret = ops::delete_range(document, host, start, end)?;
    ops::insert_text(document, host, caret, text)
}

/// The key event's `key` as a string.
fn key_name(key: &KeyInput) -> String {
    String::from_utf16_lossy(key.key.as_units())
}

/// Default action of a key at `target` when it is in an editing host;
/// whether it was handled.
pub(super) fn key(agent: &mut Agent, target: NodeId, key: &KeyInput) -> JsResult<bool> {
    let Some((host, mode)) = host(agent, target)? else {
        return Ok(false);
    };
    if selection_in(agent, host)?.is_none() {
        // Keys at a host without a caret in it start at its end.
        let end = read_doc(agent, host, |d| ops::end_of(d, host))?;
        selection::collapse_at(agent, end)?;
    }
    let name = key_name(key);
    let m = key.modifiers;
    let shortcut = (m.control || m.meta) && !m.alt;
    if shortcut {
        let lower = name.to_ascii_lowercase();
        let handled = match lower.as_str() {
            "a" => {
                let (start, end) = read_doc(agent, host, |d| {
                    (ops::start_of(d, host), ops::end_of(d, host))
                })?;
                selection::select(agent, start, end, Direction::Forwards)?;
                true
            }
            "z" if m.shift => commands::history(agent, host, false, true)?,
            "z" => commands::history(agent, host, true, true)?,
            "y" => commands::history(agent, host, false, true)?,
            "b" if mode == Mode::Rich => commands::user_format(agent, host, "bold")?,
            "i" if mode == Mode::Rich => commands::user_format(agent, host, "italic")?,
            "u" if mode == Mode::Rich => commands::user_format(agent, host, "underline")?,
            "backspace" => delete(agent, host, false, CaretUnit::Word)?,
            "delete" => delete(agent, host, true, CaretUnit::Word)?,
            "arrowleft" => move_caret(agent, false, m.shift, CaretUnit::Word).map(|()| true)?,
            "arrowright" => move_caret(agent, true, m.shift, CaretUnit::Word).map(|()| true)?,
            "home" => move_caret(agent, false, m.shift, CaretUnit::Document).map(|()| true)?,
            "end" => move_caret(agent, true, m.shift, CaretUnit::Document).map(|()| true)?,
            _ => false,
        };
        return Ok(handled);
    }
    if m.alt || m.meta || m.control {
        return Ok(false);
    }
    match name.as_str() {
        "Backspace" => delete(agent, host, false, CaretUnit::Character),
        "Delete" => delete(agent, host, true, CaretUnit::Character),
        "Enter" if m.shift || mode == Mode::PlainText => {
            if mode == Mode::PlainText {
                insert(agent, host, &[0x0A], "insertLineBreak")
            } else {
                user_edit(agent, host, "insertLineBreak", None, |d, h, s, e| {
                    let caret = ops::delete_range(d, h, s, e)?;
                    ops::insert_line_break(d, h, caret)
                })
            }
        }
        "Enter" => {
            let separator = with_page(agent, |_, page| Ok(page.editing.separator()))?;
            user_edit(agent, host, "insertParagraph", None, move |d, h, s, e| {
                let caret = ops::delete_range(d, h, s, e)?;
                ops::insert_paragraph(d, h, caret, separator)
            })
        }
        "ArrowLeft" | "ArrowRight" => {
            move_caret(agent, name == "ArrowRight", m.shift, CaretUnit::Character)?;
            Ok(true)
        }
        "ArrowUp" | "ArrowDown" => {
            // Without line geometry the caret moves by paragraph (TD-230).
            vertical(agent, host, name == "ArrowDown", m.shift)?;
            Ok(true)
        }
        "Home" | "End" => {
            move_caret(agent, name == "End", m.shift, CaretUnit::Block)?;
            Ok(true)
        }
        "Tab" | "Escape" => Ok(false),
        _ => {
            let units = key.key.as_units();
            let printable = !units.is_empty()
                && (units.len() <= 2 && units.iter().all(|&u| u >= 0x20 && u != 0x7F));
            if !printable {
                return Ok(false);
            }
            insert(agent, host, units, "insertText")
        }
    }
}

fn insert(agent: &mut Agent, host: NodeId, text: &[u16], input_type: &str) -> JsResult<bool> {
    let owned = text.to_vec();
    user_edit(agent, host, input_type, Some(text), move |d, h, s, e| {
        replace_selection_with_text(d, h, s, e, &owned)
    })
}

fn delete(agent: &mut Agent, host: NodeId, forward: bool, unit: CaretUnit) -> JsResult<bool> {
    let Some((start, end)) = selection_in(agent, host)? else {
        return Ok(false);
    };
    let input_type = match (forward, unit, start == end) {
        (_, _, false) => "deleteContent",
        (false, CaretUnit::Word, _) => "deleteWordBackward",
        (true, CaretUnit::Word, _) => "deleteWordForward",
        (false, _, _) => "deleteContentBackward",
        (true, _, _) => "deleteContentForward",
    };
    let input_type = if start != end {
        if forward {
            "deleteContentForward"
        } else {
            "deleteContentBackward"
        }
    } else {
        input_type
    };
    user_edit(agent, host, input_type, None, move |d, h, s, e| {
        if s != e {
            ops::delete_range(d, h, s, e)
        } else if forward {
            ops::delete_forward(d, h, s, unit)
        } else {
            ops::delete_backward(d, h, s, unit)
        }
    })
}

/// Move (or with `extend`, extend) the selection by `unit` inside its
/// editing host, or inside the document body when it is not in one.
pub(super) fn move_caret(
    agent: &mut Agent,
    forward: bool,
    extend: bool,
    unit: CaretUnit,
) -> JsResult<()> {
    let Some((anchor, focus)) = selection::anchor_and_focus(agent)? else {
        return Ok(());
    };
    let scope = match host(agent, focus.node)? {
        Some((host, _)) => host,
        None => read_doc(agent, focus.node, |d| super::ranges::root_of(d, focus.node))?,
    };
    let (start, end) = order(agent, anchor, focus)?;
    if !extend && start != end && unit == CaretUnit::Character {
        // An arrow collapses a range to its edge first.
        return selection::collapse_at(agent, if forward { end } else { start });
    }
    let target = read_doc(agent, scope, |d| {
        ops::move_point(d, scope, focus, forward, unit)
    })?;
    if extend {
        selection::extend_focus(agent, target)
    } else {
        selection::collapse_at(agent, target)
    }
}

fn order(
    agent: &mut Agent,
    a: BoundaryPoint,
    b: BoundaryPoint,
) -> JsResult<(BoundaryPoint, BoundaryPoint)> {
    let ordering = read_doc(agent, a.node, |d| super::ranges::position(d, a, b))?;
    Ok(if ordering == std::cmp::Ordering::Greater {
        (b, a)
    } else {
        (a, b)
    })
}

/// ArrowUp/ArrowDown: to the same block edge, then across to the
/// neighboring paragraph.
fn vertical(agent: &mut Agent, host: NodeId, down: bool, extend: bool) -> JsResult<()> {
    let Some((_, focus)) = selection::anchor_and_focus(agent)? else {
        return Ok(());
    };
    let target = read_doc(agent, host, |d| {
        let edge = ops::move_point(d, host, focus, down, CaretUnit::Block);
        if edge != focus {
            return edge;
        }
        let across = ops::move_point(d, host, focus, down, CaretUnit::Character);
        ops::move_point(d, host, across, down, CaretUnit::Block)
    })?;
    if extend {
        selection::extend_focus(agent, target)
    } else {
        selection::collapse_at(agent, target)
    }
}

/// Whether `target` is (in) an editing host, for input-method delivery.
pub(super) fn is_host_target(agent: &mut Agent, target: NodeId) -> JsResult<bool> {
    Ok(host(agent, target)?.is_some())
}

/// One IME composition step in the editing host of `target`.
pub(super) fn compose(agent: &mut Agent, target: NodeId, step: &CompositionStep) -> JsResult<()> {
    let Some((host, _)) = host(agent, target)? else {
        return Ok(());
    };
    let host_value = wrap_node(agent, host)?;
    with_root(agent, host_value, |agent| {
        let active = with_page(agent, |_, page| Ok(page.editing.composition.get()))?
            .filter(|state| state.0 == host);
        let begin = |agent: &mut Agent| -> JsResult<bool> {
            let Some((start, end)) = selection_in(agent, host)? else {
                let end = read_doc(agent, host, |d| ops::end_of(d, host))?;
                selection::collapse_at(agent, end)?;
                return begin_at(agent, host, host_value, end, end);
            };
            begin_at(agent, host, host_value, start, end)
        };
        match step {
            CompositionStep::Start => {
                begin(agent)?;
            }
            CompositionStep::Update(text) => {
                if active.is_some() || begin(agent)? {
                    update(agent, host, host_value, text.as_units())?;
                }
            }
            CompositionStep::End(text) => {
                if active.is_none() && !begin(agent)? {
                    return Ok(());
                }
                let current = composed_text(agent, host)?;
                if current.as_deref() != Some(text.as_units()) {
                    update(agent, host, host_value, text.as_units())?;
                }
                with_page(agent, |_, page| {
                    page.editing.composition.set(None);
                    Ok(())
                })?;
                let event = composition_event(agent, "compositionend", text.as_units())?;
                fire_trusted(agent, host_value, event)?;
            }
        }
        Ok(())
    })
}

fn begin_at(
    agent: &mut Agent,
    host: NodeId,
    host_value: Value,
    start: BoundaryPoint,
    end: BoundaryPoint,
) -> JsResult<bool> {
    let selected = read_doc(agent, host, |d| {
        if start.node == end.node && ops::is_text(d, start.node) {
            d.character_data(start.node)
                .map(|t| t.as_units()[start.offset as usize..end.offset as usize].to_vec())
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    })?;
    let event = composition_event(agent, "compositionstart", &selected)?;
    if !fire_trusted(agent, host_value, event)? {
        return Ok(false);
    }
    with_page(agent, |_, page| {
        page.editing.composition.set(Some((host, start, end)));
        Ok(true)
    })
}

/// The composed text, when the composition range is still one text run.
fn composed_text(agent: &mut Agent, host: NodeId) -> JsResult<Option<Vec<u16>>> {
    let Some((_, start, end)) = with_page(agent, |_, page| Ok(page.editing.composition.get()))?
    else {
        return Ok(None);
    };
    read_doc(agent, host, |d| {
        if start.node != end.node || !ops::is_text(d, start.node) {
            return (start == end).then(Vec::new);
        }
        d.character_data(start.node)
            .ok()
            .and_then(|t| t.as_units().get(start.offset as usize..end.offset as usize))
            .map(<[u16]>::to_vec)
    })
}

fn update(agent: &mut Agent, host: NodeId, host_value: Value, text: &[u16]) -> JsResult<()> {
    let event = composition_event(agent, "compositionupdate", text)?;
    fire_trusted(agent, host_value, event)?;
    let Some((_, start, end)) = with_page(agent, |_, page| Ok(page.editing.composition.get()))?
    else {
        return Ok(());
    };
    let valid = read_doc(agent, host, |d| {
        [start, end].iter().all(|p| {
            d.is_inclusive_descendant(p.node, host)
                && p.offset as usize <= d.node_length(p.node).unwrap_or(0)
        })
    })?;
    let (start, end) = if valid {
        (start, end)
    } else {
        match selection_in(agent, host)? {
            Some(range) => range,
            None => return Ok(()),
        }
    };
    let before = input_event(
        agent,
        "beforeinput",
        "insertCompositionText",
        Some(text),
        true,
    )?;
    fire_trusted(agent, host_value, before)?;
    let owned = text.to_vec();
    let added = u32::try_from(text.len()).unwrap_or(u32::MAX);
    let caret = with_page(agent, |agent, page| {
        page.write(agent, page.main, |agent, document| {
            replace_selection_with_text(document, host, start, end, &owned)
                .map_err(|error| super::dom_exception::from_dom_error(agent, error))
        })
    })?;
    let composed_start = if caret.offset >= added {
        BoundaryPoint {
            node: caret.node,
            offset: caret.offset - added,
        }
    } else {
        caret
    };
    with_page(agent, |_, page| {
        page.editing
            .composition
            .set(Some((host, composed_start, caret)));
        Ok(())
    })?;
    selection::collapse_at(agent, caret)?;
    let after = input_event(agent, "input", "insertCompositionText", Some(text), true)?;
    fire_trusted(agent, host_value, after)?;
    Ok(())
}
