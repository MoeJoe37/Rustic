//! Table layout (CSS 2.2 §17, CSS Tables 3 Editor's Draft reviewed
//! 2026-11-27) as a formatting context inside the block walk.
//!
//! A table's frame drives a small state machine, like grid layout. Its rows
//! are gathered in display order (header groups first, footer groups last)
//! and cells are given slots with the HTML table processing model's
//! `colspan`/`rowspan` rules (a `rowspan` stops at the end of its row
//! group, `0` spans to it). Columns are sized with the automatic algorithm
//! from the cells' min/max-content contributions (spanning cells widen the
//! columns they cross in proportion to their maximum widths), or with the
//! fixed algorithm from the first row when `table-layout: fixed` has a
//! definite width. Captions and cells are then laid out at their widths;
//! rows take the tallest cell (with baseline alignment), spanning cells
//! grow the rows they span, a taller specified table height is shared by the
//! rows, and `vertical-align` moves a cell's content inside its slot.
//!
//! [`fixup`] generates anonymous table, row and cell boxes while flow nodes
//! are built. The separated borders model only: `border-collapse: collapse`
//! uses no spacing and keeps every border; column widths, percentages,
//! `visibility: collapse` and `empty-cells` are later steps (TD-211).

use rustic_css::{
    BorderCollapse, BorderStyle, CaptionSide, Direction, LengthPercentage, PropertyId as P,
    PropertyValue as V, TableLayout, VerticalAlign, VerticalAlignKeyword,
};
use rustic_style::ComputedStyle;

use super::{Bfc, Engine, FlowError, Frame, Item, Work};
use crate::height::HeightConstraint;
use crate::intrinsic::{self, Intrinsic, Resolver, Sizing};
use crate::sizing::{box_edges, lp, measure_in_band};
use crate::{BlockMeasure, CssPx, Edges};
use crate::{BoxKind, BoxSnapshot};

const EMPTY: BlockMeasure = BlockMeasure {
    content_width: CssPx::ZERO,
    margin: NO_EDGES,
    padding: NO_EDGES,
    border: NO_EDGES,
};
const NO_EDGES: Edges = Edges {
    top: CssPx::ZERO,
    right: CssPx::ZERO,
    bottom: CssPx::ZERO,
    left: CssPx::ZERO,
};

/// Columns past this are dropped with their cells' remaining span (the
/// HTML model caps `colspan` at 1000 but not the column count).
const MAX_COLUMNS: usize = 10_000;

/// The table role of a flow node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TablePart {
    Table,
    Caption,
    HeaderGroup,
    BodyGroup,
    FooterGroup,
    Row,
    Cell,
    /// A column or column group: no layout of its own yet.
    Column,
}

impl TablePart {
    pub(super) fn of(display: rustic_css::Display) -> Option<Self> {
        use rustic_css::Display as D;
        Some(match display {
            D::Table | D::InlineTable => Self::Table,
            D::TableCaption => Self::Caption,
            D::TableHeaderGroup => Self::HeaderGroup,
            D::TableRowGroup => Self::BodyGroup,
            D::TableFooterGroup => Self::FooterGroup,
            D::TableRow => Self::Row,
            D::TableCell => Self::Cell,
            D::TableColumn | D::TableColumnGroup => Self::Column,
            _ => return None,
        })
    }

    fn group(self) -> bool {
        matches!(
            self,
            Self::HeaderGroup | Self::BodyGroup | Self::FooterGroup
        )
    }

    /// Whether a box of this role may be a child of `parent` without
    /// anonymous table boxes (CSS Tables 3 §3.9, not implemented yet).
    pub(super) fn fits_in(self, parent: Option<Self>) -> bool {
        match self {
            Self::Table => !matches!(
                parent,
                Some(Self::Table | Self::Row)
                    | Some(Self::HeaderGroup)
                    | Some(Self::BodyGroup)
                    | Some(Self::FooterGroup)
                    | Some(Self::Column)
            ),
            Self::Caption => parent == Some(Self::Table),
            Self::HeaderGroup | Self::BodyGroup | Self::FooterGroup => parent == Some(Self::Table),
            Self::Row => parent.is_some_and(|p| p == Self::Table || p.group()),
            Self::Cell => parent == Some(Self::Row),
            Self::Column => matches!(parent, Some(Self::Table | Self::Column)),
        }
    }

    /// Whether this role's children must all be table parts (whitespace
    /// aside): tables, row groups, rows and column groups.
    pub(super) fn needs_proper_children(self) -> bool {
        matches!(
            self,
            Self::Table
                | Self::HeaderGroup
                | Self::BodyGroup
                | Self::FooterGroup
                | Self::Row
                | Self::Column
        )
    }
}

/// One child after table fixup: a flattened item, or an anonymous table
/// box around items (fixed up again when it is built).
#[derive(Debug)]
pub(super) enum Out {
    Item(Item),
    Wrap(TablePart, Vec<Item>),
}

fn part_of(boxes: &[BoxSnapshot], item: Item) -> Option<TablePart> {
    match item {
        Item::Block(c) if boxes[c].natural_size().is_none() => match boxes[c].kind() {
            BoxKind::Element(d) => TablePart::of(d),
            BoxKind::Text => None,
        },
        _ => None,
    }
}

