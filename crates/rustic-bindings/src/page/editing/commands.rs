//! `document.execCommand()` and the `queryCommand*()` methods (W3C
//! execCommand draft, 2024; the commands Blink, Gecko and WebKit share).
//!
//! Commands act on the selection when it is inside an editing host and
//! fire `input` at the host afterwards (execCommand does not fire
//! `beforeinput`). Inline formatting wraps each selected text node in the
//! formatting element, or splits and unwraps existing ones; it reads
//! elements, not computed styles, and ignores `styleWithCSS` (TD-232).
//! Clipboard commands return false: pages get no clipboard access here.

use rustic_dom::{BoundaryPoint, Document, DomError, DomString, NodeId, QualifiedName};
use rustic_js::runtime::{Agent, JsResult, Value};

use super::super::events::{fire_trusted, input_event, with_root};
use super::super::selection::{self, Direction};
use super::super::traversal::{read_doc, wrap_node};
use super::super::with_page;
use super::{Mode, apply, host, ops, selection_in, undo};

/// The supported commands and their `inputType`.
const COMMANDS: &[(&str, &str)] = &[
    ("backcolor", "formatBackColor"),
    ("bold", "formatBold"),
    ("copy", ""),
    ("createlink", "insertLink"),
    ("cut", ""),
    ("defaultparagraphseparator", ""),
    ("delete", "deleteContentBackward"),
    ("fontname", "formatFontName"),
    ("fontsize", "formatFontSize"),
    ("forecolor", "formatFontColor"),
    ("formatblock", "formatBlock"),
    ("forwarddelete", "deleteContentForward"),
    ("hilitecolor", "formatBackColor"),
    ("indent", "formatIndent"),
    ("inserthorizontalrule", "insertHorizontalRule"),
    ("inserthtml", "insertHTML"),
    ("insertimage", "insertImage"),
    ("insertlinebreak", "insertLineBreak"),
    ("insertorderedlist", "insertOrderedList"),
    ("insertparagraph", "insertParagraph"),
    ("inserttext", "insertText"),
    ("insertunorderedlist", "insertUnorderedList"),
    ("italic", "formatItalic"),
    ("justifycenter", "formatJustifyCenter"),
    ("justifyfull", "formatJustifyFull"),
    ("justifyleft", "formatJustifyLeft"),
    ("justifyright", "formatJustifyRight"),
    ("outdent", "formatOutdent"),
    ("paste", ""),
    ("redo", "historyRedo"),
    ("removeformat", "formatRemove"),
    ("selectall", ""),
    ("strikethrough", "formatStrikeThrough"),
    ("stylewithcss", ""),
    ("subscript", "formatSubscript"),
    ("superscript", "formatSuperscript"),
    ("underline", "formatUnderline"),
    ("undo", "historyUndo"),
    ("unlink", ""),
];

/// Formatting elements for a toggled inline style: the element created
/// first, then the others that count as having it.
fn inline_tags(command: &str) -> Option<&'static [&'static str]> {
    Some(match command {
        "bold" => &["b", "strong"],
        "italic" => &["i", "em"],
        "underline" => &["u", "ins"],
        "strikethrough" => &["s", "strike", "del"],
        "subscript" => &["sub"],
        "superscript" => &["sup"],
        _ => return None,
    })
}

/// Inline elements `removeFormat` unwraps.
const FORMATTING: &[&str] = &[
    "b", "strong", "i", "em", "u", "ins", "s", "strike", "del", "sub", "sup", "font", "span",
    "mark", "small", "big", "tt", "code", "kbd", "samp", "var", "abbr", "acronym", "cite", "dfn",
    "q",
];

fn command_name(agent: &mut Agent, args: &[Value]) -> JsResult<String> {
    let value = super::super::required_arg(agent, args, 0)?;
    let text =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(text.as_units()).to_ascii_lowercase())
}

fn value_arg(agent: &mut Agent, args: &[Value]) -> JsResult<Vec<u16>> {
    match args.get(2).copied() {
        None | Some(Value::UNDEFINED) => Ok(Vec::new()),
        Some(value) => Ok(crate::webidl::to_dom_string(
            agent,
            value,
            crate::webidl::DomStringConversion::Default,
        )?
        .as_units()
        .to_vec()),
    }
}

fn supported(name: &str) -> bool {
    COMMANDS.iter().any(|(command, _)| *command == name)
}

