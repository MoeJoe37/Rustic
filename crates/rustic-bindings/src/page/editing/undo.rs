//! The editing undo history: before each edit, the host's content and
//! the selection are recorded as a flat snapshot (no DOM nodes are kept,
//! so collection is unaffected). Undo swaps the current content for the
//! snapshot and pushes the current one onto the redo stack. Restoring
//! creates new nodes, so node identity inside the host does not survive
//! undo (TD-231); the host element itself does.
//!
//! The history keeps at most [`MAX_ENTRIES`] entries and
//! [`MAX_UNITS`] recorded nodes and code units in total, dropping the
//! oldest; a host larger than the whole budget is not recorded, and its
//! edits cannot be undone.

use rustic_dom::{BoundaryPoint, Document, DomError, DomString, NodeId, NodeKind, QualifiedName};
use rustic_js::runtime::{Agent, JsResult};

use super::super::traversal::read_doc;
use super::super::with_page;
use super::ops;

/// Most undo (and redo) entries kept.
pub(crate) const MAX_ENTRIES: usize = 100;
/// Most nodes plus code units kept across the history.
pub(crate) const MAX_UNITS: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
enum Item {
    Element {
        name: QualifiedName,
        attributes: Vec<(QualifiedName, DomString)>,
    },
    Text(DomString),
    Comment(DomString),
}

/// A point as a child-index path from the host plus an offset.
#[derive(Clone, Debug, Default)]
struct Path {
    steps: Vec<u32>,
    offset: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    host: NodeId,
    /// Preorder (depth below the host, item).
    items: Vec<(u32, Item)>,
    selection: (Path, Path),
    units: usize,
}

/// Undo and redo stacks.
#[derive(Debug, Default)]
pub(crate) struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    units: usize,
}

impl History {
    fn trim(&mut self) {
        while self.undo.len() > MAX_ENTRIES || self.units > MAX_UNITS {
            if self.undo.is_empty() {
                break;
            }
            let old = self.undo.remove(0);
            self.units -= old.units;
        }
    }

    fn push_undo(&mut self, snapshot: Snapshot) {
        self.units += snapshot.units;
        self.undo.push(snapshot);
        self.trim();
    }

    fn clear_redo(&mut self) {
        for entry in self.redo.drain(..) {
            self.units -= entry.units;
        }
    }

    /// Whether an undo (or redo) entry exists for `host`.
    pub(crate) fn can(&self, host: NodeId, undo: bool) -> bool {
        let stack = if undo { &self.undo } else { &self.redo };
        stack.last().is_some_and(|s| s.host == host)
    }
}

fn path_of(document: &Document, host: NodeId, point: BoundaryPoint) -> Path {
    let mut steps = Vec::new();
    let mut at = point.node;
    while at != host {
        steps.push(ops::index(document, at));
        match ops::parent(document, at) {
            Some(up) => at = up,
            None => return Path::default(),
        }
    }
    steps.reverse();
    Path {
        steps,
        offset: point.offset,
    }
}

fn point_of(document: &Document, host: NodeId, path: &Path) -> BoundaryPoint {
    let mut node = host;
    for &step in &path.steps {
        match ops::children(document, node).get(step as usize) {
            Some(&child) => node = child,
            None => return ops::end_of(document, host),
        }
    }
    let offset = path.offset.min(ops::len(document, node));
    BoundaryPoint { node, offset }
}