/// Generate anonymous table boxes among the flattened children `items` of
/// a box with table role `parent` (CSS Tables 3 §3.9.1): in a table, row
/// group or row, runs of other content are wrapped in an anonymous row
/// (cells in a table or group) or cell (other content in a row), and
/// whitespace-only runs are dropped; columns keep only columns. Elsewhere,
/// runs of table parts that are misparented (with the whitespace between
/// them) are wrapped in an anonymous table. Wrappers are fixed up again
/// when built, so a misparented cell becomes table, row and cell.
pub(super) fn fixup(
    parent: Option<TablePart>,
    boxes: &[BoxSnapshot],
    items: Vec<Item>,
    work: &mut Work<'_>,
) -> Result<Vec<Out>, FlowError> {
    let mut out = Vec::with_capacity(items.len());
    let mut run: Vec<Item> = Vec::new();
    let mut spaces: Vec<Item> = Vec::new();
    match parent.filter(|p| p.needs_proper_children()) {
        Some(p) => {
            let wrapper = match p {
                TablePart::Row => Some(TablePart::Cell),
                TablePart::Column => None,
                _ => Some(TablePart::Row),
            };
            let flush = |run: &mut Vec<Item>, out: &mut Vec<Out>| {
                let content = run.iter().any(|i| !matches!(i, Item::Whitespace(_)));
                let taken = std::mem::take(run);
                if let (true, Some(w)) = (content, wrapper) {
                    out.push(Out::Wrap(w, taken));
                }
            };
            for item in items {
                work.charge(1)?;
                if part_of(boxes, item).is_some_and(|c| c.fits_in(Some(p))) {
                    flush(&mut run, &mut out);
                    out.push(Out::Item(item));
                } else {
                    run.push(item);
                }
            }
            flush(&mut run, &mut out);
        }
        None => {
            for item in items {
                work.charge(1)?;
                let misparented = part_of(boxes, item).is_some_and(|c| !c.fits_in(parent));
                if misparented {
                    run.append(&mut spaces);
                    run.push(item);
                } else if matches!(item, Item::Whitespace(_)) && !run.is_empty() {
                    spaces.push(item);
                } else {
                    if !run.is_empty() {
                        out.push(Out::Wrap(TablePart::Table, std::mem::take(&mut run)));
                    }
                    out.extend(spaces.drain(..).map(Out::Item));
                    out.push(Out::Item(item));
                }
            }
            if !run.is_empty() {
                out.push(Out::Wrap(TablePart::Table, run));
            }
            out.extend(spaces.into_iter().map(Out::Item));
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Align {
    Baseline,
    Top,
    Middle,
    Bottom,
}

fn cell_align(style: &ComputedStyle) -> Align {
    match style.get(P::VerticalAlign) {
        V::VerticalAlign(VerticalAlign::Keyword(k)) => match k {
            VerticalAlignKeyword::Top => Align::Top,
            VerticalAlignKeyword::Middle => Align::Middle,
            VerticalAlignKeyword::Bottom => Align::Bottom,
            // `sub`, `super`, `text-top`, `text-bottom` and lengths act as
            // `baseline` in cells (CSS 2.2 §17.5.3).
            _ => Align::Baseline,
        },
        _ => Align::Baseline,
    }
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    node: usize,
    row: usize,
    column: usize,
    rows: usize,
    columns: usize,
    align: Align,
    /// Outer (border-box) min/max-content contributions.
    min: f64,
    max: f64,
    /// A percentage `width`, if any.
    percent: Option<f64>,
    /// A fixed `width`.
    fixed: bool,
    measure: BlockMeasure,
    /// Content height from the latest layout.
    natural: f64,
    baseline: Option<f64>,
}

impl Cell {
    fn horizontal_extras(&self) -> f64 {
        let m = &self.measure;
        m.padding.left.get() + m.padding.right.get() + m.border.left.get() + m.border.right.get()
    }
    fn vertical_extras(&self) -> f64 {
        let m = &self.measure;
        m.padding.top.get() + m.padding.bottom.get() + m.border.top.get() + m.border.bottom.get()
    }
}

#[derive(Clone, Copy, Debug)]
struct Caption {
    node: usize,
    bottom: bool,
    measure: BlockMeasure,
    natural: f64,
}

#[derive(Clone, Copy, Debug)]
struct Group {
    /// `None` for rows directly in the table.
    node: Option<usize>,
    rows: (usize, usize),
}

#[derive(Clone, Copy, Debug)]
struct Row {
    node: usize,
    /// Specified height (a minimum).
    minimum: f64,
}

#[derive(Clone, Copy, Debug)]
enum Target {
    Cell(usize),
    Caption(usize),
}

/// The table's rows, groups, cells in slots and captions.
struct Structure {
    /// Widths of the columns `<col>`/`<colgroup>` boxes define, in order.
    column_widths: Vec<Option<ColumnWidth>>,
    /// Those columns' `visibility: collapse`.
    column_collapsed: Vec<bool>,
    groups: Vec<Group>,
    rows: Vec<Row>,
    cells: Vec<Cell>,
    captions: Vec<Caption>,
    columns: usize,
}

/// One table's layout state.
pub(super) struct TableRun {
    table: usize,
    direction: Direction,
    /// Content-box width.
    width: f64,
    spacing: (f64, f64),
    structure: Structure,
    /// Column left edges (physical, in the content box).
    lefts: Vec<f64>,
    queue: Vec<Target>,
    current: Option<Target>,
}

/// `border-spacing` in pixels; zero in the collapsing model.
fn spacing(style: &ComputedStyle) -> Result<(f64, f64), FlowError> {
    if matches!(
        style.get(P::BorderCollapse),
        V::BorderCollapse(BorderCollapse::Collapse)
    ) {
        return Ok((0.0, 0.0));
    }
    match style.get(P::BorderSpacing) {
        V::BorderSpacing(h, v) => Ok((lp(h, 0.0)?.max(0.0), lp(v, 0.0)?.max(0.0))),
        _ => Err(FlowError::InvalidSnapshot),
    }
}

/// `table-layout: fixed` with a width that is not `auto` (CSS 2.2 §17.5.2).
fn fixed_layout(style: &ComputedStyle) -> Result<bool, FlowError> {
    Ok(matches!(
        style.get(P::TableLayout),
        V::TableLayout(TableLayout::Fixed)
    ) && !matches!(Sizing::read(style, P::Width)?, Sizing::Initial))
}

/// `visibility: collapse` on a row or column.
fn is_collapsed(style: &ComputedStyle) -> bool {
    matches!(
        style.get(P::Visibility),
        V::Visibility(rustic_css::Visibility::Collapse)
    )
}

/// `border-collapse: collapse`.
fn collapses(style: &ComputedStyle) -> bool {
    matches!(
        style.get(P::BorderCollapse),
        V::BorderCollapse(BorderCollapse::Collapse)
    )
}

/// One border competing for a grid line (CSS 2.2 §17.6.2.1).
#[derive(Clone, Copy, Debug)]
struct Candidate {
    width: f64,
    style: BorderStyle,
    /// The box (flow node) and its side (top, right, bottom, left) that
    /// supply the style and color.
    node: usize,
    side: u8,
}

const SIDES: [(P, P); 4] = [
    (P::BorderTopWidth, P::BorderTopStyle),
    (P::BorderRightWidth, P::BorderRightStyle),
    (P::BorderBottomWidth, P::BorderBottomStyle),
    (P::BorderLeftWidth, P::BorderLeftStyle),
];

fn candidate(style: &ComputedStyle, node: usize, side: u8) -> Result<Candidate, FlowError> {
    let (w, st) = SIDES[side as usize];
    let style_value = match style.get(st) {
        V::BorderStyle(b) => *b,
        _ => return Err(FlowError::InvalidSnapshot),
    };
    Ok(Candidate {
        width: crate::sizing::border(style, w)?.get(),
        style: style_value,
        node,
        side,
    })
}

fn style_rank(s: BorderStyle) -> u8 {
    match s {
        BorderStyle::Double => 8,
        BorderStyle::Solid => 7,
        BorderStyle::Dashed => 6,
        BorderStyle::Dotted => 5,
        BorderStyle::Ridge => 4,
        BorderStyle::Outset => 3,
        BorderStyle::Groove => 2,
        BorderStyle::Inset => 1,
        BorderStyle::None | BorderStyle::Hidden => 0,
    }
}

/// The winning border among `list` (earlier entries win ties: cells, then
/// rows, row groups and the table): `hidden` suppresses the line, `none`
/// loses, then the wider border, then the style order (§17.6.2.1).
fn resolve(list: &[Candidate]) -> Option<Candidate> {
    if list.iter().any(|c| c.style == BorderStyle::Hidden) {
        return None;
    }
    let mut best: Option<Candidate> = None;
    for &c in list {
        if c.style == BorderStyle::None || c.width <= 0.0 {
            continue;
        }
        let better = match best {
            None => true,
            Some(b) => {
                c.width > b.width
                    || (c.width == b.width && style_rank(c.style) > style_rank(b.style))
            }
        };
        if better {
            best = Some(c);
        }
    }
    best
}

/// Total spacing around `count` columns or rows.
fn gaps(count: usize, space: f64) -> f64 {
    if count == 0 {
        0.0
    } else {
        space * (count as f64 + 1.0)
    }
}

/// Add `extra` over `targets` in proportion to `weights` (evenly when the
/// weights are all zero).
fn share(targets: &mut [f64], weights: &[f64], extra: f64) {
    if targets.is_empty() || extra <= 0.0 {
        return;
    }
    let total: f64 = weights.iter().sum();
    let n = targets.len() as f64;
    for (t, w) in targets.iter_mut().zip(weights) {
        *t += if total > 0.0 {
            extra * w / total
        } else {
            extra / n
        };
    }
}

/// A column's or cell's specified width.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ColumnWidth {
    Pixels(f64),
    Percent(f64),
}

/// A box's `width` as a column width: a fixed length (border box, adding
/// `extras`) or a percentage; `None` for `auto`, keywords and mixed `calc()`.
fn column_width(style: &ComputedStyle, extras: f64) -> Result<Option<ColumnWidth>, FlowError> {
    Ok(match Sizing::read(style, P::Width)? {
        Sizing::Length(LengthPercentage::Percentage(p)) => Some(ColumnWidth::Percent(p.max(0.0))),
        Sizing::Length(v) if !intrinsic::has_percentage(v) => {
            let r = Resolver::new(style, None, extras, Intrinsic::default());
            r.resolve(Sizing::Length(v), 0.0)?
                .map(|w| ColumnWidth::Pixels(w + extras))
        }
        _ => None,
    })
}

/// Per-column bounds for the automatic algorithm.
#[derive(Clone, Debug, PartialEq)]
struct Bounds {
    min: Vec<f64>,
    max: Vec<f64>,
    /// Percentage widths (0 for none), capped so they total at most 100.
    percent: Vec<f64>,
    /// Columns with a fixed width from a column box or a single-column cell.
    fixed: Vec<bool>,
}

/// Column minimum and maximum widths from the cells (CSS 2.2 §17.5.2.2):
/// single-column cells first, then spanning cells by increasing span.
fn column_bounds(
    cells: &[Cell],
    columns: usize,
    space: f64,
    specified: &[Option<ColumnWidth>],
) -> Bounds {
    let mut min = vec![0.0_f64; columns];
    let mut max = vec![0.0_f64; columns];
    let mut percent = vec![0.0_f64; columns];
    let mut fixed = vec![false; columns];
    let mut spanning: Vec<&Cell> = Vec::new();
    for c in cells {
        if c.columns == 1 {
            min[c.column] = min[c.column].max(c.min);
            max[c.column] = max[c.column].max(c.max);
            if let Some(p) = c.percent {
                percent[c.column] = percent[c.column].max(p);
            }
            fixed[c.column] |= c.fixed;
        } else {
            spanning.push(c);
        }
    }
    // Column boxes' widths: a fixed width is the column's preferred width
    // (never below its minimum), a percentage like a cell's.
    for (i, w) in specified.iter().enumerate().take(columns) {
        match w {
            Some(ColumnWidth::Pixels(w)) => {
                max[i] = min[i].max(*w);
                fixed[i] = true;
            }
            Some(ColumnWidth::Percent(p)) => percent[i] = percent[i].max(*p),
            None => {}
        }
    }
    spanning.sort_by_key(|c| c.columns);
    for c in spanning {
        let range = c.column..c.column + c.columns;
        let inner = space * (c.columns as f64 - 1.0);
        let weights: Vec<f64> = max[range.clone()].to_vec();
        let have: f64 = min[range.clone()].iter().sum::<f64>() + inner;
        share(&mut min[range.clone()], &weights, c.min - have);
        let have: f64 = max[range.clone()].iter().sum::<f64>() + inner;
        let weights: Vec<f64> = max[range.clone()].to_vec();
        share(&mut max[range.clone()], &weights, c.max - have);
        for i in range {
            max[i] = max[i].max(min[i]);
        }
    }
    // Percentages beyond a total of 100% are dropped, in column order.
    let mut left = 100.0_f64;
    for p in &mut percent {
        *p = p.min(left);
        left -= *p;
    }
    Bounds {
        min,
        max,
        percent,
        fixed,
    }
}

/// The table's max-content width from its column bounds: percentage
/// columns widen it so each gets its share (CSS 2.2 §17.5.2.2's common
/// practice), without going below the sum of maximums.
fn max_content(b: &Bounds) -> f64 {
    let sum: f64 = b.max.iter().sum();
    let total: f64 = b.percent.iter().sum();
    let mut widest = sum;
    for (m, p) in b.max.iter().zip(&b.percent) {
        if *p > 0.0 {
            widest = widest.max(m * 100.0 / p);
        }
    }
    let others: f64 = b
        .max
        .iter()
        .zip(&b.percent)
        .filter(|(_, p)| **p == 0.0)
        .map(|(m, _)| m)
        .sum();
    if total > 0.0 && total < 100.0 {
        widest = widest.max(others * 100.0 / (100.0 - total));
    } else if total >= 100.0 && others > 0.0 {
        // No share is left for the other columns: as wide as possible.
        widest = f64::INFINITY;
    }
    widest.min(1e7)
}

/// Automatic column widths for `available` space between the spacing:
/// percentage columns take their share (at least their minimum), the
/// others share the rest by [`free_widths`]; without other columns, extra
/// space grows the percentage columns.
fn auto_widths(b: &Bounds, available: f64) -> Vec<f64> {
    let n = b.min.len();
    let fixed: Vec<usize> = (0..n).filter(|&i| b.percent[i] > 0.0).collect();
    if fixed.is_empty() {
        return free_widths(&b.min, &b.max, &b.fixed, available);
    }
    let mut out = vec![0.0; n];
    for &i in &fixed {
        out[i] = b.min[i].max(available * b.percent[i] / 100.0);
    }
    let others: Vec<usize> = (0..n).filter(|&i| b.percent[i] == 0.0).collect();
    let taken: f64 = fixed.iter().map(|&i| out[i]).sum();
    let others_min: f64 = others.iter().map(|&i| b.min[i]).sum();
    // Percentage columns shrink toward their minimums first.
    let deficit = taken + others_min - available;
    if deficit > 0.0 {
        let room: f64 = fixed.iter().map(|&i| out[i] - b.min[i]).sum();
        if room > 0.0 {
            let cut = deficit.min(room) / room;
            for &i in &fixed {
                out[i] -= (out[i] - b.min[i]) * cut;
            }
        }
    }
    let rest = available - fixed.iter().map(|&i| out[i]).sum::<f64>();
    if others.is_empty() {
        let weights: Vec<f64> = out.clone();
        share(&mut out, &weights, rest);
        return out;
    }
    let min: Vec<f64> = others.iter().map(|&i| b.min[i]).collect();
    let max: Vec<f64> = others.iter().map(|&i| b.max[i]).collect();
    let flags: Vec<bool> = others.iter().map(|&i| b.fixed[i]).collect();
    for (k, w) in free_widths(&min, &max, &flags, rest.max(0.0))
        .into_iter()
        .enumerate()
    {
        out[others[k]] = w;
    }
    out
}

/// Widths for columns without percentages: interpolate between minimums
/// and maximums, then grow by maximums.
fn free_widths(min: &[f64], max: &[f64], fixed: &[bool], available: f64) -> Vec<f64> {
    let (sum_min, sum_max): (f64, f64) = (min.iter().sum(), max.iter().sum());
    if available <= sum_min {
        return min.to_vec();
    }
    if available <= sum_max {
        let t = if sum_max > sum_min {
            (available - sum_min) / (sum_max - sum_min)
        } else {
            0.0
        };
        return min.iter().zip(max).map(|(a, b)| a + (b - a) * t).collect();
    }
    // Beyond the maximums, auto columns grow first (by their maximums, or
    // evenly when those are all zero); fixed-width columns only when every
    // column is fixed (CSS Tables 3 §3.10.5).
    let mut widths = max.to_vec();
    let any_auto = fixed.iter().any(|f| !f);
    let weights: Vec<f64> = max
        .iter()
        .zip(fixed)
        .map(|(&m, &f)| if f == any_auto { 0.0 } else { m })
        .collect();
    let weights = if weights.iter().sum::<f64>() > 0.0 {
        weights
    } else {
        fixed
            .iter()
            .map(|&f| if f == any_auto { 0.0 } else { 1.0 })
            .collect()
    };
    share(&mut widths, &weights, available - sum_max);
    widths
}

impl Engine<'_, '_> {
    /// Gather the table's rows, cells and captions and place cells in slots.
    fn table_structure(&mut self, t: usize) -> Result<Structure, FlowError> {
        let end = self.nodes[t].end;
        let mut captions = Vec::new();
        let mut column_widths: Vec<Option<ColumnWidth>> = Vec::new();
        let mut column_collapsed: Vec<bool> = Vec::new();
        // Groups in source order; direct rows join one implicit group per run.
        let mut source: Vec<(TablePart, Option<usize>, Vec<usize>)> = Vec::new();
        let mut c = t + 1;
        while c < end {
            self.work.charge(1)?;
            let next = self.nodes[c].end;
            match self.nodes[c].table {
                Some(TablePart::Column) => {
                    // A column group's columns are its `col` children, or
                    // `span` columns of its own width (HTML §4.9.3).
                    let own = column_width(self.nodes[c].style, 0.0)?;
                    let mut cols = Vec::new();
                    let mut k = c + 1;
                    while k < next {
                        self.work.charge(1)?;
                        if self.nodes[k].table == Some(TablePart::Column) {
                            cols.push(k);
                        }
                        k = self.nodes[k].end;
                    }
                    let list = if cols.is_empty() { vec![c] } else { cols };
                    for k in list {
                        let w = column_width(self.nodes[k].style, 0.0)?.or(own);
                        let span = (self.nodes[k].span.0 as usize).clamp(1, 1000);
                        self.work.charge(span)?;
                        if column_widths.len() + span <= MAX_COLUMNS {
                            column_widths.extend(std::iter::repeat_n(w, span));
                            let hidden = is_collapsed(self.nodes[k].style);
                            column_collapsed.extend(std::iter::repeat_n(hidden, span));
                        }
                    }
                }
                Some(TablePart::Caption) => {
                    let bottom = matches!(
                        self.nodes[c].style.get(P::CaptionSide),
                        V::CaptionSide(CaptionSide::Bottom)
                    );
                    captions.push(Caption {
                        node: c,
                        bottom,
                        measure: EMPTY,
                        natural: 0.0,
                    });
                }
                Some(TablePart::Row) => match source.last_mut() {
                    Some((TablePart::Row, None, rows)) => rows.push(c),
                    _ => source.push((TablePart::Row, None, vec![c])),
                },
                Some(part) if part.group() => {
                    let mut rows = Vec::new();
                    let mut r = c + 1;
                    while r < next {
                        self.work.charge(1)?;
                        if self.nodes[r].table == Some(TablePart::Row) {
                            rows.push(r);
                        }
                        r = self.nodes[r].end;
                    }
                    source.push((part, Some(c), rows));
                }
                _ => {}
            }
            c = next;
        }
        // Header groups display first and footer groups last (CSS 2.2 §17.2).
        let rank = |p: TablePart| match p {
            TablePart::HeaderGroup => 0,
            TablePart::FooterGroup => 2,
            _ => 1,
        };
        source.sort_by_key(|(p, _, _)| rank(*p));
        let mut groups = Vec::with_capacity(source.len());
        let mut rows = Vec::new();
        let mut cells = Vec::new();
        let mut busy: Vec<usize> = Vec::new();
        for (_, node, list) in source {
            let first = rows.len();
            let last = first + list.len();
            for (offset, &r) in list.iter().enumerate() {
                let index = first + offset;
                let style = self.nodes[r].style;
                let minimum = HeightConstraint::new(style, None, CssPx::ZERO)?
                    .specified()
                    .map_or(0.0, CssPx::get);
                rows.push(Row { node: r, minimum });
                let mut column = 0;
                let mut k = r + 1;
                while k < self.nodes[r].end {
                    self.work.charge(1)?;
                    let next = self.nodes[k].end;
                    if self.nodes[k].table != Some(TablePart::Cell) {
                        k = next;
                        continue;
                    }
                    while busy.get(column).is_some_and(|&until| until > index) {
                        column += 1;
                    }
                    if column >= MAX_COLUMNS {
                        k = next;
                        continue;
                    }
                    let (span_columns, span_rows) = self.nodes[k].span;
                    let span_columns = (span_columns as usize).clamp(1, MAX_COLUMNS - column);
                    let span_rows = match span_rows as usize {
                        0 => last - index,
                        n => n.min(last - index),
                    }
                    .max(1);
                    if busy.len() < column + span_columns {
                        busy.resize(column + span_columns, 0);
                    }
                    self.work.charge(span_columns)?;
                    for b in &mut busy[column..column + span_columns] {
                        *b = (*b).max(index + span_rows);
                    }
                    let n = &self.nodes[k];
                    let outer = intrinsic::outer_contribution(n.style, n.intrinsic)?;
                    // A cell's minimum is its min-content width or its
                    // `min-width`, never its `width` (CSS Tables 3 §3.10.3).
                    let extras = intrinsic::fixed_extras(n.style)?;
                    let (_, min_width, _) =
                        Resolver::new(n.style, None, extras, n.intrinsic).widths(0.0)?;
                    let min = n.intrinsic.min.max(min_width) + extras;
                    let specified = column_width(n.style, extras)?;
                    let percent = match specified {
                        Some(ColumnWidth::Percent(p)) => Some(p),
                        _ => None,
                    };
                    let fixed = matches!(specified, Some(ColumnWidth::Pixels(_)));
                    cells.push(Cell {
                        node: k,
                        row: index,
                        column,
                        rows: span_rows,
                        columns: span_columns,
                        align: cell_align(n.style),
                        min,
                        max: outer.max.max(min),
                        percent,
                        fixed,
                        measure: EMPTY,
                        natural: 0.0,
                        baseline: None,
                    });
                    column += span_columns;
                    k = next;
                }
            }
            // Rows spanning into the next group are cut at its start.
            for b in &mut busy {
                *b = (*b).min(last);
            }
            groups.push(Group {
                node,
                rows: (first, last),
            });
        }
        let columns = busy.len().max(column_widths.len());
        Ok(Structure {
            column_widths,
            column_collapsed,
            groups,
            rows,
            cells,
            captions,
            columns,
        })
    }

    /// The table's content-box min/max-content widths.
    pub(super) fn table_intrinsic(&mut self, t: usize) -> Result<Intrinsic, FlowError> {
        let space = spacing(self.nodes[t].style)?.0;
        let s = self.table_structure(t)?;
        let mut result = if fixed_layout(self.nodes[t].style)? {
            // Only the first row's fixed widths count (§17.5.2.1).
            let widths = self.column_widths(t, &s, 0.0, space)?;
            let w = widths.iter().sum::<f64>() + gaps(s.columns, space);
            Intrinsic { min: w, max: w }
        } else {
            let b = column_bounds(&s.cells, s.columns, space, &s.column_widths);
            Intrinsic {
                min: b.min.iter().sum::<f64>() + gaps(s.columns, space),
                max: max_content(&b) + gaps(s.columns, space),
            }
        };
        for caption in &s.captions {
            let n = &self.nodes[caption.node];
            let outer = intrinsic::outer_contribution(n.style, n.intrinsic)?;
            result.min = result.min.max(outer.min);
        }
        result.max = result.max.max(result.min);
        Ok(result)
    }

    /// The used content-box width of a block-level table in `available`
    /// space (after its margins, padding and borders): its specified width
    /// or shrink-to-fit, never below its minimum width (CSS 2.2 §17.5.2).
    pub(super) fn table_width(&self, t: usize, containing: f64) -> Result<f64, FlowError> {
        let n = &self.nodes[t];
        let style = n.style;
        let (padding, border) = box_edges(style, containing)?;
        let extras =
            padding.left.get() + padding.right.get() + border.left.get() + border.right.get();
        let margin = |p| -> Result<f64, FlowError> {
            Ok(crate::sizing::auto(style, p, containing)?.unwrap_or(0.0))
        };
        let available = containing - margin(P::MarginLeft)? - margin(P::MarginRight)? - extras;
        let resolver = Resolver::new(style, Some(containing), extras, n.intrinsic);
        let (specified, minimum, maximum) = resolver.widths(available)?;
        let tentative = specified.unwrap_or_else(|| n.intrinsic.fit(available));
        Ok(maximum
            .map_or(tentative, |m| tentative.min(m))
            .max(minimum)
            .max(n.intrinsic.min)
            .max(0.0))
    }

    /// Column widths for content width `width` (CSS 2.2 §17.5.2).
    fn column_widths(
        &mut self,
        t: usize,
        s: &Structure,
        width: f64,
        space: f64,
    ) -> Result<Vec<f64>, FlowError> {
        let available = (width - gaps(s.columns, space)).max(0.0);
        if !fixed_layout(self.nodes[t].style)? {
            let b = column_bounds(&s.cells, s.columns, space, &s.column_widths);
            return Ok(auto_widths(&b, available));
        }
        // Fixed layout: the first row's cells with a fixed width set their
        // columns; the other columns share what is left (§17.5.2.1).
        let mut widths: Vec<Option<f64>> = vec![None; s.columns];
        let mut percent = vec![false; s.columns];
        // Column boxes first, then the first row's cells (§17.5.2.1).
        for (i, w) in s.column_widths.iter().enumerate().take(s.columns) {
            widths[i] = match w {
                Some(ColumnWidth::Pixels(w)) => Some(*w),
                Some(ColumnWidth::Percent(p)) => {
                    percent[i] = true;
                    Some(available * p / 100.0)
                }
                None => None,
            };
        }
        for c in s.cells.iter().filter(|c| c.row == 0) {
            if widths[c.column..c.column + c.columns]
                .iter()
                .any(Option::is_some)
            {
                continue;
            }
            self.work.charge(1)?;
            let n = &self.nodes[c.node];
            let w = match Sizing::read(n.style, P::Width)? {
                Sizing::Length(v) if !intrinsic::has_percentage(v) => {
                    let extras = intrinsic::fixed_extras(n.style)?;
                    let r = Resolver::new(n.style, None, extras, n.intrinsic);
                    r.resolve(Sizing::Length(v), 0.0)?.map(|w| w + extras)
                }
                Sizing::Length(LengthPercentage::Percentage(p)) => {
                    percent[c.column..c.column + c.columns].fill(true);
                    Some(available * p / 100.0)
                }
                _ => None,
            };
            if let Some(w) = w {
                let each = (w - space * (c.columns as f64 - 1.0)).max(0.0) / c.columns as f64;
                for slot in &mut widths[c.column..c.column + c.columns] {
                    *slot = Some(each);
                }
            }
        }
        let used: f64 = widths.iter().flatten().sum();
        let free = (available - used).max(0.0);
        let auto = widths.iter().filter(|w| w.is_none()).count();
        let mut out: Vec<f64> = widths
            .iter()
            .map(|w| w.unwrap_or(if auto > 0 { free / auto as f64 } else { 0.0 }))
            .collect();
        if auto == 0 {
            // Excess goes to the fixed-length columns, else the percentage
            // ones (CSS Tables 3 §3.10.5).
            let fixed = percent.iter().any(|p| !p);
            let weights: Vec<f64> = out
                .iter()
                .zip(&percent)
                .map(|(&w, &p)| if p == fixed { 0.0 } else { w })
                .collect();
            share(&mut out, &weights, free);
        }
        Ok(out)
    }

    /// Start laying out table `t`, whose width is already set. Returns its
    /// index in `self.tables`.
    pub(super) fn start_table(&mut self, t: usize) -> Result<usize, FlowError> {
        let collapse = collapses(self.nodes[t].style);
        if collapse {
            // The table's border moves into its outer cells and its padding
            // does not apply (CSS 2.2 §17.6.2): the grid fills the border box.
            let n = &mut self.nodes[t];
            let m = &mut n.measure;
            m.content_width = m
                .content_width
                .checked_add(m.padding.left)?
                .checked_add(m.padding.right)?
                .checked_add(m.border.left)?
                .checked_add(m.border.right)?;
            m.padding = Edges::default();
            m.border = Edges::default();
        }
        let width = self.nodes[t].measure.content_width.get();
        let direction = self.nodes[t].direction;
        let space = spacing(self.nodes[t].style)?;
        let mut s = self.table_structure(t)?;
        let mut widths = self.column_widths(t, &s, width, space.0)?;
        // `visibility: collapse` columns take no space (CSS 2.2 §17.5.5).
        let hidden = |i: usize| s.column_collapsed.get(i).copied().unwrap_or(false);
        for (i, w) in widths.iter_mut().enumerate() {
            if hidden(i) {
                *w = 0.0;
            }
        }
        // Left edges from the inline start, mirrored in RTL.
        let mut lefts = Vec::with_capacity(widths.len());
        let mut x = space.0;
        for (i, &w) in widths.iter().enumerate() {
            lefts.push(match direction {
                Direction::Ltr => x,
                Direction::Rtl => width - x - w,
            });
            if !hidden(i) {
                x += w + space.0;
            }
        }
        let mut queue = Vec::with_capacity(s.cells.len() + s.captions.len());
        for (i, caption) in s.captions.iter_mut().enumerate() {
            let n = &self.nodes[caption.node];
            caption.measure = measure_in_band(
                n.style,
                CssPx::new(width)?,
                direction,
                (0.0, 0.0),
                Some(n.intrinsic),
                None,
            )?;
            queue.push(Target::Caption(i));
        }
        for (i, cell) in s.cells.iter_mut().enumerate() {
            let n = &self.nodes[cell.node];
            // Percentages resolve against the row's width (CSS Tables 3
            // §3.7.1): the table's content box inside the spacing.
            let row_width = (width - 2.0 * space.0).max(0.0);
            let (padding, border) = box_edges(n.style, row_width)?;
            cell.measure = BlockMeasure {
                content_width: CssPx::ZERO,
                margin: Edges::default(),
                padding,
                border,
            };
            let span = widths[cell.column..cell.column + cell.columns]
                .iter()
                .sum::<f64>()
                + space.0 * (cell.columns as f64 - 1.0);
            cell.measure.content_width = CssPx::new((span - cell.horizontal_extras()).max(0.0))?;
            queue.push(Target::Cell(i));
        }
        if collapse {
            self.collapse_borders(t, &mut s, &widths, space.0)?;
        }
        queue.reverse();
        self.tables.push(TableRun {
            table: t,
            direction,
            width,
            spacing: space,
            structure: s,
            lefts,
            queue,
            current: None,
        });
        Ok(self.tables.len() - 1)
    }

    /// Advance table `k`: push the next cell or caption frame and return
    /// `None`, or finish and return the table's natural content height.
    pub(super) fn table_step(
        &mut self,
        frames: &mut Vec<Frame>,
        bfcs: &mut Vec<Bfc>,
        k: usize,
    ) -> Result<Option<f64>, FlowError> {
        self.work.charge(1)?;
        if let Some(target) = self.tables[k].queue.pop() {
            let s = &self.tables[k].structure;
            let (node, measure) = match target {
                Target::Cell(i) => (s.cells[i].node, s.cells[i].measure),
                Target::Caption(i) => (s.captions[i].node, s.captions[i].measure),
            };
            let n = &mut self.nodes[node];
            n.measure = measure;
            n.height = Some(HeightConstraint::solved(None));
            n.top_resolved = true;
            self.tables[k].current = Some(target);
            frames.push(self.root_frame(node)?);
            bfcs.push(Bfc::default());
            return Ok(None);
        }
        let natural = self.finish_table(k)?;
        if self.tables.len() != k + 1 {
            return Err(FlowError::InvalidSnapshot);
        }
        self.tables.pop();
        Ok(Some(natural))
    }

    /// Record the natural content height of the cell or caption just laid
    /// out.
    pub(super) fn table_item_done(
        &mut self,
        k: usize,
        node: usize,
        natural: f64,
    ) -> Result<(), FlowError> {
        let target = self.tables[k]
            .current
            .take()
            .ok_or(FlowError::InvalidSnapshot)?;
        match target {
            Target::Cell(i) => {
                if self.tables[k].structure.cells[i].node != node {
                    return Err(FlowError::InvalidSnapshot);
                }
                let baseline = self.content_baseline(node, false)?;
                let cell = &mut self.tables[k].structure.cells[i];
                cell.natural = natural;
                cell.baseline = baseline;
            }
            Target::Caption(i) => {
                let caption = &mut self.tables[k].structure.captions[i];
                if caption.node != node {
                    return Err(FlowError::InvalidSnapshot);
                }
                caption.natural = natural;
            }
        }
        Ok(())
    }

    /// Size the rows, place every part and return the content height.
    fn finish_table(&mut self, k: usize) -> Result<f64, FlowError> {
        let t = self.tables[k].table;
        let (h_space, v_space) = self.tables[k].spacing;
        let width = self.tables[k].width;
        let mut s = std::mem::replace(
            &mut self.tables[k].structure,
            Structure {
                column_widths: Vec::new(),
                column_collapsed: Vec::new(),
                groups: Vec::new(),
                rows: Vec::new(),
                cells: Vec::new(),
                captions: Vec::new(),
                columns: 0,
            },
        );
        // Cell border-box heights (a specified height is a minimum).
        let mut heights = Vec::with_capacity(s.cells.len());
        for cell in &s.cells {
            self.work.charge(1)?;
            let n = &self.nodes[cell.node];
            let extras = cell.vertical_extras();
            let constraint = HeightConstraint::new(n.style, None, CssPx::new(extras)?)?;
            let content = constraint
                .used(CssPx::new(cell.natural.max(0.0))?)
                .get()
                .max(cell.natural);
            heights.push(content + extras);
        }
        // Rows: single-row cells and baselines first (CSS 2.2 §17.5.3).
        let count = s.rows.len();
        let mut row_h: Vec<f64> = s.rows.iter().map(|r| r.minimum).collect();
        let mut above = vec![0.0_f64; count];
        let mut below = vec![0.0_f64; count];
        let ascent = |cell: &Cell, height: f64| {
            let top = cell.measure.border.top.get() + cell.measure.padding.top.get();
            top + cell.baseline.unwrap_or(height - cell.vertical_extras())
        };
        for (cell, &h) in s.cells.iter().zip(&heights) {
            if cell.align == Align::Baseline {
                let a = ascent(cell, h);
                above[cell.row] = above[cell.row].max(a);
                if cell.rows == 1 {
                    below[cell.row] = below[cell.row].max(h - a);
                }
            }
            if cell.rows == 1 {
                row_h[cell.row] = row_h[cell.row].max(h);
            }
        }
        for r in 0..count {
            row_h[r] = row_h[r].max(above[r] + below[r]);
        }
        let mut order: Vec<usize> = (0..s.cells.len())
            .filter(|&i| s.cells[i].rows > 1)
            .collect();
        order.sort_by_key(|&i| s.cells[i].rows);
        for i in order {
            self.work.charge(s.cells[i].rows)?;
            let c = &s.cells[i];
            let range = c.row..c.row + c.rows;
            let have = row_h[range.clone()].iter().sum::<f64>() + v_space * (c.rows as f64 - 1.0);
            let weights = row_h[range.clone()].to_vec();
            share(&mut row_h[range], &weights, heights[i] - have);
        }
        // A taller specified table height is shared by the rows.
        let captions: f64 = s
            .captions
            .iter()
            .map(|c| {
                let m = &c.measure;
                m.margin.top.get()
                    + m.border.top.get()
                    + m.padding.top.get()
                    + c.natural
                    + m.padding.bottom.get()
                    + m.border.bottom.get()
                    + m.margin.bottom.get()
            })
            .sum();
        let grid = |row_h: &[f64]| row_h.iter().sum::<f64>() + gaps(count, v_space);
        let constraint = self.nodes[t].constraint()?;
        if count > 0 {
            if let Some(h) = constraint.specified() {
                let extra = constraint.used(h).get() - captions - grid(&row_h);
                let weights = row_h.clone();
                share(&mut row_h, &weights, extra);
            }
        }
        // Row tops in the table's content box, captions above and below.
        let mut y = 0.0;
        for caption in s.captions.iter_mut().filter(|c| !c.bottom) {
            y = self.place_caption(caption, y)?;
        }
        let grid_top = y;
        // `visibility: collapse` rows take no space (CSS 2.2 §17.5.5).
        let collapsed: Vec<bool> = s
            .rows
            .iter()
            .map(|r| is_collapsed(self.nodes[r.node].style))
            .collect();
        for (h, &c) in row_h.iter_mut().zip(&collapsed) {
            if c {
                *h = 0.0;
            }
        }
        let mut tops = Vec::with_capacity(count);
        if count > 0 {
            y += v_space;
            for (&h, &c) in row_h.iter().zip(&collapsed) {
                tops.push(y);
                if !c {
                    y += h + v_space;
                }
            }
        }
        for caption in s.captions.iter_mut().filter(|c| c.bottom) {
            y = self.place_caption(caption, y)?;
        }
        let inner = (width - 2.0 * h_space).max(0.0);
        let lead = if s.columns == 0 { 0.0 } else { h_space };
        let row_span = |a: usize, b: usize| tops[b - 1] + row_h[b - 1] - tops[a];
        // Groups and rows.
        for group in &s.groups {
            self.work.charge(1)?;
            let (a, b) = group.rows;
            let (top, height) = if a < b {
                (tops[a], row_span(a, b))
            } else {
                (grid_top, 0.0)
            };
            if let Some(g) = group.node {
                self.set_box(g, (lead, top), inner, height)?;
            }
            for r in a..b {
                let origin = match group.node {
                    Some(_) => (0.0, tops[r] - top),
                    None => (lead, tops[r]),
                };
                self.set_box(s.rows[r].node, origin, inner, row_h[r])?;
            }
        }
        // Cells, relative to their first row.
        for (cell, &h) in s.cells.iter_mut().zip(&heights) {
            self.work.charge(1)?;
            let slot = row_span(cell.row, cell.row + cell.rows);
            let content = h - cell.vertical_extras();
            let free = (slot - h).max(0.0);
            let offset = match cell.align {
                Align::Top => 0.0,
                Align::Middle => free / 2.0,
                Align::Bottom => free,
                Align::Baseline => (above[cell.row] - ascent(cell, h)).clamp(0.0, free),
            };
            let x = match self.tables[k].direction {
                Direction::Ltr => self.tables[k].lefts[cell.column],
                Direction::Rtl => self.tables[k].lefts[cell.column + cell.columns - 1],
            };
            // `empty-cells: hide` in the separated model: an empty cell
            // paints no background or border (CSS 2.2 §17.6.1.1).
            let empty = self.nodes[cell.node].end == cell.node + 1
                && self.nodes[cell.node]
                    .inline
                    .is_none_or(|k| !self.ifcs[k].has_content);
            let hide = empty
                && !collapses(self.nodes[t].style)
                && matches!(
                    self.nodes[cell.node].style.get(P::EmptyCells),
                    V::EmptyCells(rustic_css::EmptyCells::Hide)
                );
            let n = &mut self.nodes[cell.node];
            n.hide_box = hide;
            let mut measure = cell.measure;
            measure.padding.top = CssPx::new(measure.padding.top.get() + offset)?;
            n.measure = measure;
            n.content_height = CssPx::new((content + free - offset).max(0.0))?;
            n.border_height = CssPx::new(slot.max(h))?;
            n.pos = (x - lead, 0.0);
            n.top_resolved = true;
        }
        // Columns have no boxes of their own yet.
        let end = self.nodes[t].end;
        let mut c = t + 1;
        while c < end {
            self.work.charge(1)?;
            if self.nodes[c].table == Some(TablePart::Column) {
                let next = self.nodes[c].end;
                for i in c..next {
                    self.set_box(i, (0.0, grid_top), 0.0, 0.0)?;
                }
                c = next;
            } else {
                c += 1;
            }
        }
        s.rows.clear();
        self.tables[k].structure = s;
        // The table's height is at least its content (CSS 2.2 §17.5.3).
        self.nodes[t].height = Some(HeightConstraint::solved(None));
        Ok(y)
    }

    /// Resolve collapsed borders (CSS 2.2 §17.6.2) for `s`'s cells. Each
    /// grid line is painted once: a cell owns its top and left lines, and
    /// its bottom and right ones only at the table's edges, using the
    /// winning border's width (as its used border) and, through the node's
    /// `collapsed` sources, its style and color. Rows, row groups and the
    /// table compete on the lines along their edges.
    fn collapse_borders(
        &mut self,
        t: usize,
        s: &mut Structure,
        widths: &[f64],
        space: f64,
    ) -> Result<(), FlowError> {
        let rows = s.rows.len();
        let columns = s.columns;
        // Slot owners, for neighbors.
        let mut slots: std::collections::HashMap<(usize, usize), usize> =
            std::collections::HashMap::new();
        for (i, c) in s.cells.iter().enumerate() {
            self.work.charge(c.rows * c.columns)?;
            for r in c.row..c.row + c.rows {
                for k in c.column..c.column + c.columns {
                    slots.insert((r, k), i);
                }
            }
        }
        let group_of = |r: usize| {
            s.groups
                .iter()
                .position(|g| (g.rows.0..g.rows.1).contains(&r))
        };
        let mut results = Vec::with_capacity(s.cells.len());
        for c in &s.cells {
            self.work.charge(1)?;
            let style = |n: usize| self.nodes[n].style;
            let own = |side: u8| candidate(style(c.node), c.node, side);
            let row_node = |r: usize| s.rows[r].node;
            let group_node = |r: usize| group_of(r).and_then(|g| s.groups[g].node);
            let last_row = c.row + c.rows;
            let last_column = c.column + c.columns;
            let mut sides: [Option<Candidate>; 4] = [None; 4];
            // Top: this cell, the cell above, rows and groups on the line.
            let mut list = vec![own(0)?];
            if c.row == 0 {
                list.push(candidate(style(row_node(0)), row_node(0), 0)?);
                if let Some(g) = group_node(0) {
                    list.push(candidate(style(g), g, 0)?);
                }
                list.push(candidate(style(t), t, 0)?);
            } else {
                if let Some(&above) = slots.get(&(c.row - 1, c.column)) {
                    let n = s.cells[above].node;
                    list.push(candidate(style(n), n, 2)?);
                }
                list.push(candidate(style(row_node(c.row)), row_node(c.row), 0)?);
                list.push(candidate(
                    style(row_node(c.row - 1)),
                    row_node(c.row - 1),
                    2,
                )?);
                if group_of(c.row) != group_of(c.row - 1) {
                    if let Some(g) = group_node(c.row) {
                        list.push(candidate(style(g), g, 0)?);
                    }
                    if let Some(g) = group_node(c.row - 1) {
                        list.push(candidate(style(g), g, 2)?);
                    }
                }
            }
            sides[0] = resolve(&list);
            // Left: this cell, the cell before, or the table's edge.
            let mut list = vec![own(3)?];
            if c.column == 0 {
                list.push(candidate(style(row_node(c.row)), row_node(c.row), 3)?);
                if let Some(g) = group_node(c.row) {
                    list.push(candidate(style(g), g, 3)?);
                }
                list.push(candidate(style(t), t, 3)?);
            } else if let Some(&before) = slots.get(&(c.row, c.column - 1)) {
                let n = s.cells[before].node;
                list.push(candidate(style(n), n, 1)?);
            }
            sides[3] = resolve(&list);
            if last_column >= columns {
                let mut list = vec![own(1)?];
                list.push(candidate(style(row_node(c.row)), row_node(c.row), 1)?);
                if let Some(g) = group_node(c.row) {
                    list.push(candidate(style(g), g, 1)?);
                }
                list.push(candidate(style(t), t, 1)?);
                sides[1] = resolve(&list);
            }
            if last_row >= rows {
                let mut list = vec![own(2)?];
                list.push(candidate(style(row_node(rows - 1)), row_node(rows - 1), 2)?);
                if let Some(g) = group_node(rows - 1) {
                    list.push(candidate(style(g), g, 2)?);
                }
                list.push(candidate(style(t), t, 2)?);
                sides[2] = resolve(&list);
            }
            results.push(sides);
        }
        for (cell, sides) in s.cells.iter_mut().zip(results) {
            let px = |c: Option<Candidate>| CssPx::new(c.map_or(0.0, |c| c.width));
            cell.measure.border = Edges {
                top: px(sides[0])?,
                right: px(sides[1])?,
                bottom: px(sides[2])?,
                left: px(sides[3])?,
            };
            let span = widths[cell.column..cell.column + cell.columns]
                .iter()
                .sum::<f64>()
                + space * (cell.columns as f64 - 1.0);
            cell.measure.content_width = CssPx::new((span - cell.horizontal_extras()).max(0.0))?;
            let sources = sides.map(|c| c.map(|c| (self.nodes[c.node].source, c.side)));
            self.nodes[cell.node].collapsed = Some(sources);
        }
        Ok(())
    }

    /// Place a caption at `y` in the table's content box; returns the next y.
    fn place_caption(&mut self, caption: &mut Caption, y: f64) -> Result<f64, FlowError> {
        let m = caption.measure;
        let n = &mut self.nodes[caption.node];
        n.measure = m;
        n.content_height = CssPx::new(caption.natural.max(0.0))?;
        n.border_height = n.content_height.checked_add(n.vertical_extras()?)?;
        n.pos = (m.margin.left.get(), y + m.margin.top.get());
        n.top_resolved = true;
        Ok(y + m.margin.top.get() + n.border_height.get() + m.margin.bottom.get())
    }

    /// Give a row, row group or column a border box with no edges.
    fn set_box(
        &mut self,
        i: usize,
        pos: (f64, f64),
        width: f64,
        height: f64,
    ) -> Result<(), FlowError> {
        let n = &mut self.nodes[i];
        n.measure = BlockMeasure {
            content_width: CssPx::new(width.max(0.0))?,
            margin: Edges::default(),
            padding: Edges::default(),
            border: Edges::default(),
        };
        n.height = Some(HeightConstraint::solved(Some(CssPx::new(height.max(0.0))?)));
        n.content_height = CssPx::new(height.max(0.0))?;
        n.border_height = n.content_height;
        n.pos = pos;
        n.top_resolved = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(column: usize, columns: usize, min: f64, max: f64) -> Cell {
        Cell {
            node: 0,
            row: 0,
            column,
            rows: 1,
            columns,
            align: Align::Baseline,
            min,
            max,
            percent: None,
            fixed: false,
            measure: EMPTY,
            natural: 0.0,
            baseline: None,
        }
    }

    #[test]
    fn spanning_cells_widen_columns_by_their_maximums() {
        let cells = [
            cell(0, 1, 10.0, 30.0),
            cell(1, 1, 10.0, 10.0),
            cell(0, 2, 60.0, 100.0),
        ];
        let b = column_bounds(&cells, 2, 0.0, &[]);
        // 40 extra minimum shared 30:10; 60 extra maximum the same way.
        assert_eq!(b.min, vec![40.0, 20.0]);
        assert_eq!(b.max, vec![75.0, 25.0]);
    }

    #[test]
    fn automatic_widths_interpolate_then_grow_by_maximums() {
        let (min, max) = ([10.0, 10.0], [30.0, 10.0]);
        let auto = [false, false];
        assert_eq!(free_widths(&min, &max, &auto, 15.0), vec![10.0, 10.0]);
        assert_eq!(free_widths(&min, &max, &auto, 30.0), vec![20.0, 10.0]);
        assert_eq!(free_widths(&min, &max, &auto, 80.0), vec![60.0, 20.0]);
        // Auto columns take the excess before fixed ones.
        assert_eq!(
            free_widths(&min, &max, &[true, false], 80.0),
            vec![30.0, 50.0]
        );
    }

    #[test]
    fn percentage_columns_take_their_share_first() {
        let b = Bounds {
            min: vec![10.0, 10.0, 10.0],
            max: vec![20.0, 40.0, 10.0],
            percent: vec![50.0, 0.0, 0.0],
            fixed: vec![false; 3],
        };
        // 50% of 200 is 100; the other two share 100 by their maximums.
        assert_eq!(auto_widths(&b, 200.0), vec![100.0, 80.0, 20.0]);
        // The table's max-content width gives the 20px column its 50%.
        assert_eq!(max_content(&b), 100.0);
        // Too little space: the percentage column shrinks first.
        assert_eq!(auto_widths(&b, 40.0), vec![20.0, 10.0, 10.0]);
    }
}