/// The editing host the selection is in.
fn active_host(agent: &mut Agent) -> JsResult<Option<(NodeId, Mode)>> {
    let Some((start, end, _)) = selection::current(agent)? else {
        return Ok(None);
    };
    let Some((host, mode)) = host(agent, start.node)? else {
        return Ok(None);
    };
    let inside = read_doc(agent, host, |d| d.is_inclusive_descendant(end.node, host))?;
    Ok(inside.then_some((host, mode)))
}

fn enabled(agent: &mut Agent, name: &str) -> JsResult<bool> {
    if !supported(name) || matches!(name, "copy" | "cut" | "paste") {
        return Ok(false);
    }
    if matches!(
        name,
        "selectall" | "defaultparagraphseparator" | "stylewithcss"
    ) {
        return Ok(true);
    }
    Ok(active_host(agent)?.is_some())
}

pub(crate) fn query_supported(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = command_name(agent, args)?;
    Ok(Value::boolean(supported(&name)))
}

pub(crate) fn query_enabled(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = command_name(agent, args)?;
    Ok(Value::boolean(enabled(agent, &name)?))
}

pub(crate) fn query_indeterm(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = command_name(agent, args)?;
    let Some(tags) = inline_tags(&name) else {
        return Ok(Value::FALSE);
    };
    let Some((host, _)) = active_host(agent)? else {
        return Ok(Value::FALSE);
    };
    let counts = selected_texts_state(agent, host, tags)?;
    Ok(Value::boolean(counts.0 > 0 && counts.1 > 0))
}

pub(crate) fn query_state(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = command_name(agent, args)?;
    if name == "stylewithcss" {
        let on = with_page(agent, |_, page| Ok(page.editing.style_with_css.get()))?;
        return Ok(Value::boolean(on));
    }
    let Some((host, _)) = active_host(agent)? else {
        return Ok(Value::FALSE);
    };
    if let Some(tags) = inline_tags(&name) {
        return Ok(Value::boolean(has_style(agent, host, tags)?));
    }
    let list = match name.as_str() {
        "insertorderedlist" => Some("ol"),
        "insertunorderedlist" => Some("ul"),
        _ => None,
    };
    if let Some(list) = list {
        let Some((start, _)) = selection_in(agent, host)? else {
            return Ok(Value::FALSE);
        };
        let inside = read_doc(agent, host, |d| list_item(d, host, start, list).is_some())?;
        return Ok(Value::boolean(inside));
    }
    if let Some(align) = name.strip_prefix("justify") {
        let value = block_alignment(agent, host)?;
        let align = if align == "full" { "justify" } else { align };
        return Ok(Value::boolean(value == align));
    }
    Ok(Value::FALSE)
}

pub(crate) fn query_value(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = command_name(agent, args)?;
    match name.as_str() {
        "defaultparagraphseparator" => {
            let separator = with_page(agent, |_, page| Ok(page.editing.separator()))?;
            agent.string(separator)
        }
        "formatblock" => {
            let Some((host, _)) = active_host(agent)? else {
                return agent.string("");
            };
            let Some((start, _)) = selection_in(agent, host)? else {
                return agent.string("");
            };
            let name = read_doc(agent, host, |d| {
                let block = ops::block_of(d, host, start);
                if block == host {
                    String::new()
                } else {
                    ops::html_name(d, block).unwrap_or("").to_owned()
                }
            })?;
            agent.string(&name)
        }
        _ if name.starts_with("justify") => {
            let Some((host, _)) = active_host(agent)? else {
                return agent.string("");
            };
            let value = block_alignment(agent, host)?;
            agent.string(&value)
        }
        _ => {
            let Some((host, _)) = active_host(agent)? else {
                return agent.string("");
            };
            if let Some(tags) = inline_tags(&name) {
                let on = has_style(agent, host, tags)?;
                return agent.string(if on { "true" } else { "false" });
            }
            agent.string("")
        }
    }
}

/// `document.execCommand(commandId, showUI, value)`.
pub(crate) fn exec_command(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = command_name(agent, args)?;
    let value = value_arg(agent, args)?;
    if !enabled(agent, &name)? {
        return Ok(Value::FALSE);
    }
    match name.as_str() {
        "defaultparagraphseparator" => {
            let text = String::from_utf16_lossy(&value).to_ascii_lowercase();
            let p = match text.as_str() {
                "p" => true,
                "div" => false,
                _ => return Ok(Value::FALSE),
            };
            with_page(agent, |_, page| {
                page.editing.paragraph_p.set(p);
                Ok(())
            })?;
            return Ok(Value::TRUE);
        }
        "stylewithcss" => {
            let on = String::from_utf16_lossy(&value).eq_ignore_ascii_case("true");
            with_page(agent, |_, page| {
                page.editing.style_with_css.set(on);
                Ok(())
            })?;
            return Ok(Value::TRUE);
        }
        "selectall" => {
            select_all(agent)?;
            return Ok(Value::TRUE);
        }
        _ => {}
    }
    let Some((host, mode)) = active_host(agent)? else {
        return Ok(Value::FALSE);
    };
    let done = run(agent, host, mode, &name, &value)?;
    Ok(Value::boolean(done))
}

