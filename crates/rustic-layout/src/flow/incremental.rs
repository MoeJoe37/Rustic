//! Incremental relayout with exact full-layout parity (`layout.incremental`).
//!
//! [`IncrementalLayout`] keeps the last box tree and its layout. Given the
//! next box tree it finds the changed range of boxes (the longest common
//! prefix and, with parent indexes shifted, suffix) and then:
//!
//! - reuses the old layout when nothing changed;
//! - relays out only the subtree of the nearest *layout boundary* that
//!   holds every change, and splices the result into the old layout;
//! - or falls back to a full layout.
//!
//! A layout boundary is a box whose subtree cannot move or resize anything
//! outside it (CSS Containment 2 §3): an in-flow `block`, `flow-root` or
//! `list-item` element whose size cannot depend on its content (size
//! containment, or a fixed `px` width and height), whose content can
//! neither escape its clip nor reach its ancestors' scrollable overflow
//! (paint containment, or clipping overflow on both axes, which also makes
//! it a formatting root), every ancestor of which is a block container in
//! normal flow (no flex, grid, table or inline-block ancestor, whose sizes
//! or baselines could read the subtree). Its subtree, before and after the
//! change, holds no fixed or absolutely positioned box whose containing
//! block is outside it (layout and paint containment contain both), no
//! anchor names, no HTML `html`/`body` element and no multi-column or
//! vertical writing-mode box. Limits are TD-226.
//!
//! The subtree is laid out alone under a synthetic root that puts the
//! boundary's border box at the same coordinates as before: the root's
//! margins are the old border-box origin, its width is the boundary's old
//! containing-block width and the boundary's own margins are zero. The
//! engine places a formatting root's content relative to its border box,
//! so every coordinate in the subtree is computed with the same
//! floating-point operations as in a full layout. If the relaid boundary's
//! rectangles differ from the old ones in any bit, the update falls back to
//! a full layout. Spliced indexes (fragments, lines, inline fragments,
//! boxes and flow-node positions) are shifted, and clips are recomputed.
//!
//! The `layout-incremental` fuzz target and the `incremental` tests check
//! that every update equals a full layout of the same tree exactly.

use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_css::{
    AnchorValue, Direction, Display, Float, LengthPercentage, LengthPercentageOrAuto, Overflow,
    Position, PropertyId as P, PropertyValue as V, Size, WritingMode,
};
use rustic_style::ComputedStyle;
use rustic_text::FontDatabase;

use super::{BlockLayout, FlowError, PositionScheme};
use crate::tree::HtmlTag;
use crate::{BoxKind, BoxSnapshot, BoxTree, CssSize, LayoutLimits};

/// What one [`IncrementalLayout::update`] did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Relayout {
    /// The box tree, viewport and limits were unchanged: the layout was
    /// reused as is.
    Reused,
    /// Only the subtree of one layout boundary was laid out again.
    Subtree {
        /// The boundary's box index in the new tree.
        boundary: usize,
        /// Boxes in the relaid subtree, boundary included.
        boxes: usize,
    },
    /// The whole tree was laid out again.
    Full,
}

/// A box tree and its layout, updated incrementally (module docs).
#[derive(Clone, Debug)]
pub struct IncrementalLayout {
    tree: BoxTree,
    viewport: CssSize,
    limits: LayoutLimits,
    layout: BlockLayout,
}

impl IncrementalLayout {
    /// Lay out `tree` in full, like [`BlockLayout::compute_with_fonts`]
    /// (or [`BlockLayout::compute`] without `fonts`).
    pub fn new(
        tree: BoxTree,
        viewport: CssSize,
        limits: LayoutLimits,
        fonts: Option<&FontDatabase>,
        cancellation: &CancellationToken,
    ) -> Result<Self, FlowError> {
        let layout = BlockLayout::layout(&tree, viewport, limits, fonts, cancellation)?;
        Ok(Self {
            tree,
            viewport,
            limits,
            layout,
        })
    }

    /// The current layout.
    pub fn layout(&self) -> &BlockLayout {
        &self.layout
    }

    /// The box tree of the current layout.
    pub fn tree(&self) -> &BoxTree {
        &self.tree
    }

    /// The box tree and its layout.
    pub fn into_parts(self) -> (BoxTree, BlockLayout) {
        (self.tree, self.layout)
    }

