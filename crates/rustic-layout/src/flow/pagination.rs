//! Pagination for printing (CSS Fragmentation 3, CSS Paged Media 3).
//!
//! Like multi-column layout, pagination measures and moves: the document
//! lays out once in a page-wide viewport, [`paginate`] then chooses where
//! each page starts, and [`BlockLayout::page`] shifts the layout so a page's
//! content sits at the top of the page area. The content can break
//! between line boxes and between blocks that hold no lines or blocks of
//! their own (§4.4 class A and C break points); a piece taller than a
//! page is sliced at the page end (§4.5 monolithic overflow).
//!
//! Break rules honored: forced breaks from `break-before` and
//! `break-after` (`page`, `left`, `right`, `recto`, `verso` and the
//! legacy `page-break-*: always`), `break-inside: avoid | avoid-page`
//! for boxes that fit a page, and `orphans` and `widows` for the lines of
//! a block. `break-before/after: avoid`, left and right page parity
//! (blank pages), page-based box decorations (a block split between pages
//! keeps one box, so its bottom border is on a later page) and
//! fixed-position content (repeated on every page, as Paged Media says)
//! being excluded from break points are recorded in TD-241.

use rustic_css::{BreakInside, PropertyId as P, PropertyValue as V, ZIndex};

use super::{BlockLayout, FlowError, PositionScheme};
use crate::ScrollPositions;
use crate::{BoxTree, CssSize};

const EPSILON: f64 = 1e-6;

/// Most pages [`paginate`] returns: content past the last stays unprinted.
pub const MAX_PAGES: usize = 10_000;

/// One unbreakable piece of content, from `top` to `bottom`.
#[derive(Clone, Copy, Debug)]
struct Piece {
    top: f64,
    bottom: f64,
    line: Option<Line>,
}

/// A line piece's place in its block.
#[derive(Clone, Copy, Debug)]
struct Line {
    /// The block fragment.
    block: usize,
    /// The line's index among the block's lines.
    index: usize,
    /// How many lines the block has.
    count: usize,
    /// The block's `orphans` and `widows`.
    orphans: usize,
    widows: usize,
}

/// The integer value of `orphans` or `widows` (at least 1).
fn count(value: &V) -> usize {
    match value {
        V::ZIndex(ZIndex::Integer(n)) => usize::try_from(*n).unwrap_or(1).max(1),
        _ => 2,
    }
}