fn select_all(agent: &mut Agent) -> JsResult<()> {
    if let Some((host, _)) = active_host(agent)? {
        let (start, end) = read_doc(agent, host, |d| {
            (ops::start_of(d, host), ops::end_of(d, host))
        })?;
        return selection::select(agent, start, end, Direction::Forwards);
    }
    let body = with_page(agent, |agent, page| {
        page.read(agent, page.main, |_, d| {
            let element = d.children(d.root()).ok().and_then(|mut c| {
                c.find(|&n| {
                    matches!(
                        d.node(n).map(|n| n.kind()),
                        Ok(rustic_dom::NodeKind::Element(_))
                    )
                })
            });
            Ok(element.map(|e| {
                ops::children(d, e)
                    .into_iter()
                    .find(|&c| ops::html_name(d, c) == Some("body"))
                    .unwrap_or(e)
            }))
        })
    })?;
    if let Some(body) = body {
        let count = read_doc(agent, body, |d| ops::len(d, body))?;
        selection::select(
            agent,
            BoundaryPoint {
                node: body,
                offset: 0,
            },
            BoundaryPoint {
                node: body,
                offset: count,
            },
            Direction::Forwards,
        )?;
    }
    Ok(())
}

/// Fire `input` with `input_type` at `host`.
fn fire_input(
    agent: &mut Agent,
    host: NodeId,
    input_type: &str,
    data: Option<&[u16]>,
) -> JsResult<()> {
    if input_type.is_empty() {
        return Ok(());
    }
    let target = wrap_node(agent, host)?;
    with_root(agent, target, |agent| {
        let event = input_event(agent, "input", input_type, data, false)?;
        fire_trusted(agent, target, event).map(drop)
    })
}

fn input_type(name: &str) -> &'static str {
    COMMANDS
        .iter()
        .find(|(command, _)| *command == name)
        .map_or("", |(_, kind)| kind)
}

