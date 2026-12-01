//! Document-level editing algorithms for editing hosts: caret movement,
//! text insertion, deletion and block joins, paragraph and line breaks,
//! and splitting a subtree at a boundary point.
//!
//! Everything here works on one [`Document`] with no script in between,
//! inside one editing host, and returns the caret position the operation
//! leaves. The model follows what Blink, Gecko and WebKit agree on for
//! simple editing (W3C Editing Explainer, execCommand draft 2024): text is
//! edited in place, a caret at a block boundary joins the blocks, Enter
//! splits the enclosing block, and a `<br>` that is the last thing in a
//! block is a placeholder that keeps an empty line visible. Blocks are
//! decided from element names, not computed `display` (TD-230).

use rustic_dom::{BoundaryPoint, Document, DomError, DomString, HTML_NAMESPACE, NodeId, NodeKind};

/// Elements treated as blocks for caret movement and joins.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "details",
    "dialog",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

/// Blocks Enter splits; other blocks (cells, lists, sections) get a new
/// paragraph inside them instead.
const SPLITTABLE: &[&str] = &[
    "address",
    "blockquote",
    "dd",
    "div",
    "dt",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "li",
    "p",
    "pre",
];

/// Elements the caret steps over as one unit.
const ATOMS: &[&str] = &[
    "br", "img", "hr", "input", "select", "textarea", "button", "video", "audio", "canvas",
    "iframe", "object", "embed", "svg", "math", "meter", "progress", "wbr",
];

pub(crate) fn html_name(document: &Document, node: NodeId) -> Option<&str> {
    match document.node(node).ok()?.kind() {
        NodeKind::Element(element) if element.name().namespace() == Some(HTML_NAMESPACE) => {
            Some(element.name().local())
        }
        NodeKind::Element(element) => Some(element.name().local()),
        _ => None,
    }
}

pub(crate) fn is_block(document: &Document, node: NodeId) -> bool {
    html_name(document, node).is_some_and(|name| BLOCKS.contains(&name))
}

fn is_atom(document: &Document, node: NodeId) -> bool {
    html_name(document, node).is_some_and(|name| ATOMS.contains(&name))
}

pub(crate) fn is_text(document: &Document, node: NodeId) -> bool {
    matches!(
        document.node(node).map(|n| n.kind()),
        Ok(NodeKind::Text(_) | NodeKind::CdataSection(_))
    )
}

fn is_element(document: &Document, node: NodeId) -> bool {
    matches!(
        document.node(node).map(|n| n.kind()),
        Ok(NodeKind::Element(_))
    )
}

pub(crate) fn parent(document: &Document, node: NodeId) -> Option<NodeId> {
    document.node(node).ok().and_then(|n| n.parent())
}

pub(crate) fn children(document: &Document, node: NodeId) -> Vec<NodeId> {
    document
        .children(node)
        .map(|c| c.collect())
        .unwrap_or_default()
}

fn child_at(document: &Document, node: NodeId, index: u32) -> Option<NodeId> {
    document.children(node).ok()?.nth(index as usize)
}

pub(crate) fn len(document: &Document, node: NodeId) -> u32 {
    u32::try_from(document.node_length(node).unwrap_or(0)).unwrap_or(u32::MAX)
}

pub(crate) fn index(document: &Document, node: NodeId) -> u32 {
    u32::try_from(document.index_of(node).unwrap_or(0)).unwrap_or(u32::MAX)
}

fn units(document: &Document, node: NodeId) -> &[u16] {
    document
        .character_data(node)
        .map(|d| d.as_units())
        .unwrap_or(&[])
}

/// The point after `node` in its parent.
fn after(document: &Document, node: NodeId) -> Option<BoundaryPoint> {
    Some(BoundaryPoint {
        node: parent(document, node)?,
        offset: index(document, node) + 1,
    })
}

/// The point before `node` in its parent.
fn before(document: &Document, node: NodeId) -> Option<BoundaryPoint> {
    Some(BoundaryPoint {
        node: parent(document, node)?,
        offset: index(document, node),
    })
}