/// Where each page starts, in document coordinates, for pages whose
/// content area is `height` CSS pixels tall. The first page starts at 0.
pub fn paginate(tree: &BoxTree, layout: &BlockLayout, height: f64) -> Vec<f64> {
    if !height.is_finite() || height <= EPSILON {
        return vec![0.0];
    }
    let boxes = tree.boxes();
    let fragments = &layout.fragments;
    let style = |fragment: usize| {
        fragments
            .get(fragment)
            .and_then(|f| boxes.get(f.source_box))
            .and_then(|b| b.style())
    };
    // Fragments inside fixed-position boxes repeat on every page; they
    // give no break points.
    let mut fixed = vec![false; fragments.len()];
    for (i, f) in fragments.iter().enumerate() {
        fixed[i] = f.scheme == PositionScheme::Fixed || f.parent.is_some_and(|p| fixed[p]);
    }
    let mut has_children = vec![false; fragments.len()];
    for f in fragments {
        if let Some(p) = f.parent {
            has_children[p] = true;
        }
    }
    let mut lines_of = vec![0usize; fragments.len()];
    for line in &layout.lines {
        if let Some(n) = lines_of.get_mut(line.block()) {
            *n += 1;
            has_children[line.block()] = true;
        }
    }
    // The outermost `break-inside: avoid` box that fits a page, for each
    // fragment.
    let mut avoid: Vec<Option<usize>> = vec![None; fragments.len()];
    for (i, f) in fragments.iter().enumerate() {
        avoid[i] = f.parent.and_then(|p| avoid[p]).or_else(|| {
            let avoids = style(i).is_some_and(|s| {
                matches!(
                    s.get(P::BreakInside),
                    V::BreakInside(BreakInside::Avoid | BreakInside::AvoidPage)
                )
            });
            (avoids && f.border.size().height().get() <= height + EPSILON).then_some(i)
        });
    }
    let mut pieces: Vec<Piece> = Vec::new();
    let mut grouped: Vec<Option<usize>> = Vec::new();
    let mut seen = vec![0usize; fragments.len()];
    for line in &layout.lines {
        let b = line.block();
        if b >= fragments.len() || fixed[b] {
            continue;
        }
        let r = line.rect();
        let top = r.origin().y.get();
        let (orphans, widows) = style(b).map_or((2, 2), |s| {
            (count(s.get(P::Orphans)), count(s.get(P::Widows)))
        });
        pieces.push(Piece {
            top,
            bottom: top + r.size().height().get(),
            line: Some(Line {
                block: b,
                index: seen[b],
                count: lines_of[b],
                orphans,
                widows,
            }),
        });
        grouped.push(avoid[b]);
        seen[b] += 1;
    }
    for (i, f) in fragments.iter().enumerate() {
        if has_children[i] || f.line.is_some() || fixed[i] {
            continue;
        }
        let top = f.border.origin().y.get();
        pieces.push(Piece {
            top,
            bottom: top + f.border.size().height().get(),
            line: None,
        });
        grouped.push(avoid[i]);
    }
    // Pieces inside one avoid box become the box.
    let mut merged: Vec<Piece> = Vec::with_capacity(pieces.len());
    let mut done = vec![false; fragments.len()];
    for (piece, group) in pieces.into_iter().zip(grouped) {
        match group {
            Some(g) => {
                if !done[g] {
                    done[g] = true;
                    let top = fragments[g].border.origin().y.get();
                    merged.push(Piece {
                        top,
                        bottom: top + fragments[g].border.size().height().get(),
                        line: None,
                    });
                }
            }
            None => merged.push(piece),
        }
    }
    let mut pieces = merged;
    pieces.sort_by(|a, b| a.top.total_cmp(&b.top));
    // Forced break positions: before a box's top or after its bottom.
    let mut forced: Vec<f64> = Vec::new();
    for (i, f) in fragments.iter().enumerate() {
        if fixed[i] || f.parent.is_none() {
            continue;
        }
        let Some(s) = style(i) else { continue };
        let top = f.border.origin().y.get();
        if let V::BreakBetween(b) = s.get(P::BreakBefore) {
            if b.forces_page() {
                forced.push(top);
            }
        }
        if let V::BreakBetween(b) = s.get(P::BreakAfter) {
            if b.forces_page() {
                forced.push(top + f.border.size().height().get());
            }
        }
    }
    forced.sort_by(f64::total_cmp);
    // The content's end: boxes can extend past their last piece.
    let end = fragments
        .iter()
        .enumerate()
        .filter(|&(i, _)| !fixed[i])
        .map(|(_, f)| f.border.origin().y.get() + f.border.size().height().get())
        .fold(0.0, f64::max);
    breaks(&pieces, &forced, height, end)
}

/// Choose page starts for sorted `pieces` of content that ends at `end`.
/// Space without pieces (a tall box's own area) is sliced at page ends.
fn breaks(pieces: &[Piece], forced: &[f64], height: f64, end: f64) -> Vec<f64> {
    let mut starts = vec![0.0];
    let mut start = 0.0;
    let mut i = 0;
    let mut previous_bottom = f64::NEG_INFINITY;
    while i < pieces.len() && starts.len() < MAX_PAGES {
        let piece = pieces[i];
        while piece.top > start + height + EPSILON && starts.len() < MAX_PAGES {
            start += height;
            starts.push(start);
        }
        let forced_here = piece.top > start + EPSILON
            && forced
                .iter()
                .any(|&y| y > previous_bottom - EPSILON && y <= piece.top + EPSILON);
        if forced_here {
            start = piece.top;
            starts.push(start);
            previous_bottom = piece.bottom;
            i += 1;
            continue;
        }
        if piece.bottom > start + height + EPSILON {
            if piece.top > start + EPSILON {
                let at = widows_and_orphans(pieces, i, start);
                start = pieces[at].top;
                starts.push(start);
                previous_bottom = pieces[at].bottom;
                i = at + 1;
                continue;
            }
            // A piece taller than the page: slice it at page ends.
            while piece.bottom > start + height + EPSILON && starts.len() < MAX_PAGES {
                start += height;
                starts.push(start);
            }
        }
        previous_bottom = piece.bottom;
        i += 1;
    }
    while end > start + height + EPSILON && starts.len() < MAX_PAGES {
        start += height;
        starts.push(start);
    }
    starts
}