/// Run a command in `host`; whether it did anything.
fn run(agent: &mut Agent, host: NodeId, mode: Mode, name: &str, value: &[u16]) -> JsResult<bool> {
    let kind = input_type(name);
    let separator = with_page(agent, |_, page| Ok(page.editing.separator()))?;
    let rich = mode == Mode::Rich;
    let changed = match name {
        "undo" => return history(agent, host, true, false),
        "redo" => return history(agent, host, false, false),
        "inserttext" => {
            let text = value.to_vec();
            apply(agent, host, move |d, h, s, e| {
                super::replace_selection_with_text(d, h, s, e, &text)
            })?
        }
        "delete" | "forwarddelete" => {
            let forward = name == "forwarddelete";
            apply(agent, host, move |d, h, s, e| {
                if s != e {
                    ops::delete_range(d, h, s, e)
                } else if forward {
                    ops::delete_forward(d, h, s, ops::CaretUnit::Character)
                } else {
                    ops::delete_backward(d, h, s, ops::CaretUnit::Character)
                }
            })?
        }
        "insertparagraph" if rich => apply(agent, host, move |d, h, s, e| {
            let caret = ops::delete_range(d, h, s, e)?;
            ops::insert_paragraph(d, h, caret, separator)
        })?,
        "insertlinebreak" | "insertparagraph" => {
            if rich {
                apply(agent, host, |d, h, s, e| {
                    let caret = ops::delete_range(d, h, s, e)?;
                    ops::insert_line_break(d, h, caret)
                })?
            } else {
                apply(agent, host, |d, h, s, e| {
                    super::replace_selection_with_text(d, h, s, e, &[0x0A])
                })?
            }
        }
        _ if !rich => false,
        "inserthtml" => {
            let markup = value.to_vec();
            super::super::dom_parsing::insert_html(agent, host, &markup)?
        }
        "inserthorizontalrule" => insert_element(agent, host, "hr", &[])?,
        "insertimage" => {
            if value.is_empty() {
                return Ok(false);
            }
            insert_element(agent, host, "img", &[("src", value)])?
        }
        "createlink" => {
            if value.is_empty() {
                return Ok(false);
            }
            let href = value.to_vec();
            format(agent, host, Format::Link(href))?
        }
        "unlink" => format(agent, host, Format::Remove(&["a"]))?,
        "removeformat" => format(agent, host, Format::Remove(FORMATTING))?,
        "forecolor" => format(agent, host, Format::Font("color", value.to_vec()))?,
        "fontname" => format(agent, host, Format::Font("face", value.to_vec()))?,
        "fontsize" => format(agent, host, Format::Font("size", value.to_vec()))?,
        "backcolor" | "hilitecolor" => {
            let mut style: Vec<u16> = "background-color: ".encode_utf16().collect();
            style.extend_from_slice(value);
            format(agent, host, Format::Span(style))?
        }
        "formatblock" => {
            let text = String::from_utf16_lossy(value).to_ascii_lowercase();
            let tag = text
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned();
            const BLOCK_TAGS: &[&str] = &[
                "address",
                "article",
                "aside",
                "blockquote",
                "dd",
                "div",
                "dl",
                "dt",
                "footer",
                "h1",
                "h2",
                "h3",
                "h4",
                "h5",
                "h6",
                "header",
                "hgroup",
                "main",
                "nav",
                "p",
                "pre",
                "section",
            ];
            if !BLOCK_TAGS.contains(&tag.as_str()) {
                return Ok(false);
            }
            let tag: &'static str = BLOCK_TAGS
                .iter()
                .copied()
                .find(|t| *t == tag)
                .unwrap_or("div");
            apply(agent, host, move |d, h, s, e| {
                let block = paragraph(d, h, s, separator)?;
                let renamed = rename(d, block, tag)?;
                let _ = e;
                Ok(ops::end_of(d, renamed))
            })?
        }
        "insertorderedlist" | "insertunorderedlist" => {
            let list = if name == "insertorderedlist" {
                "ol"
            } else {
                "ul"
            };
            apply(agent, host, move |d, h, s, _| {
                toggle_list(d, h, s, list, separator)
            })?
        }
        "indent" => apply(agent, host, move |d, h, s, _| {
            let block = paragraph(d, h, s, separator)?;
            let quote = d.create_element(QualifiedName::html("blockquote")?)?;
            let up = ops::parent(d, block).ok_or(DomError::InvalidHierarchy)?;
            d.insert_before(up, quote, Some(block))?;
            d.append_child(quote, block)?;
            Ok(ops::end_of(d, block))
        })?,
        "outdent" => apply(agent, host, |d, h, s, _| {
            let mut at = Some(s.node);
            while let Some(node) = at {
                if node == h {
                    break;
                }
                if ops::html_name(d, node) == Some("blockquote") {
                    let up = ops::parent(d, node).ok_or(DomError::InvalidHierarchy)?;
                    for child in ops::children(d, node) {
                        d.insert_before(up, child, Some(node))?;
                    }
                    d.detach(node)?;
                    break;
                }
                at = ops::parent(d, node);
            }
            Ok(s)
        })?,
        _ if name.starts_with("justify") => {
            let align = match name {
                "justifycenter" => "center",
                "justifyright" => "right",
                "justifyfull" => "justify",
                _ => "left",
            };
            apply(agent, host, move |d, h, s, _| {
                let block = paragraph(d, h, s, separator)?;
                set_alignment(d, block, align)?;
                Ok(s)
            })?
        }
        name if inline_tags(name).is_some() => {
            let tags = inline_tags(name).unwrap_or(&[]);
            if has_style(agent, host, tags)? {
                format(agent, host, Format::Remove(tags))?
            } else {
                format(agent, host, Format::Wrap(tags[0], Vec::new()))?
            }
        }
        _ => false,
    };
    if changed {
        fire_input(agent, host, kind, None)?;
    }
    Ok(changed)
}

/// Undo or redo in `host`; with `user`, a cancelable `beforeinput` first.
pub(crate) fn history(
    agent: &mut Agent,
    host: NodeId,
    undo_step: bool,
    user: bool,
) -> JsResult<bool> {
    let kind = if undo_step {
        "historyUndo"
    } else {
        "historyRedo"
    };
    let available = with_page(agent, |_, page| {
        Ok(page.editing.history.borrow().can(host, undo_step))
    })?;
    if !available {
        return Ok(user);
    }
    if user {
        let target = wrap_node(agent, host)?;
        let go = with_root(agent, target, |agent| {
            let event = input_event(agent, "beforeinput", kind, None, false)?;
            fire_trusted(agent, target, event)
        })?;
        if !go {
            return Ok(true);
        }
    }
    let Some((start, end)) = undo::step(agent, host, undo_step)? else {
        return Ok(user);
    };
    selection::select(agent, start, end, Direction::Forwards)?;
    fire_input(agent, host, kind, None)?;
    Ok(true)
}