fn next_unit(text: &[u16], at: usize) -> usize {
    let high = |u: u16| (0xD800..0xDC00).contains(&u);
    let low = |u: u16| (0xDC00..0xE000).contains(&u);
    if at + 1 < text.len() && high(text[at]) && low(text[at + 1]) {
        at + 2
    } else {
        (at + 1).min(text.len())
    }
}

fn previous_unit(text: &[u16], at: usize) -> usize {
    let high = |u: u16| (0xD800..0xDC00).contains(&u);
    let low = |u: u16| (0xDC00..0xE000).contains(&u);
    if at >= 2 && low(text[at - 1]) && high(text[at - 2]) {
        at - 2
    } else {
        at.saturating_sub(1)
    }
}

/// Whether `br` is a placeholder: the last child of a block, with nothing
/// after it inside the block. It keeps an empty line visible and the caret
/// does not step over it.
fn is_placeholder(document: &Document, br: NodeId, host: NodeId) -> bool {
    if html_name(document, br) != Some("br") {
        return false;
    }
    let mut at = br;
    loop {
        let Some(node) = document.node(at).ok() else {
            return false;
        };
        if node.next_sibling().is_some() {
            return false;
        }
        let Some(up) = node.parent() else {
            return false;
        };
        if up == host || is_block(document, up) {
            return true;
        }
        at = up;
    }
}

/// The nearest block containing `point` inside `host`, or `host`.
pub(crate) fn block_of(document: &Document, host: NodeId, point: BoundaryPoint) -> NodeId {
    let mut at = if is_text(document, point.node) {
        parent(document, point.node).unwrap_or(host)
    } else {
        point.node
    };
    while at != host {
        if is_block(document, at) {
            return at;
        }
        match parent(document, at) {
            Some(up) => at = up,
            None => return host,
        }
    }
    host
}

/// How far the caret moves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaretUnit {
    /// One code point, `<br>` or replaced element.
    Character,
    /// To the next word boundary.
    Word,
    /// To the start or end of the enclosing block.
    Block,
    /// To the start or end of the editing host.
    Document,
}

/// One step forward from `point` inside `host`: past one code point or
/// atom, or across one block boundary.
pub(crate) fn step_forward(
    document: &Document,
    host: NodeId,
    point: BoundaryPoint,
) -> Option<BoundaryPoint> {
    let mut at = point;
    let mut crossed = false;
    // Bounded by the host's size: every iteration moves the cursor.
    for _ in 0..document.node_count().saturating_mul(3).saturating_add(8) {
        if is_text(document, at.node) {
            let text = units(document, at.node);
            if (at.offset as usize) < text.len() {
                if crossed {
                    return Some(at);
                }
                let next = next_unit(text, at.offset as usize);
                return Some(BoundaryPoint {
                    node: at.node,
                    offset: next as u32,
                });
            }
            if at.node == host {
                return None;
            }
            at = after(document, at.node)?;
            continue;
        }
        match child_at(document, at.node, at.offset) {
            Some(child) if is_text(document, child) => {
                if len(document, child) == 0 {
                    at.offset += 1;
                } else {
                    at = BoundaryPoint {
                        node: child,
                        offset: 0,
                    };
                }
            }
            Some(child) if is_atom(document, child) => {
                if crossed {
                    return Some(at);
                }
                if is_placeholder(document, child, host) {
                    at.offset += 1;
                    continue;
                }
                return Some(BoundaryPoint {
                    node: at.node,
                    offset: at.offset + 1,
                });
            }
            Some(child) if is_element(document, child) => {
                if is_block(document, child) {
                    crossed = true;
                }
                at = BoundaryPoint {
                    node: child,
                    offset: 0,
                };
            }
            Some(_) => at.offset += 1,
            None => {
                if at.node == host {
                    // The host's edges are not further positions.
                    return None;
                }
                if is_block(document, at.node) {
                    crossed = true;
                }
                at = after(document, at.node)?;
            }
        }
    }
    None
}