    /// Replace the box tree (and viewport and limits) and update the layout
    /// to equal a full layout of `tree`. `fonts` must be the database the
    /// current layout used; after a font change build a new value instead.
    /// On an error the previous tree and layout are kept.
    pub fn update(
        &mut self,
        tree: BoxTree,
        viewport: CssSize,
        limits: LayoutLimits,
        fonts: Option<&FontDatabase>,
        cancellation: &CancellationToken,
    ) -> Result<Relayout, FlowError> {
        cancellation.check().map_err(|_| FlowError::Cancelled)?;
        if viewport != self.viewport || limits != self.limits {
            return self.full(tree, viewport, limits, fonts, cancellation);
        }
        let Some(change) = changed_range(&self.tree, &tree) else {
            self.tree = tree;
            return Ok(Relayout::Reused);
        };
        if let Some(boundary) = self.boundary(&tree, change) {
            if let Some(layout) = self.relayout_subtree(&tree, boundary, fonts, cancellation)? {
                let boxes = subtree_ends(tree.boxes())[boundary] - boundary;
                self.layout = layout;
                self.tree = tree;
                return Ok(Relayout::Subtree { boundary, boxes });
            }
        }
        self.full(tree, viewport, limits, fonts, cancellation)
    }

    fn full(
        &mut self,
        tree: BoxTree,
        viewport: CssSize,
        limits: LayoutLimits,
        fonts: Option<&FontDatabase>,
        cancellation: &CancellationToken,
    ) -> Result<Relayout, FlowError> {
        self.layout = BlockLayout::layout(&tree, viewport, limits, fonts, cancellation)?;
        self.tree = tree;
        self.viewport = viewport;
        self.limits = limits;
        Ok(Relayout::Full)
    }

    /// The nearest layout boundary (a box of the common prefix, so it has
    /// the same index in both trees) whose subtree holds the change.
    fn boundary(&self, new: &BoxTree, change: Change) -> Option<usize> {
        let (old_boxes, new_boxes) = (self.tree.boxes(), new.boxes());
        if super::multicol::needed(&self.tree)
            || super::multicol::needed(new)
            || super::writing::needed(&self.tree)
            || super::writing::needed(new)
        {
            return None;
        }
        let (old_ends, new_ends) = (subtree_ends(old_boxes), subtree_ends(new_boxes));
        let anchor = if change.start < new_boxes.len() && change.new_end > change.start {
            new_boxes[change.start].parent()
        } else {
            old_boxes.get(change.start).and_then(BoxSnapshot::parent)
        }
        .or_else(|| change.start.checked_sub(1))?;
        let mut candidate = Some(anchor);
        while let Some(b) = candidate {
            candidate = new_boxes[b].parent();
            if b >= change.start
                || old_ends[b] < change.old_end
                || new_ends[b] < change.new_end
                || diff(new_ends[b], old_ends[b]) != diff(change.new_end, change.old_end)
            {
                continue;
            }
            if is_boundary(new_boxes, b)
                && clean_subtree(old_boxes, b, old_ends[b])
                && clean_subtree(new_boxes, b, new_ends[b])
            {
                return Some(b);
            }
        }
        None
    }