/// Ctrl+B/I/U: toggle with `beforeinput` first.
pub(crate) fn user_format(agent: &mut Agent, host: NodeId, command: &str) -> JsResult<bool> {
    let kind = input_type(command);
    let target = wrap_node(agent, host)?;
    let go = with_root(agent, target, |agent| {
        let event = input_event(agent, "beforeinput", kind, None, false)?;
        fire_trusted(agent, target, event)
    })?;
    if go {
        run(agent, host, Mode::Rich, command, &[])?;
    }
    Ok(true)
}

/// Selected non-empty text nodes inside `host`, in tree order.
fn selected_texts(
    document: &Document,
    host: NodeId,
    start: BoundaryPoint,
    end: BoundaryPoint,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    let Ok(walk) = document.walk(host) else {
        return out;
    };
    for (id, _) in walk {
        if !ops::is_text(document, id) || ops::len(document, id) == 0 {
            continue;
        }
        let length = ops::len(document, id);
        let node_start = BoundaryPoint {
            node: id,
            offset: 0,
        };
        let node_end = BoundaryPoint {
            node: id,
            offset: length,
        };
        use std::cmp::Ordering::{Greater, Less};
        let begins_before_end = super::super::ranges::position(document, node_start, end) == Less;
        let ends_after_start = super::super::ranges::position(document, node_end, start) == Greater;
        let collapsed_inside = start == end && id == start.node;
        if begins_before_end && ends_after_start || collapsed_inside {
            out.push(id);
        }
    }
    out
}

fn has_ancestor(document: &Document, host: NodeId, node: NodeId, tags: &[&str]) -> Option<NodeId> {
    let mut at = ops::parent(document, node);
    while let Some(id) = at {
        if !document.is_inclusive_descendant(id, host) {
            return None;
        }
        if ops::html_name(document, id).is_some_and(|name| tags.contains(&name)) {
            return Some(id);
        }
        if id == host {
            return None;
        }
        at = ops::parent(document, id);
    }
    None
}

/// (selected texts with the style, without it).
fn selected_texts_state(
    agent: &mut Agent,
    host: NodeId,
    tags: &[&str],
) -> JsResult<(usize, usize)> {
    let Some((start, end)) = selection_in(agent, host)? else {
        return Ok((0, 0));
    };
    read_doc(agent, host, |d| {
        let texts = selected_texts(d, host, start, end);
        let with = texts
            .iter()
            .filter(|&&t| has_ancestor(d, host, t, tags).is_some())
            .count();
        (with, texts.len() - with)
    })
}

/// Whether the selection has the inline style (all its text, or the
/// caret's position).
fn has_style(agent: &mut Agent, host: NodeId, tags: &[&str]) -> JsResult<bool> {
    let Some((start, end)) = selection_in(agent, host)? else {
        return Ok(false);
    };
    if start == end {
        return read_doc(agent, host, |d| {
            let node = if ops::is_text(d, start.node) {
                start.node
            } else {
                ops::children(d, start.node)
                    .get(start.offset.saturating_sub(1) as usize)
                    .copied()
                    .unwrap_or(start.node)
            };
            has_ancestor(d, host, node, tags).is_some()
                || ops::html_name(d, node).is_some_and(|n| tags.contains(&n))
        });
    }
    let (with, without) = selected_texts_state(agent, host, tags)?;
    Ok(with > 0 && without == 0)
}

enum Format<'a> {
    /// Wrap selected text in a new element with attributes.
    Wrap(&'static str, Vec<(&'static str, Vec<u16>)>),
    /// A link to the URL.
    Link(Vec<u16>),
    /// A `<font>` with one attribute.
    Font(&'static str, Vec<u16>),
    /// A `<span style>`.
    Span(Vec<u16>),
    /// Unwrap these elements around selected text.
    Remove(&'a [&'a str]),
}