/// One step backward from `point` inside `host`.
pub(crate) fn step_backward(
    document: &Document,
    host: NodeId,
    point: BoundaryPoint,
) -> Option<BoundaryPoint> {
    let mut at = point;
    let mut crossed = false;
    for _ in 0..document.node_count().saturating_mul(3).saturating_add(8) {
        if is_text(document, at.node) {
            let text = units(document, at.node);
            if at.offset > 0 {
                if crossed {
                    return Some(at);
                }
                let previous = previous_unit(text, (at.offset as usize).min(text.len()));
                return Some(BoundaryPoint {
                    node: at.node,
                    offset: previous as u32,
                });
            }
            if at.node == host {
                return None;
            }
            at = before(document, at.node)?;
            continue;
        }
        let child = at
            .offset
            .checked_sub(1)
            .and_then(|i| child_at(document, at.node, i));
        match child {
            Some(child) if is_text(document, child) => {
                if len(document, child) == 0 {
                    at.offset -= 1;
                } else {
                    at = BoundaryPoint {
                        node: child,
                        offset: len(document, child),
                    };
                }
            }
            Some(child) if is_atom(document, child) => {
                if is_placeholder(document, child, host) {
                    at.offset -= 1;
                    continue;
                }
                if crossed {
                    return Some(at);
                }
                return Some(BoundaryPoint {
                    node: at.node,
                    offset: at.offset - 1,
                });
            }
            Some(child) if is_element(document, child) => {
                if is_block(document, child) {
                    crossed = true;
                }
                at = BoundaryPoint {
                    node: child,
                    offset: len(document, child),
                };
            }
            Some(_) => at.offset -= 1,
            None => {
                if at.node == host {
                    // The host's edges are not further positions.
                    return None;
                }
                if is_block(document, at.node) {
                    crossed = true;
                }
                at = before(document, at.node)?;
            }
        }
    }
    None
}

fn is_space(unit: u16) -> bool {
    matches!(unit, 0x20 | 0x09 | 0x0A | 0x0C | 0x0D | 0xA0)
}

/// The code unit just after (forward) or before `point`, when it is text.
fn unit_at(document: &Document, point: BoundaryPoint, forward: bool) -> Option<u16> {
    if !is_text(document, point.node) {
        return None;
    }
    let text = units(document, point.node);
    if forward {
        text.get(point.offset as usize).copied()
    } else {
        (point.offset as usize)
            .checked_sub(1)
            .and_then(|i| text.get(i).copied())
    }
}

/// Where the caret goes from `point` by `unit` in one direction.
pub(crate) fn move_point(
    document: &Document,
    host: NodeId,
    point: BoundaryPoint,
    forward: bool,
    unit: CaretUnit,
) -> BoundaryPoint {
    let step = |p| {
        if forward {
            step_forward(document, host, p)
        } else {
            step_backward(document, host, p)
        }
    };
    match unit {
        CaretUnit::Character => step(point).unwrap_or(point),
        CaretUnit::Word => {
            // Cross spaces, then a run of non-spaces; stop before the
            // space that ends the run, or at a block boundary.
            let mut at = point;
            let block = block_of(document, host, point);
            let mut seen_word = false;
            for _ in 0..4096 {
                let Some(next) = step(at) else {
                    break;
                };
                if block_of(document, host, next) != block {
                    if !seen_word {
                        at = next;
                    }
                    break;
                }
                // The code unit the step crossed.
                let crossed = unit_at(document, next, !forward);
                if let Some(unit) = crossed {
                    if is_space(unit) && seen_word {
                        break;
                    }
                    if !is_space(unit) {
                        seen_word = true;
                    }
                } else if seen_word {
                    break;
                }
                at = next;
            }
            at
        }
        CaretUnit::Block => {
            let block = block_of(document, host, point);
            let mut at = point;
            for _ in 0..65_536 {
                let Some(next) = step(at) else {
                    break;
                };
                if block_of(document, host, next) != block {
                    break;
                }
                at = next;
            }
            at
        }
        CaretUnit::Document => {
            if forward {
                end_of(document, host)
            } else {
                start_of(document, host)
            }
        }
    }
}