    /// Lay out `boundary`'s subtree of `new` alone and splice it into the
    /// old layout, or `None` when the result cannot be spliced exactly.
    fn relayout_subtree(
        &self,
        new: &BoxTree,
        boundary: usize,
        fonts: Option<&FontDatabase>,
        cancellation: &CancellationToken,
    ) -> Result<Option<BlockLayout>, FlowError> {
        let old = &self.layout;
        let old_boxes = self.tree.boxes();
        let new_boxes = new.boxes();
        let Some(bf) = old.fragments.iter().position(|f| f.source_box == boundary) else {
            return Ok(None);
        };
        let before = old.fragments[bf];
        if !matches!(
            before.scheme,
            PositionScheme::Static | PositionScheme::Relative
        ) || before.relative != Default::default()
        {
            return Ok(None);
        }
        let old_box_end = subtree_ends(old_boxes)[boundary];
        let new_box_end = subtree_ends(new_boxes)[boundary];
        // The synthetic root and the subtree, reindexed from 0.
        let Some(sub) = subtree(new_boxes, boundary, new_box_end, &before) else {
            return Ok(None);
        };
        let sub = BlockLayout::layout_flow(&sub, self.viewport, self.limits, fonts, cancellation)?;
        let Some(&after) = sub.fragments.get(1) else {
            return Ok(None);
        };
        if after.source_box != 1
            || after.border != before.border
            || after.padding != before.padding
            || after.content != before.content
            || after.containing_width != before.containing_width
            || sub.lines.iter().any(|l| l.block == 0)
        {
            return Ok(None);
        }
        // Every relaid fragment's containing block is inside the subtree.
        if sub.fragments[2..]
            .iter()
            .any(|f| f.scheme == PositionScheme::Fixed || f.containing_block.is_none_or(|c| c == 0))
        {
            return Ok(None);
        }
        // The old subtree's fragments, lines and inline fragments.
        let old_k = old.fragments[bf..]
            .iter()
            .take_while(|f| (boundary..old_box_end).contains(&f.source_box))
            .count();
        let old_frags = bf..bf + old_k;
        if old.fragments[old_frags.end..]
            .iter()
            .any(|f| (boundary..old_box_end).contains(&f.source_box))
        {
            return Ok(None);
        }
        // Flow-node positions.
        let flow_start = old.fragment_order[bf];
        let old_flow_end = old.fragment_ends[bf];
        let sub_flow_count = sub.fragment_ends[1] - sub.fragment_order[1];
        let Some(old_lines) = run(
            old.lines.iter().map(|l| old_frags.contains(&l.block)),
            || first_after(&old.line_order, |&order| order >= old_flow_end),
        ) else {
            return Ok(None);
        };
        let Some(old_texts) = run(
            old.texts.iter().map(|t| old_lines.contains(&t.line)),
            || first_after(&old.texts, |t| t.line >= old_lines.end),
        ) else {
            return Ok(None);
        };
        let Some(old_inlines) = run(
            old.inlines.iter().map(|i| old_lines.contains(&i.line)),
            || first_after(&old.inlines, |i| i.line >= old_lines.end),
        ) else {
            return Ok(None);
        };

        let new_k = sub.fragments.len() - 1;
        let shift = |end: usize, delta: isize| move |i: usize| shifted(i, end, delta);
        let frag = shift(old_frags.end, diff(new_k, old_k));
        let line = shift(old_lines.end, diff(sub.lines.len(), old_lines.len()));
        let inline = shift(old_inlines.end, diff(sub.inlines.len(), old_inlines.len()));
        let boxes = shift(old_box_end, diff(new_box_end, old_box_end));
        let flow = shift(
            old_flow_end,
            diff(sub_flow_count, old_flow_end - flow_start),
        );
        // Subtree indexes: sub fragment j ≥ 1 is old fragment bf + j - 1.
        let sub_frag = |j: usize| if j == 0 { None } else { Some(bf + j - 1) };
        let (l0, i0) = (old_lines.start, old_inlines.start);
        let sub_box = |s: usize| boundary + s - 1;
        let sub_flow = |p: usize| flow_start + p - sub.fragment_order[1];

        let mut out = BlockLayout {
            fragments: Vec::with_capacity(old.fragments.len() - old_k + new_k),
            viewport_overflow: old.viewport_overflow,
            viewport_scrollable: old.viewport_scrollable,
            lines: Vec::new(),
            texts: Vec::new(),
            inlines: Vec::new(),
            fragment_order: Vec::new(),
            line_order: Vec::new(),
            fragment_ends: Vec::new(),
        };
        let keep = |out: &mut BlockLayout, i: usize| {
            let mut f = old.fragments[i];
            f.source_box = boxes(f.source_box);
            f.parent = f.parent.map(frag);
            f.containing_block = f.containing_block.map(frag);
            f.line = f.line.map(line);
            f.inline_parent = f.inline_parent.map(inline);
            if let Some(s) = f.sticky.as_mut() {
                s.scroll_container = s.scroll_container.map(frag);
            }
            if let Some(c) = f.collapsed.as_mut() {
                for (b, _) in c.iter_mut().flatten() {
                    *b = boxes(*b);
                }
            }
            out.fragments.push(f);
            out.fragment_order.push(flow(old.fragment_order[i]));
            out.fragment_ends.push(flow(old.fragment_ends[i]));
        };
        for i in 0..bf {
            keep(&mut out, i);
        }
        for (j, f) in sub.fragments.iter().enumerate().skip(1) {
            let mut f = *f;
            f.node = new_boxes[sub_box(f.source_box)].node();
            f.source_box = sub_box(f.source_box);
            if j == 1 {
                f.parent = before.parent;
                f.containing_block = before.containing_block;
                f.margin = before.margin;
            } else {
                f.parent = f.parent.and_then(sub_frag);
                f.containing_block = f.containing_block.and_then(sub_frag);
            }
            f.line = f.line.map(|l| l + l0);
            f.inline_parent = f.inline_parent.map(|i| i + i0);
            if let Some(s) = f.sticky.as_mut() {
                s.scroll_container = s.scroll_container.and_then(sub_frag);
            }
            if let Some(c) = f.collapsed.as_mut() {
                for (b, _) in c.iter_mut().flatten() {
                    *b = sub_box(*b);
                }
            }
            out.fragments.push(f);
            out.fragment_order.push(sub_flow(sub.fragment_order[j]));
            out.fragment_ends.push(sub_flow(sub.fragment_ends[j]));
        }
        for i in old_frags.end..old.fragments.len() {
            keep(&mut out, i);
        }
        let keep_line = |out: &mut BlockLayout, i: usize| {
            let mut l = old.lines[i];
            l.block = frag(l.block);
            out.lines.push(l);
            out.line_order.push(flow(old.line_order[i]));
        };
        for i in 0..old_lines.start {
            keep_line(&mut out, i);
        }
        for (k, l) in sub.lines.iter().enumerate() {
            let mut l = *l;
            l.block = sub_frag(l.block).ok_or(FlowError::InvalidSnapshot)?;
            out.lines.push(l);
            out.line_order.push(sub_flow(sub.line_order[k]));
        }
        for i in old_lines.end..old.lines.len() {
            keep_line(&mut out, i);
        }
        let keep_text = |out: &mut BlockLayout, i: usize| {
            let mut t = old.texts[i].clone();
            t.line = line(t.line);
            t.source_box = boxes(t.source_box);
            t.parent = t.parent.map(inline);
            out.texts.push(t);
        };
        for i in 0..old_texts.start {
            keep_text(&mut out, i);
        }
        for t in &sub.texts {
            let mut t = t.clone();
            t.line += l0;
            t.source_box = sub_box(t.source_box);
            t.node = new_boxes[t.source_box].node();
            t.parent = t.parent.map(|i| i + i0);
            out.texts.push(t);
        }
        for i in old_texts.end..old.texts.len() {
            keep_text(&mut out, i);
        }
        let keep_inline = |out: &mut BlockLayout, i: usize| {
            let mut f = old.inlines[i];
            f.line = line(f.line);
            f.source_box = boxes(f.source_box);
            f.parent = f.parent.map(inline);
            out.inlines.push(f);
        };
        for i in 0..old_inlines.start {
            keep_inline(&mut out, i);
        }
        for f in &sub.inlines {
            let mut f = *f;
            f.line += l0;
            f.source_box = sub_box(f.source_box);
            f.node = new_boxes[f.source_box].node();
            f.parent = f.parent.map(|i| i + i0);
            out.inlines.push(f);
        }
        for i in old_inlines.end..old.inlines.len() {
            keep_inline(&mut out, i);
        }
        crate::overflow::reclip(&mut out.fragments);
        Ok(Some(out))
    }
}