/// Split text nodes at the selection's ends; the new (start, end).
fn split_ends(
    document: &mut Document,
    start: BoundaryPoint,
    end: BoundaryPoint,
) -> Result<(BoundaryPoint, BoundaryPoint), DomError> {
    let mut start = start;
    let mut end = end;
    if ops::is_text(document, end.node)
        && end.offset > 0
        && end.offset < ops::len(document, end.node)
    {
        document.split_text_with_preflight(end.node, end.offset as usize, |_, n| Ok(n))?;
    }
    if ops::is_text(document, start.node)
        && start.offset > 0
        && start.offset < ops::len(document, start.node)
    {
        let new =
            document.split_text_with_preflight(start.node, start.offset as usize, |_, n| Ok(n))?;
        if end.node == start.node {
            end = BoundaryPoint {
                node: new,
                offset: end.offset - start.offset,
            };
        }
        start = BoundaryPoint {
            node: new,
            offset: 0,
        };
    }
    Ok((start, end))
}

/// Apply or remove inline formatting on the selection in `host`.
fn format(agent: &mut Agent, host: NodeId, format: Format<'_>) -> JsResult<bool> {
    let Some((start, end)) = selection_in(agent, host)? else {
        return Ok(false);
    };
    if start == end {
        // A collapsed selection has no text to format (TD-232: no pending
        // style for the next typed text).
        return Ok(false);
    }
    undo::record(agent, host, start, end)?;
    let range = with_page(agent, |agent, page| {
        page.write(agent, page.main, |agent, document| {
            apply_format(document, host, start, end, &format)
                .map_err(|error| super::super::dom_exception::from_dom_error(agent, error))
        })
    })?;
    if let Some((first, last)) = range {
        selection::select(agent, first, last, Direction::Forwards)?;
    }
    Ok(true)
}

fn apply_format(
    document: &mut Document,
    host: NodeId,
    start: BoundaryPoint,
    end: BoundaryPoint,
    format: &Format<'_>,
) -> Result<Option<(BoundaryPoint, BoundaryPoint)>, DomError> {
    let (start, end) = split_ends(document, start, end)?;
    let texts = selected_texts(document, host, start, end);
    match format {
        Format::Remove(tags) => {
            for &text in &texts {
                for _ in 0..64 {
                    let Some(element) = has_ancestor(document, host, text, tags) else {
                        break;
                    };
                    isolate_and_unwrap(document, element, text)?;
                }
            }
        }
        _ => {
            let (tag, attributes): (&str, Vec<(&str, Vec<u16>)>) = match format {
                Format::Wrap(tag, attributes) => (tag, attributes.clone()),
                Format::Link(href) => ("a", vec![("href", href.clone())]),
                Format::Font(name, value) => ("font", vec![(name, value.clone())]),
                Format::Span(style) => ("span", vec![("style", style.clone())]),
                Format::Remove(_) => unreachable!("handled above"),
            };
            if tag == "a" {
                // A new link replaces links around the text.
                for &text in &texts {
                    for _ in 0..64 {
                        let Some(element) = has_ancestor(document, host, text, &["a"]) else {
                            break;
                        };
                        isolate_and_unwrap(document, element, text)?;
                    }
                }
            }
            let mut previous: Option<NodeId> = None;
            for &text in &texts {
                if matches!(format, Format::Wrap(..))
                    && has_ancestor(document, host, text, &[tag]).is_some()
                {
                    previous = None;
                    continue;
                }
                let sibling = document.node(text)?.previous_sibling();
                if let Some(wrapper) = previous.filter(|&p| sibling == Some(p)) {
                    document.append_child(wrapper, text)?;
                    continue;
                }
                let wrapper = document.create_element(QualifiedName::html(tag)?)?;
                for (name, value) in &attributes {
                    document.set_attribute(
                        wrapper,
                        QualifiedName::from_parsed(None, None, name)?,
                        DomString::from_units(value.clone()),
                    )?;
                }
                let up = ops::parent(document, text).ok_or(DomError::InvalidHierarchy)?;
                document.insert_before(up, wrapper, Some(text))?;
                document.append_child(wrapper, text)?;
                previous = Some(wrapper);
            }
        }
    }
    let (Some(&first), Some(&last)) = (texts.first(), texts.last()) else {
        return Ok(None);
    };
    Ok(Some((
        BoundaryPoint {
            node: first,
            offset: 0,
        },
        BoundaryPoint {
            node: last,
            offset: ops::len(document, last),
        },
    )))
}