/// The first caret position of `host`'s content.
pub(crate) fn start_of(document: &Document, host: NodeId) -> BoundaryPoint {
    let mut at = BoundaryPoint {
        node: host,
        offset: 0,
    };
    // Descend into leading elements and text, the canonical position.
    for _ in 0..4096 {
        match child_at(document, at.node, at.offset) {
            Some(child) if is_text(document, child) => {
                return BoundaryPoint {
                    node: child,
                    offset: 0,
                };
            }
            Some(child) if is_element(document, child) && !is_atom(document, child) => {
                at = BoundaryPoint {
                    node: child,
                    offset: 0,
                };
            }
            _ => return at,
        }
    }
    at
}

/// The last caret position of `host`'s content.
pub(crate) fn end_of(document: &Document, host: NodeId) -> BoundaryPoint {
    let mut at = BoundaryPoint {
        node: host,
        offset: len(document, host),
    };
    for _ in 0..4096 {
        let child = at
            .offset
            .checked_sub(1)
            .and_then(|i| child_at(document, at.node, i));
        match child {
            Some(child) if is_text(document, child) => {
                return BoundaryPoint {
                    node: child,
                    offset: len(document, child),
                };
            }
            Some(child) if is_placeholder(document, child, host) => {
                return BoundaryPoint {
                    node: at.node,
                    offset: at.offset - 1,
                };
            }
            Some(child) if is_element(document, child) && !is_atom(document, child) => {
                at = BoundaryPoint {
                    node: child,
                    offset: len(document, child),
                };
            }
            _ => return at,
        }
    }
    at
}

/// Insert `text` at `caret`; the caret after it.
pub(crate) fn insert_text(
    document: &mut Document,
    host: NodeId,
    caret: BoundaryPoint,
    text: &[u16],
) -> Result<BoundaryPoint, DomError> {
    if text.is_empty() {
        return Ok(caret);
    }
    let added = u32::try_from(text.len()).map_err(|_| DomError::DataLimit)?;
    if is_text(document, caret.node) {
        document.replace_character_data(caret.node, caret.offset as usize, 0, text)?;
        return Ok(BoundaryPoint {
            node: caret.node,
            offset: caret.offset + added,
        });
    }
    let previous = caret
        .offset
        .checked_sub(1)
        .and_then(|i| child_at(document, caret.node, i));
    if let Some(previous) = previous.filter(|&p| is_text(document, p)) {
        let end = len(document, previous);
        document.replace_character_data(previous, end as usize, 0, text)?;
        return Ok(BoundaryPoint {
            node: previous,
            offset: end + added,
        });
    }
    let next = child_at(document, caret.node, caret.offset);
    if let Some(next) = next.filter(|&n| is_text(document, n)) {
        document.replace_character_data(next, 0, 0, text)?;
        return Ok(BoundaryPoint {
            node: next,
            offset: added,
        });
    }
    let node = document.create_text(DomString::from_units(text.to_vec()))?;
    // Typing into an empty line replaces its placeholder `<br>`.
    let next = next.filter(|&n| is_placeholder(document, n, host));
    document.insert_before(caret.node, node, next)?;
    if let Some(placeholder) = next {
        document.detach(placeholder)?;
    }
    Ok(BoundaryPoint {
        node,
        offset: added,
    })
}