/// The changed boxes: `start..old_end` in the old tree became
/// `start..new_end` in the new one.
#[derive(Clone, Copy, Debug)]
struct Change {
    start: usize,
    old_end: usize,
    new_end: usize,
}

/// The changed range, or `None` for equal trees.
fn changed_range(old: &BoxTree, new: &BoxTree) -> Option<Change> {
    let (a, b) = (old.boxes(), new.boxes());
    let start = a
        .iter()
        .zip(b)
        .take_while(|(x, y)| x.same_with_parent(y, x.parent()))
        .count();
    if start == a.len() && start == b.len() {
        return None;
    }
    let room = a.len().min(b.len()) - start;
    let (old_len, new_len) = (a.len(), b.len());
    let delta = diff(new_len, old_len);
    let suffix = (0..room)
        .take_while(|&k| {
            let (x, y) = (&a[old_len - 1 - k], &b[new_len - 1 - k]);
            // A parent before the changed range kept its index; any other
            // moved with the suffix.
            let parent = x.parent().map(|p| shifted(p, start, delta));
            x.same_with_parent(y, parent)
        })
        .count();
    Some(Change {
        start,
        old_end: old_len - suffix,
        new_end: new_len - suffix,
    })
}

/// `i` moved by `delta` when it is at or past `end`.
fn shifted(i: usize, end: usize, delta: isize) -> usize {
    if i >= end {
        i.wrapping_add_signed(delta)
    } else {
        i
    }
}