/// Whether anything follows (or precedes) `node` inside `ancestor`.
fn has_sibling_within(document: &Document, ancestor: NodeId, node: NodeId, after: bool) -> bool {
    let mut at = node;
    while at != ancestor {
        let Ok(current) = document.node(at) else {
            return false;
        };
        let sibling = if after {
            current.next_sibling()
        } else {
            current.previous_sibling()
        };
        if sibling.is_some() {
            return true;
        }
        match current.parent() {
            Some(up) => at = up,
            None => return false,
        }
    }
    false
}

/// Split `element` so that `text` sits alone in a copy of it, then unwrap
/// that copy.
fn isolate_and_unwrap(
    document: &mut Document,
    element: NodeId,
    text: NodeId,
) -> Result<(), DomError> {
    if has_sibling_within(document, element, text, true) {
        let point = BoundaryPoint {
            node: ops::parent(document, text).ok_or(DomError::InvalidHierarchy)?,
            offset: ops::index(document, text) + 1,
        };
        ops::split_subtree(document, element, point)?;
    }
    let target = if has_sibling_within(document, element, text, false) {
        let point = BoundaryPoint {
            node: ops::parent(document, text).ok_or(DomError::InvalidHierarchy)?,
            offset: ops::index(document, text),
        };
        ops::split_subtree(document, element, point)?
    } else {
        element
    };
    let up = ops::parent(document, target).ok_or(DomError::InvalidHierarchy)?;
    for child in ops::children(document, target) {
        document.insert_before(up, child, Some(target))?;
    }
    document.detach(target)
}