/// Delete the contents between `start` and `end` (DOM "delete the
/// contents"), then join the blocks the two points were in; the caret.
pub(crate) fn delete_range(
    document: &mut Document,
    host: NodeId,
    start: BoundaryPoint,
    end: BoundaryPoint,
) -> Result<BoundaryPoint, DomError> {
    if start == end {
        return Ok(start);
    }
    let first = block_of(document, host, start);
    let second = block_of(document, host, end);
    let caret = super::super::range_content::delete_points(document, start, end)?.unwrap_or(start);
    if first != second && document.is_connected(second) && document.is_connected(first) {
        return join(document, host, first, second, caret);
    }
    ensure_visible(document, first)?;
    Ok(caret)
}

/// Whether `node` holds anything visible to put a caret beside: text or
/// an atom.
fn has_content(document: &Document, node: NodeId) -> bool {
    let Ok(walk) = document.walk(node) else {
        return false;
    };
    for (id, _) in walk {
        if id == node {
            continue;
        }
        if is_text(document, id) && len(document, id) > 0 || is_atom(document, id) {
            return true;
        }
    }
    false
}

/// Give an empty block a placeholder `<br>` so its line stays visible.
fn ensure_visible(document: &mut Document, block: NodeId) -> Result<(), DomError> {
    if !document.is_connected(block) || has_content(document, block) {
        return Ok(());
    }
    if html_name(document, block).is_none() {
        return Ok(());
    }
    let br = document.create_element(rustic_dom::QualifiedName::html("br")?)?;
    document.append_child(block, br)
}

/// Join the line ending in `first` with the line starting in `second`
/// (the blocks of two caret positions); the caret at the join.
fn join(
    document: &mut Document,
    host: NodeId,
    first: NodeId,
    second: NodeId,
    caret: BoundaryPoint,
) -> Result<BoundaryPoint, DomError> {
    // The nodes that move: `second`'s children, or (when `second` holds
    // `first`) the inline run that follows `first`.
    let (target, moving, remove) = if document.is_inclusive_descendant(second, first) {
        // `first` is an ancestor: unwrap `second` in place.
        let at = before(document, second).ok_or(DomError::InvalidHierarchy)?;
        let nodes = children(document, second);
        (at, nodes, Some(second))
    } else if document.is_inclusive_descendant(first, second) {
        // `second` (perhaps the host) holds `first`: pull in the run after it.
        let mut top = first;
        while let Some(up) = parent(document, top) {
            if up == second {
                break;
            }
            top = up;
        }
        let mut nodes = Vec::new();
        let mut next = document.node(top)?.next_sibling();
        while let Some(node) = next {
            if is_block(document, node) {
                break;
            }
            next = document.node(node)?.next_sibling();
            let is_br = html_name(document, node) == Some("br");
            nodes.push(node);
            if is_br {
                break;
            }
        }
        let at = BoundaryPoint {
            node: first,
            offset: len(document, first),
        };
        (at, nodes, None)
    } else {
        let at = BoundaryPoint {
            node: first,
            offset: len(document, first),
        };
        (at, children(document, second), Some(second))
    };
    // A placeholder at the end of the first line goes.
    let mut target = target;
    if let Some(last) = target
        .offset
        .checked_sub(1)
        .and_then(|i| child_at(document, target.node, i))
        .filter(|&last| html_name(document, last) == Some("br") && !moving.is_empty())
    {
        document.detach(last)?;
        target.offset -= 1;
    }
    let reference = child_at(document, target.node, target.offset);
    let moved = !moving.is_empty();
    for node in moving {
        document.insert_before(target.node, node, reference)?;
    }
    if let Some(remove) = remove.filter(|&r| r != host) {
        if document.is_connected(remove) {
            // Remove empty ancestors the block leaves behind.
            let mut empty = remove;
            while let Some(up) = parent(document, empty) {
                if up == host || children(document, up).len() > 1 || !is_element(document, up) {
                    break;
                }
                empty = up;
            }
            document.detach(empty)?;
        }
    }
    ensure_visible(document, first)?;
    if moved || !document.is_connected(caret.node) {
        Ok(target)
    } else {
        Ok(caret)
    }
}