fn diff(a: usize, b: usize) -> isize {
    a as isize - b as isize
}

/// Where items matching `after` start (an empty range there).
fn first_after<T>(items: &[T], after: impl Fn(&T) -> bool) -> std::ops::Range<usize> {
    let at = items.iter().position(after).unwrap_or(items.len());
    at..at
}

/// The one contiguous run of `true`s (`empty()` when there is none), or
/// `None` when there are several.
fn run(
    flags: impl Iterator<Item = bool>,
    empty: impl FnOnce() -> std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
    contiguous(flags).map(|r| r.unwrap_or_else(empty))
}

fn contiguous(flags: impl Iterator<Item = bool>) -> Option<Option<std::ops::Range<usize>>> {
    let mut range: Option<std::ops::Range<usize>> = None;
    let mut closed = false;
    for (i, f) in flags.enumerate() {
        match (&mut range, f) {
            (None, true) => range = Some(i..i + 1),
            (Some(r), true) if !closed && r.end == i => r.end = i + 1,
            (Some(_), true) => return None,
            (Some(_), false) => closed = true,
            (None, false) => {}
        }
    }
    Some(range)
}

/// The exclusive end of each box's subtree in preorder.
pub(crate) fn subtree_ends(boxes: &[BoxSnapshot]) -> Vec<usize> {
    let mut ends: Vec<usize> = (1..=boxes.len()).collect();
    for i in (0..boxes.len()).rev() {
        if let Some(p) = boxes[i].parent() {
            if p < i {
                ends[p] = ends[p].max(ends[i]);
            }
        }
    }
    ends
}

fn px_length(v: &V) -> bool {
    matches!(
        v,
        V::Size(Size::LengthPercentage(LengthPercentage::Length(l))) if l.to_px().is_some()
    )
}