/// Snapshot `host`'s content and the selection; `None` when it exceeds
/// the history budget.
fn snapshot(
    document: &Document,
    host: NodeId,
    start: BoundaryPoint,
    end: BoundaryPoint,
) -> Option<Snapshot> {
    let mut items = Vec::new();
    let mut units = 0usize;
    let walk = document.walk(host).ok()?;
    for (id, depth) in walk {
        if id == host {
            continue;
        }
        let node = document.node(id).ok()?;
        let item = match node.kind() {
            NodeKind::Element(element) => Item::Element {
                name: element.name().clone(),
                attributes: element
                    .attributes()
                    .iter()
                    .map(|a| (a.name().clone(), a.value().clone()))
                    .collect(),
            },
            NodeKind::Text(text) | NodeKind::CdataSection(text) => {
                units += text.as_units().len();
                Item::Text(text.clone())
            }
            NodeKind::Comment(text) => {
                units += text.as_units().len();
                Item::Comment(text.clone())
            }
            _ => continue,
        };
        units += 1;
        if units > MAX_UNITS {
            return None;
        }
        let depth = u32::try_from(depth).ok()?;
        items.push((depth.saturating_sub(1), item));
    }
    Some(Snapshot {
        host,
        items,
        selection: (path_of(document, host, start), path_of(document, host, end)),
        units,
    })
}

/// Replace `host`'s children with the snapshot's; the restored selection.
fn restore(
    document: &mut Document,
    snapshot: &Snapshot,
) -> Result<(BoundaryPoint, BoundaryPoint), DomError> {
    let host = snapshot.host;
    for child in ops::children(document, host) {
        document.detach(child)?;
    }
    // Parents by depth while rebuilding the preorder list.
    let mut parents = vec![host];
    for (depth, item) in &snapshot.items {
        let depth = *depth as usize;
        parents.truncate(depth + 1);
        let Some(&parent) = parents.last() else {
            continue;
        };
        let node = match item {
            Item::Element { name, attributes } => {
                let element = document.create_element(name.clone())?;
                for (name, value) in attributes {
                    document.set_attribute(element, name.clone(), value.clone())?;
                }
                element
            }
            Item::Text(text) => document.create_text(text.clone())?,
            Item::Comment(text) => document.create_comment(text.clone())?,
        };
        document.append_child(parent, node)?;
        if matches!(item, Item::Element { .. }) {
            parents.push(node);
        }
    }
    Ok((
        point_of(document, host, &snapshot.selection.0),
        point_of(document, host, &snapshot.selection.1),
    ))
}

/// Record `host` before an edit; clears the redo stack.
pub(crate) fn record(
    agent: &mut Agent,
    host: NodeId,
    start: BoundaryPoint,
    end: BoundaryPoint,
) -> JsResult<()> {
    let taken = read_doc(agent, host, |d| snapshot(d, host, start, end))?;
    with_page(agent, |_, page| {
        let mut history = page.editing.history.borrow_mut();
        history.clear_redo();
        if let Some(snapshot) = taken {
            history.push_undo(snapshot);
        }
        Ok(())
    })
}

/// Undo (or redo) the last edit of `host`; the selection to restore, or
/// `None` when there is nothing to do.
pub(crate) fn step(
    agent: &mut Agent,
    host: NodeId,
    undo: bool,
) -> JsResult<Option<(BoundaryPoint, BoundaryPoint)>> {
    let entry = with_page(agent, |_, page| {
        let mut history = page.editing.history.borrow_mut();
        if !history.can(host, undo) {
            return Ok(None);
        }
        let entry = if undo {
            history.undo.pop()
        } else {
            history.redo.pop()
        };
        if let Some(entry) = &entry {
            history.units -= entry.units;
        }
        Ok(entry)
    })?;
    let Some(entry) = entry else {
        return Ok(None);
    };
    let selection = super::selection_in(agent, host)?;
    let (start, end) = match selection {
        Some(range) => range,
        None => {
            let end = read_doc(agent, host, |d| ops::end_of(d, host))?;
            (end, end)
        }
    };
    let current = read_doc(agent, host, |d| snapshot(d, host, start, end))?;
    let restored = with_page(agent, |agent, page| {
        page.write(agent, page.main, |agent, document| {
            restore(document, &entry)
                .map_err(|error| super::super::dom_exception::from_dom_error(agent, error))
        })
    })?;
    with_page(agent, |_, page| {
        let mut history = page.editing.history.borrow_mut();
        if let Some(current) = current {
            history.units += current.units;
            if undo {
                history.redo.push(current);
            } else {
                history.undo.push(current);
            }
            history.trim();
        }
        Ok(())
    })?;
    Ok(Some(restored))
}
