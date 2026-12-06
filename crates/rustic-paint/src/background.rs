//! CSS Backgrounds and Borders Level 3 layer geometry: `background-size`,
//! `background-position`, `background-repeat`, `background-origin`,
//! `background-clip`, and `background-attachment`.

use crate::clip::length;
use rustic_css::{BackgroundRepeat, BackgroundSize, PositionValue, RepeatStyle};
use rustic_layout::{CssPoint, CssPx, CssRect, CssSize};

/// Maximum tiles emitted for a single background image layer so a tiny image
/// repeating over an enormous box cannot exhaust memory or display budgets.
pub(crate) const MAX_BACKGROUND_TILES: usize = 8192;

/// Resolve the used tile `(width, height)` for one background layer according
/// to CSS Backgrounds 3 §3.9 (`background-size`) and §3.4 (`round`).
pub(crate) fn resolve_tile_size(
    size: &BackgroundSize,
    repeat: BackgroundRepeat,
    pos_w: f64,
    pos_h: f64,
    img_w: f64,
    img_h: f64,
) -> Option<(f64, f64)> {
    if !(img_w > 0.0 && img_h > 0.0 && img_w.is_finite() && img_h.is_finite()) {
        return None;
    }
    let (mut tile_w, mut tile_h, width_auto, height_auto) = match size {
        BackgroundSize::Cover => {
            if !(pos_w > 0.0 && pos_h > 0.0) {
                return None;
            }
            let scale = (pos_w / img_w).max(pos_h / img_h);
            (img_w * scale, img_h * scale, false, false)
        }
        BackgroundSize::Contain => {
            if !(pos_w > 0.0 && pos_h > 0.0) {
                return None;
            }
            let scale = (pos_w / img_w).min(pos_h / img_h);
            (img_w * scale, img_h * scale, false, false)
        }
        BackgroundSize::Explicit(None, None) => (img_w, img_h, true, true),
        BackgroundSize::Explicit(Some(w_lp), None) => {
            let w = length(w_lp, pos_w)?.max(0.0);
            let h = w * (img_h / img_w);
            (w, h, false, true)
        }
        BackgroundSize::Explicit(None, Some(h_lp)) => {
            let h = length(h_lp, pos_h)?.max(0.0);
            let w = h * (img_w / img_h);
            (w, h, true, false)
        }
        BackgroundSize::Explicit(Some(w_lp), Some(h_lp)) => {
            let w = length(w_lp, pos_w)?.max(0.0);
            let h = length(h_lp, pos_h)?.max(0.0);
            (w, h, false, false)
        }
    };
    if !(tile_w > 0.0 && tile_h > 0.0 && tile_w.is_finite() && tile_h.is_finite()) {
        return None;
    }

    // CSS Backgrounds 3 §3.4: `round` rescales the image so an integer number
    // of whole tiles fit the positioning area; if the other axis is `auto` and
    // not `round`, rescale it proportionally to preserve the aspect ratio.
    if repeat.x == RepeatStyle::Round && pos_w > 0.0 {
        let count_x = (pos_w / tile_w).round().max(1.0);
        let next_w = pos_w / count_x;
        if height_auto && repeat.y != RepeatStyle::Round {
            tile_h *= next_w / tile_w;
        }
        tile_w = next_w;
    }
    if repeat.y == RepeatStyle::Round && pos_h > 0.0 {
        let count_y = (pos_h / tile_h).round().max(1.0);
        let next_h = pos_h / count_y;
        if width_auto && repeat.x != RepeatStyle::Round {
            tile_w *= next_h / tile_h;
        }
        tile_h = next_h;
    }

    (tile_w > 0.0 && tile_h > 0.0 && tile_w.is_finite() && tile_h.is_finite())
        .then_some((tile_w, tile_h))
}