fn clips(o: &V) -> bool {
    matches!(
        o,
        V::Overflow(Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
    )
}

fn block_container(b: &BoxSnapshot) -> bool {
    matches!(
        b.kind(),
        BoxKind::Element(Display::Block | Display::FlowRoot | Display::ListItem)
    ) && b.natural_size().is_none()
        && !b.requires_special_layout()
        && !b.is_column_wrapper()
}

/// Whether box `b` qualifies as a layout boundary (module docs).
pub(crate) fn is_boundary(boxes: &[BoxSnapshot], b: usize) -> bool {
    let bx = &boxes[b];
    let Some(style) = bx.style() else {
        return false;
    };
    let contain = super::containment(style);
    // Its size cannot depend on its content, and its content can neither
    // escape its clip nor share a formatting context with the outside.
    let sized = contain.size || (px_length(style.get(P::Width)) && px_length(style.get(P::Height)));
    let clipped =
        contain.paint || (clips(style.get(P::OverflowX)) && clips(style.get(P::OverflowY)));
    if !block_container(bx)
        || bx.html_tag() != HtmlTag::Other
        || !sized
        || !clipped
        || !matches!(style.get(P::Float), V::Float(Float::None))
        || !matches!(
            style.get(P::Position),
            V::Position(Position::Static | Position::Relative)
        )
    {
        return false;
    }
    // Every ancestor is a block container in normal flow.
    let mut p = bx.parent();
    while let Some(a) = p {
        let ancestor = &boxes[a];
        let Some(style) = ancestor.style() else {
            return false;
        };
        if !block_container(ancestor)
            || !matches!(style.get(P::Float), V::Float(Float::None))
            || !matches!(
                style.get(P::Position),
                V::Position(Position::Static | Position::Relative | Position::Sticky)
            )
        {
            return false;
        }
        p = ancestor.parent();
    }
    true
}

/// Whether the subtree `b..end` holds nothing that a boundary excludes:
/// fixed boxes, absolutely positioned boxes without a positioned ancestor
/// inside the subtree, anchor names and `html`/`body` elements.
pub(crate) fn clean_subtree(boxes: &[BoxSnapshot], b: usize, end: usize) -> bool {
    let contains = |i: usize| {
        boxes[i].style().is_some_and(|s| {
            let c = super::containment(s);
            c.layout || c.paint
        })
    };
    let positioned = |i: usize| {
        contains(i)
            || boxes[i]
                .style()
                .is_some_and(|s| !matches!(s.get(P::Position), V::Position(Position::Static)))
    };
    // Whether a box on `i`'s ancestor chain inside the subtree satisfies `f`.
    let inside = |i: usize, f: &dyn Fn(usize) -> bool| {
        let mut p = boxes[i].parent();
        while let Some(a) = p {
            if a < b {
                return false;
            }
            if f(a) {
                return true;
            }
            p = boxes[a].parent();
        }
        false
    };
    for (i, bx) in boxes.iter().enumerate().take(end).skip(b + 1) {
        if bx.html_tag() == HtmlTag::DocumentElement || bx.html_tag() == HtmlTag::Body {
            return false;
        }
        if bx.kind() == BoxKind::Text {
            continue;
        }
        let Some(style) = bx.style() else {
            return false;
        };
        if matches!(style.get(P::AnchorName), V::Anchor(AnchorValue::Names(n)) if !n.is_empty()) {
            return false;
        }
        match style.get(P::Position) {
            V::Position(Position::Fixed) if !inside(i, &contains) => return false,
            V::Position(Position::Absolute) if !inside(i, &positioned) => return false,
            _ => {}
        }
    }
    true
}

/// A tree of a synthetic root and the subtree `b..end` of `boxes`, with
/// the boundary placed at `before`'s border-box origin.
pub(crate) fn subtree(
    boxes: &[BoxSnapshot],
    b: usize,
    end: usize,
    before: &super::BlockFragment,
) -> Option<BoxTree> {
    let bx = &boxes[b];
    let style = bx.style()?;
    let origin = before.border.origin();
    let length = |v: f64| {
        V::LengthPercentageOrAuto(LengthPercentageOrAuto::LengthPercentage(
            LengthPercentage::Length(rustic_css::Length::px(v)),
        ))
    };
    let zero = length(0.0);
    let mut root = ComputedStyle::initial();
    root.set(P::Display, V::Display(Display::FlowRoot));
    root.set(P::MarginLeft, length(origin.x.get()));
    root.set(P::MarginTop, length(origin.y.get()));
    root.set(
        P::Width,
        V::Size(Size::LengthPercentage(LengthPercentage::Length(
            rustic_css::Length::px(before.containing_width.get()),
        ))),
    );
    root.set(P::Direction, V::Direction(Direction::Ltr));
    root.set(P::WritingMode, V::WritingMode(WritingMode::HorizontalTb));
    let mut boundary = style.clone();
    for side in [P::MarginTop, P::MarginRight, P::MarginBottom, P::MarginLeft] {
        boundary.set(side, zero.clone());
    }
    // Its old content size (which its content cannot change): an `auto`
    // width would otherwise fill the margins zeroed above.
    let size = |v: f64| {
        V::Size(Size::LengthPercentage(LengthPercentage::Length(
            rustic_css::Length::px(v),
        )))
    };
    let content = before.content.size();
    boundary.set(
        P::BoxSizing,
        V::BoxSizing(rustic_css::BoxSizing::ContentBox),
    );
    boundary.set(P::Width, size(content.width().get()));
    boundary.set(P::Height, size(content.height().get()));
    boundary.set(P::MinWidth, V::Size(Size::Auto));
    boundary.set(P::MinHeight, V::Size(Size::Auto));
    boundary.set(P::MaxWidth, V::MaxSize(rustic_css::MaxSize::None));
    boundary.set(P::MaxHeight, V::MaxSize(rustic_css::MaxSize::None));
    let mut out = Vec::with_capacity(end - b + 1);
    out.push(bx.derived(
        None,
        Some(Arc::new(root)),
        BoxKind::Element(Display::FlowRoot),
        true,
    ));
    out.push(bx.derived(Some(0), Some(Arc::new(boundary)), bx.kind(), false));
    for child in &boxes[b + 1..end] {
        let parent = child.parent().map(|p| p - b + 1);
        let style = child.shared_style().cloned();
        out.push(child.derived(parent, style, child.kind(), false));
    }
    Some(BoxTree::from_boxes(out))
}