/// Insert a new element at the selection (replacing it); the caret after.
fn insert_element(
    agent: &mut Agent,
    host: NodeId,
    tag: &'static str,
    attributes: &[(&'static str, &[u16])],
) -> JsResult<bool> {
    let attributes: Vec<(&'static str, Vec<u16>)> =
        attributes.iter().map(|(n, v)| (*n, v.to_vec())).collect();
    apply(agent, host, move |d, h, s, e| {
        let caret = ops::delete_range(d, h, s, e)?;
        let element = d.create_element(QualifiedName::html(tag)?)?;
        for (name, value) in &attributes {
            d.set_attribute(
                element,
                QualifiedName::from_parsed(None, None, name)?,
                DomString::from_units(value.clone()),
            )?;
        }
        insert_node_at(d, caret, element)
    })
}

/// Insert `node` at `caret` (splitting text); the point after it.
pub(crate) fn insert_node_at(
    document: &mut Document,
    caret: BoundaryPoint,
    node: NodeId,
) -> Result<BoundaryPoint, DomError> {
    let at = if ops::is_text(document, caret.node) {
        let text = caret.node;
        let up = ops::parent(document, text).ok_or(DomError::InvalidHierarchy)?;
        if caret.offset == 0 {
            BoundaryPoint {
                node: up,
                offset: ops::index(document, text),
            }
        } else {
            if caret.offset < ops::len(document, text) {
                document.split_text_with_preflight(text, caret.offset as usize, |_, n| Ok(n))?;
            }
            BoundaryPoint {
                node: up,
                offset: ops::index(document, text) + 1,
            }
        }
    } else {
        caret
    };
    let reference = ops::children(document, at.node)
        .get(at.offset as usize)
        .copied();
    let last = if matches!(
        document.node(node)?.kind(),
        rustic_dom::NodeKind::DocumentFragment
    ) {
        ops::children(document, node).last().copied()
    } else {
        Some(node)
    };
    document.insert_before(at.node, node, reference)?;
    let Some(last) = last else {
        return Ok(at);
    };
    Ok(BoundaryPoint {
        node: ops::parent(document, last).ok_or(DomError::InvalidHierarchy)?,
        offset: ops::index(document, last) + 1,
    })
}

/// The paragraph block at `point`: its splittable block, or a new
/// `separator` element wrapping the inline run when it has none.
fn paragraph(
    document: &mut Document,
    host: NodeId,
    point: BoundaryPoint,
    separator: &str,
) -> Result<NodeId, DomError> {
    let block = ops::block_of(document, host, point);
    if block != host
        && ops::html_name(document, block).is_some_and(|n| n != "li" && n != "td" && n != "th")
    {
        return Ok(block);
    }
    // Wrap the inline run around the point.
    let caret = ops::wrap_run(document, block, point, separator)?;
    Ok(caret)
}

/// Replace `block` with a `tag` element holding its children.
fn rename(document: &mut Document, block: NodeId, tag: &str) -> Result<NodeId, DomError> {
    if ops::html_name(document, block) == Some(tag) {
        return Ok(block);
    }
    let new = document.create_element(QualifiedName::html(tag)?)?;
    let up = ops::parent(document, block).ok_or(DomError::InvalidHierarchy)?;
    document.insert_before(up, new, Some(block))?;
    for child in ops::children(document, block) {
        document.append_child(new, child)?;
    }
    document.detach(block)?;
    Ok(new)
}

/// The `li` of a `list` element around `point` in `host`.
fn list_item(
    document: &Document,
    host: NodeId,
    point: BoundaryPoint,
    list: &str,
) -> Option<NodeId> {
    let mut at = Some(point.node);
    while let Some(node) = at {
        if node == host {
            return None;
        }
        if ops::html_name(document, node) == Some("li") {
            let parent = ops::parent(document, node)?;
            return (ops::html_name(document, parent) == Some(list)).then_some(node);
        }
        at = ops::parent(document, node);
    }
    None
}

fn toggle_list(
    document: &mut Document,
    host: NodeId,
    point: BoundaryPoint,
    list: &str,
    separator: &str,
) -> Result<BoundaryPoint, DomError> {
    if let Some(item) = list_item(document, host, point, list) {
        // Leave the list: the item becomes a paragraph after the list part
        // before it.
        let parent = ops::parent(document, item).ok_or(DomError::InvalidHierarchy)?;
        let after_item = ops::index(document, item) + 1;
        let tail = if after_item < ops::len(document, parent) {
            Some(ops::split_subtree(
                document,
                parent,
                BoundaryPoint {
                    node: parent,
                    offset: after_item,
                },
            )?)
        } else {
            None
        };
        let up = ops::parent(document, parent).ok_or(DomError::InvalidHierarchy)?;
        let reference = document.node(parent)?.next_sibling();
        let paragraph = rename(document, item, separator)?;
        document.insert_before(up, paragraph, reference.or(tail))?;
        if ops::len(document, parent) == 0 {
            document.detach(parent)?;
        }
        return Ok(ops::end_of(document, paragraph));
    }
    let block = paragraph(document, host, point, separator)?;
    let up = ops::parent(document, block).ok_or(DomError::InvalidHierarchy)?;
    let previous = document.node(block)?.previous_sibling();
    let container = match previous.filter(|&p| ops::html_name(document, p) == Some(list)) {
        Some(existing) => existing,
        None => {
            let container = document.create_element(QualifiedName::html(list)?)?;
            document.insert_before(up, container, Some(block))?;
            container
        }
    };
    let item = rename(document, block, "li")?;
    document.append_child(container, item)?;
    Ok(ops::end_of(document, item))
}

fn set_alignment(document: &mut Document, block: NodeId, align: &str) -> Result<(), DomError> {
    let current = match document.node(block)?.kind() {
        rustic_dom::NodeKind::Element(element) => element
            .attributes()
            .iter()
            .find(|a| a.name().namespace().is_none() && a.name().local() == "style")
            .map(|a| String::from_utf16_lossy(a.value().as_units()))
            .unwrap_or_default(),
        _ => return Ok(()),
    };
    let mut declarations: Vec<String> = current
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty() && !d.to_ascii_lowercase().starts_with("text-align"))
        .map(str::to_owned)
        .collect();
    declarations.push(format!("text-align: {align}"));
    let value: Vec<u16> = (declarations.join("; ") + ";").encode_utf16().collect();
    document.set_attribute(
        block,
        QualifiedName::from_parsed(None, None, "style")?,
        DomString::from_units(value),
    )?;
    Ok(())
}

fn block_alignment(agent: &mut Agent, host: NodeId) -> JsResult<String> {
    let Some((start, _)) = selection_in(agent, host)? else {
        return Ok(String::new());
    };
    read_doc(agent, host, |d| {
        let mut at = Some(ops::block_of(d, host, start));
        while let Some(node) = at {
            if let Ok(rustic_dom::NodeKind::Element(element)) = d.node(node).map(|n| n.kind()) {
                let style = element
                    .attributes()
                    .iter()
                    .find(|a| a.name().namespace().is_none() && a.name().local() == "style")
                    .map(|a| String::from_utf16_lossy(a.value().as_units()).to_ascii_lowercase());
                if let Some(value) = style.and_then(|s| {
                    s.split(';').find_map(|d| {
                        d.trim()
                            .strip_prefix("text-align")
                            .map(|v| v.trim_start_matches([':', ' ']).trim().to_owned())
                    })
                }) {
                    return value;
                }
            }
            if node == host {
                break;
            }
            at = ops::parent(d, node);
        }
        "left".to_owned()
    })
}