/// Tile origin coordinates along one axis inside `[clip_start, clip_end]`.
#[allow(
    clippy::too_many_arguments,
    reason = "axis bounds and repeat parameters"
)]
fn tile_positions_axis(
    pos_start: f64,
    pos_size: f64,
    clip_start: f64,
    clip_end: f64,
    tile_size: f64,
    offset: f64,
    style: RepeatStyle,
    max_positions: usize,
) -> Vec<f64> {
    if !(clip_end > clip_start && tile_size > 0.0 && max_positions > 0) {
        return Vec::new();
    }
    let overlaps = |p: f64| p + tile_size > clip_start && p < clip_end;
    let (anchor, step) = match style {
        RepeatStyle::NoRepeat => {
            let p = pos_start + offset;
            return if overlaps(p) { vec![p] } else { Vec::new() };
        }
        RepeatStyle::Repeat | RepeatStyle::Round => (pos_start + offset, tile_size),
        RepeatStyle::Space => {
            let whole = (pos_size / tile_size).floor();
            if pos_size >= tile_size && whole >= 2.0 {
                let gap = (pos_size - whole * tile_size) / (whole - 1.0);
                (pos_start, tile_size + gap)
            } else {
                let p = pos_start + offset;
                return if overlaps(p) { vec![p] } else { Vec::new() };
            }
        }
    };
    if !(step > 0.0 && step.is_finite() && anchor.is_finite()) {
        return Vec::new();
    }
    let lo = ((clip_start - anchor) / step).floor();
    let hi = ((clip_end - anchor) / step).ceil();
    if !(lo.is_finite() && hi.is_finite() && hi > lo) {
        return Vec::new();
    }
    let span = hi - lo;
    let limit = if span > (max_positions + 1) as f64 {
        max_positions + 1
    } else {
        span as usize
    };
    let mut out = Vec::with_capacity(limit.min(max_positions));
    for idx in 0..limit {
        if out.len() >= max_positions {
            break;
        }
        let p = anchor + (lo + idx as f64) * step;
        if overlaps(p) {
            out.push(p);
        }
    }
    out
}

/// Compute all destination tile rectangles for one background image layer
/// positioned in `pos_area` and clipped to `clip_area`.
pub(crate) fn layer_tiles(
    pos_area: CssRect,
    clip_area: CssRect,
    img_w: f64,
    img_h: f64,
    size: &BackgroundSize,
    position: &PositionValue,
    repeat: BackgroundRepeat,
) -> Option<Vec<CssRect>> {
    let pos_x = pos_area.origin().x.get();
    let pos_y = pos_area.origin().y.get();
    let pos_w = pos_area.size().width().get();
    let pos_h = pos_area.size().height().get();
    let clip_x0 = clip_area.origin().x.get();
    let clip_y0 = clip_area.origin().y.get();
    let clip_x1 = clip_x0 + clip_area.size().width().get();
    let clip_y1 = clip_y0 + clip_area.size().height().get();
    if !(clip_x1 > clip_x0 && clip_y1 > clip_y0) {
        return Some(Vec::new());
    }

    let Some((tile_w, tile_h)) = resolve_tile_size(size, repeat, pos_w, pos_h, img_w, img_h) else {
        return Some(Vec::new());
    };
    let x_off = length(&position.x.to_offset(), pos_w - tile_w)?;
    let y_off = length(&position.y.to_offset(), pos_h - tile_h)?;

    let xs = tile_positions_axis(
        pos_x,
        pos_w,
        clip_x0,
        clip_x1,
        tile_w,
        x_off,
        repeat.x,
        MAX_BACKGROUND_TILES,
    );
    if xs.is_empty() {
        return Some(Vec::new());
    }
    let max_y = (MAX_BACKGROUND_TILES / xs.len()).max(1);
    let ys = tile_positions_axis(
        pos_y, pos_h, clip_y0, clip_y1, tile_h, y_off, repeat.y, max_y,
    );
    if ys.is_empty() {
        return Some(Vec::new());
    }

    let tile_size = CssSize::new(tile_w, tile_h).ok()?;
    let mut tiles = Vec::with_capacity(xs.len().saturating_mul(ys.len()).min(MAX_BACKGROUND_TILES));
    for &y in &ys {
        for &x in &xs {
            if tiles.len() >= MAX_BACKGROUND_TILES {
                return Some(tiles);
            }
            if let (Ok(px), Ok(py)) = (CssPx::new(x), CssPx::new(y)) {
                if let Ok(rect) = CssRect::new(CssPoint { x: px, y: py }, tile_size) {
                    tiles.push(rect);
                }
            }
        }
    }
    Some(tiles)
}