/// Backspace at a collapsed caret: delete one unit before it, or join the
/// line with the previous one.
pub(crate) fn delete_backward(
    document: &mut Document,
    host: NodeId,
    caret: BoundaryPoint,
    unit: CaretUnit,
) -> Result<BoundaryPoint, DomError> {
    let target = move_point(document, host, caret, false, unit);
    if target == caret {
        return Ok(caret);
    }
    delete_range(document, host, target, caret)
}

/// Delete at a collapsed caret: delete one unit after it, or join the next
/// line into this one.
pub(crate) fn delete_forward(
    document: &mut Document,
    host: NodeId,
    caret: BoundaryPoint,
    unit: CaretUnit,
) -> Result<BoundaryPoint, DomError> {
    let target = move_point(document, host, caret, true, unit);
    if target == caret {
        return Ok(caret);
    }
    delete_range(document, host, caret, target)
}

/// Split `ancestor` at `point` (a point inside it): everything after the
/// point moves into shallow copies inserted after each split element, the
/// copy of `ancestor` last. Returns the copy of `ancestor`. Copies drop the
/// `id` attribute so the document keeps unique IDs.
pub(crate) fn split_subtree(
    document: &mut Document,
    ancestor: NodeId,
    point: BoundaryPoint,
) -> Result<NodeId, DomError> {
    let mut at = point;
    if is_text(document, at.node) {
        let text = at.node;
        if at.offset == 0 {
            at = before(document, text).ok_or(DomError::InvalidHierarchy)?;
        } else if at.offset >= len(document, text) {
            at = after(document, text).ok_or(DomError::InvalidHierarchy)?;
        } else {
            document.split_text_with_preflight(text, at.offset as usize, |_, new| Ok(new))?;
            at = after(document, text).ok_or(DomError::InvalidHierarchy)?;
        }
    }
    loop {
        let node = at.node;
        let copy = document.clone_node(node, false)?;
        document.remove_attribute(copy, None, "id")?;
        let rest: Vec<NodeId> = children(document, node)
            .into_iter()
            .skip(at.offset as usize)
            .collect();
        for child in rest {
            document.append_child(copy, child)?;
        }
        let up = parent(document, node).ok_or(DomError::InvalidHierarchy)?;
        let next = document.node(node)?.next_sibling();
        document.insert_before(up, copy, next)?;
        if node == ancestor {
            return Ok(copy);
        }
        at = BoundaryPoint {
            node: up,
            offset: index(document, node) + 1,
        };
    }
}

/// Wrap the inline run around `caret` that sits directly in `container`
/// in a new `separator` element; the run's new parent.
pub(crate) fn wrap_run(
    document: &mut Document,
    container: NodeId,
    caret: BoundaryPoint,
    separator: &str,
) -> Result<NodeId, DomError> {
    // The child of `container` holding the caret, or the child after it.
    let mut top = None;
    let mut at = caret.node;
    if at == container {
        top = child_at(document, container, caret.offset)
            .or_else(|| {
                caret
                    .offset
                    .checked_sub(1)
                    .and_then(|i| child_at(document, container, i))
            })
            .filter(|&c| !is_block(document, c));
    } else {
        while let Some(up) = parent(document, at) {
            if up == container {
                top = Some(at);
                break;
            }
            at = up;
        }
    }
    let wrapper = document.create_element(rustic_dom::QualifiedName::html(separator)?)?;
    let Some(top) = top else {
        // Nothing inline there: an empty paragraph at the caret.
        let reference = child_at(document, container, caret.offset);
        document.insert_before(container, wrapper, reference)?;
        return Ok(wrapper);
    };
    let siblings = children(document, container);
    let position = siblings.iter().position(|&c| c == top).unwrap_or(0);
    let mut first = position;
    while first > 0 && !is_block(document, siblings[first - 1]) {
        if html_name(document, siblings[first - 1]) == Some("br") && first - 1 != position {
            break;
        }
        first -= 1;
    }
    let mut last = position;
    while last + 1 < siblings.len() && !is_block(document, siblings[last + 1]) {
        last += 1;
        if html_name(document, siblings[last]) == Some("br") {
            break;
        }
    }
    document.insert_before(container, wrapper, Some(siblings[first]))?;
    for &node in &siblings[first..=last] {
        document.append_child(wrapper, node)?;
    }
    Ok(wrapper)
}