/// The piece the page break before `pieces[i]` moves to so that a
/// block's lines keep `orphans` lines before the break and `widows`
/// after it, when that leaves something on the current page (otherwise
/// the rules are dropped, CSS Fragmentation 3 §4.4 rule 3).
fn widows_and_orphans(pieces: &[Piece], i: usize, start: f64) -> usize {
    let Some(Line {
        block,
        index: k,
        count: n,
        orphans,
        widows,
    }) = pieces[i].line
    else {
        return i;
    };
    let same = |p: &Piece| p.line.is_some_and(|l| l.block == block);
    // The block's first line on this page (its lines are consecutive).
    let mut first = i;
    while first > 0 && same(&pieces[first - 1]) && pieces[first - 1].top >= start - EPSILON {
        first -= 1;
    }
    let first_index = pieces[first].line.map_or(k, |l| l.index);
    // Widows: move the break earlier so `widows` lines follow it.
    let mut wanted = k;
    if n - wanted < widows {
        wanted = n.saturating_sub(widows);
    }
    // Orphans: keep `orphans` lines before the break, or move the block.
    if wanted < first_index + orphans {
        wanted = first_index;
    }
    let at = i.saturating_sub(k.saturating_sub(wanted)).max(first);
    if pieces[at].top > start + EPSILON && same(&pieces[at]) {
        at
    } else {
        i
    }
}

impl BlockLayout {
    /// This layout, which must be unscrolled, with the page that starts
    /// at `start` at the top of a `viewport`-sized page area: everything
    /// but fixed-position boxes moves up by `start`.
    pub fn page(&self, viewport: CssSize, start: f64) -> Result<Self, FlowError> {
        let mut positions = ScrollPositions::new();
        positions.set_viewport(0.0, start);
        self.shifted(viewport, &positions, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(block: usize, tops: &[f64]) -> Vec<Piece> {
        tops.iter()
            .enumerate()
            .map(|(k, &t)| Piece {
                top: t,
                bottom: t + 10.0,
                line: Some(Line {
                    block,
                    index: k,
                    count: tops.len(),
                    orphans: 2,
                    widows: 2,
                }),
            })
            .collect()
    }

    #[test]
    fn breaks_before_the_piece_that_crosses_the_page_end() {
        let pieces = lines(0, &[0.0, 10.0, 20.0, 30.0, 40.0, 50.0]);
        assert_eq!(breaks(&pieces, &[], 25.0, 0.0), [0.0, 20.0, 40.0]);
    }

    #[test]
    fn forced_breaks_start_a_page() {
        let mut pieces = lines(0, &[0.0, 10.0]);
        pieces.extend(lines(1, &[20.0]));
        assert_eq!(breaks(&pieces, &[20.0], 100.0, 0.0), [0.0, 20.0]);
        // A forced break before the first piece is ignored.
        assert_eq!(breaks(&pieces, &[0.0], 100.0, 0.0), [0.0]);
    }

    #[test]
    fn widows_pull_lines_to_the_next_page() {
        // Five lines, page of 45: four fit, one would be a widow.
        let pieces = lines(0, &[0.0, 10.0, 20.0, 30.0, 40.0]);
        assert_eq!(breaks(&pieces, &[], 45.0, 0.0), [0.0, 30.0]);
    }

    #[test]
    fn orphans_push_the_block_to_the_next_page() {
        // A block before, then a block whose first line alone fits.
        let mut pieces = lines(0, &[0.0, 10.0, 20.0]);
        pieces.extend(lines(1, &[30.0, 40.0, 50.0, 60.0]));
        assert_eq!(breaks(&pieces, &[], 45.0, 0.0), [0.0, 30.0]);
    }

    #[test]
    fn space_without_pieces_is_sliced_before_a_forced_break() {
        // A line, then a 1,500px box with no pieces, then a forced break.
        let mut pieces = lines(0, &[0.0]);
        pieces.extend(lines(1, &[1_500.0]));
        assert_eq!(
            breaks(&pieces, &[1_500.0], 1_000.0, 1_510.0),
            [0.0, 1_000.0, 1_500.0]
        );
        // Content past the last piece gets its pages.
        assert_eq!(
            breaks(&lines(0, &[0.0]), &[], 100.0, 250.0),
            [0.0, 100.0, 200.0]
        );
    }

    #[test]
    fn tall_pieces_are_sliced() {
        let pieces = [Piece {
            top: 0.0,
            bottom: 95.0,
            line: None,
        }];
        assert_eq!(breaks(&pieces, &[], 40.0, 0.0), [0.0, 40.0, 80.0]);
    }
}