/// Enter: split the paragraph at `caret` (wrapping a bare inline run in a
/// `separator` element first); the caret at the start of the new one.
pub(crate) fn insert_paragraph(
    document: &mut Document,
    host: NodeId,
    caret: BoundaryPoint,
    separator: &str,
) -> Result<BoundaryPoint, DomError> {
    let mut block = block_of(document, host, caret);
    let splittable =
        block != host && html_name(document, block).is_some_and(|name| SPLITTABLE.contains(&name));
    if !splittable {
        block = wrap_run(document, block, caret, separator)?;
    }
    let caret = if document.is_inclusive_descendant(caret.node, block) {
        caret
    } else {
        BoundaryPoint {
            node: block,
            offset: len(document, block),
        }
    };
    let at_end = !has_content_after(document, block, caret);
    let mut new = split_subtree(document, block, caret)?;
    // Enter at the end of a heading starts a normal paragraph.
    let heading = html_name(document, block)
        .is_some_and(|name| matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6"));
    if at_end && heading {
        let paragraph = document.create_element(rustic_dom::QualifiedName::html(separator)?)?;
        let up = parent(document, new).ok_or(DomError::InvalidHierarchy)?;
        document.insert_before(up, paragraph, Some(new))?;
        document.detach(new)?;
        new = paragraph;
    }
    strip_empty_inline(document, block)?;
    ensure_visible(document, block)?;
    ensure_visible(document, new)?;
    Ok(start_of(document, new))
}

/// Whether anything visible follows `caret` inside `block`.
fn has_content_after(document: &Document, block: NodeId, caret: BoundaryPoint) -> bool {
    step_forward(document, block, caret).is_some_and(|next| next != caret)
}

/// Remove inline elements left empty by a split at the end of `block`.
fn strip_empty_inline(document: &mut Document, block: NodeId) -> Result<(), DomError> {
    for _ in 0..64 {
        let Some(last) = document.node(block)?.last_child() else {
            return Ok(());
        };
        let empty_text = is_text(document, last) && len(document, last) == 0;
        let empty_inline = is_element(document, last)
            && !is_atom(document, last)
            && !is_block(document, last)
            && !has_content(document, last);
        if !(empty_text || empty_inline) {
            return Ok(());
        }
        document.detach(last)?;
    }
    Ok(())
}

/// Shift+Enter: a `<br>` at `caret` (two at the end of a line, so the new
/// line shows); the caret after the first.
pub(crate) fn insert_line_break(
    document: &mut Document,
    host: NodeId,
    caret: BoundaryPoint,
) -> Result<BoundaryPoint, DomError> {
    let br = document.create_element(rustic_dom::QualifiedName::html("br")?)?;
    let at = if is_text(document, caret.node) {
        let text = caret.node;
        if caret.offset == 0 {
            before(document, text).ok_or(DomError::InvalidHierarchy)?
        } else {
            if caret.offset < len(document, text) {
                document
                    .split_text_with_preflight(text, caret.offset as usize, |_, new| Ok(new))?;
            }
            after(document, text).ok_or(DomError::InvalidHierarchy)?
        }
    } else {
        caret
    };
    let reference = child_at(document, at.node, at.offset);
    document.insert_before(at.node, br, reference)?;
    let caret = after(document, br).ok_or(DomError::InvalidHierarchy)?;
    // At the end of the line the new line needs its own placeholder.
    if is_placeholder(document, br, host) {
        let extra = document.create_element(rustic_dom::QualifiedName::html("br")?)?;
        document.insert_before(
            caret.node,
            extra,
            child_at(document, caret.node, caret.offset),
        )?;
    }
    Ok(caret)
}
