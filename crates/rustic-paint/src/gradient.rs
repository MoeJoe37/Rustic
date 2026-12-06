//! Deterministic safe-Rust rasterization of CSS linear, radial, and conic
//! gradients (CSS Images 3/4) into bounded straight-alpha RGBA8 [`Image`]
//! tiles for backgrounds, `border-image-source`, and `mask-image`.

use std::sync::Arc;

use rustic_css::{
    Color, ColorStop, ConicColorStop, ConicGradient, Image as CssImage, LinearDirection,
    LinearGradient, PositionSide, RadialExtent, RadialGradient, RadialShape, RadialSize,
};

use crate::clip::length;
use crate::color::{Srgba, srgba};
use crate::display::Image;

/// Maximum gradient tile dimension along either axis in image pixels.
const MAX_GRADIENT_DIM: u32 = 2048;

/// Maximum total pixels allocated for one rasterized gradient tile (16 MiB RGBA8).
const MAX_GRADIENT_PIXELS: usize = 4_194_304;

/// Maximum expanded stops evaluated for a gradient.
const MAX_EXPANDED_STOPS: usize = 512;

/// Convert a CSS color (resolving `currentcolor`) into premultiplied sRGBA in `[0, 1]`.
fn premul_color(color: &Color, current: Srgba) -> [f64; 4] {
    let s = if *color == Color::CurrentColor {
        current
    } else {
        srgba(color).unwrap_or(current)
    };
    let a = f64::from(s.a) / 255.0;
    [
        f64::from(s.r) / 255.0 * a,
        f64::from(s.g) / 255.0 * a,
        f64::from(s.b) / 255.0 * a,
        a,
    ]
}

/// Convert premultiplied sRGBA in `[0, 1]` back to straight-alpha RGBA8.
fn unpremul_rgba8(c: [f64; 4]) -> [u8; 4] {
    let a = c[3].clamp(0.0, 1.0);
    if a <= 1e-6 {
        return [0, 0, 0, 0];
    }
    let to_u8 = |v: f64| ((v / a).clamp(0.0, 1.0) * 255.0).round() as u8;
    [
        to_u8(c[0]),
        to_u8(c[1]),
        to_u8(c[2]),
        (a * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Normalize color stops with optional positions against `line_len` according
/// to CSS Images 3 §3.4.3 / CSS Images 4 §4.2.
fn resolve_linear_stops(
    stops: &[ColorStop],
    line_len: f64,
    current: Srgba,
) -> Vec<(f64, [f64; 4])> {
    let mut raw: Vec<(Option<f64>, [f64; 4])> = Vec::with_capacity(stops.len() * 2);
    for stop in stops {
        if raw.len() >= MAX_EXPANDED_STOPS {
            break;
        }
        let col = premul_color(&stop.color, current);
        let p1 = stop.position.as_ref().and_then(|lp| length(lp, line_len));
        raw.push((p1, col));
        if let Some(p2_lp) = &stop.end_position {
            if raw.len() < MAX_EXPANDED_STOPS {
                raw.push((length(p2_lp, line_len), col));
            }
        }
    }
    finalize_stops(raw, line_len)
}

/// Normalize conic color stops against `360.0` degrees.
fn resolve_conic_stops(stops: &[ConicColorStop], current: Srgba) -> Vec<(f64, [f64; 4])> {
    let mut raw: Vec<(Option<f64>, [f64; 4])> = Vec::with_capacity(stops.len() * 2);
    for stop in stops {
        if raw.len() >= MAX_EXPANDED_STOPS {
            break;
        }
        let col = premul_color(&stop.color, current);
        let p1 = stop.position.map(|p| p.to_degrees());
        raw.push((p1, col));
        if let Some(p2) = stop.end_position {
            if raw.len() < MAX_EXPANDED_STOPS {
                raw.push((Some(p2.to_degrees()), col));
            }
        }
    }
    finalize_stops(raw, 360.0)
}

fn finalize_stops(mut raw: Vec<(Option<f64>, [f64; 4])>, line_len: f64) -> Vec<(f64, [f64; 4])> {
    if raw.is_empty() {
        return Vec::new();
    }
    if raw[0].0.is_none() {
        raw[0].0 = Some(0.0);
    }
    let last_idx = raw.len() - 1;
    if raw[last_idx].0.is_none() {
        raw[last_idx].0 = Some(line_len);
    }
    // Enforce monotonic non-decreasing explicit positions.
    let mut max_pos = f64::NEG_INFINITY;
    for (pos, _) in &mut raw {
        if let Some(p) = *pos {
            if p < max_pos {
                *pos = Some(max_pos);
            } else {
                max_pos = p;
            }
        }
    }
    // Distribute unspecified runs evenly between surrounding positioned stops.
    let mut i = 0;
    while i < raw.len() {
        if raw[i].0.is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let mut end = i + 1;
        while end < raw.len() && raw[end].0.is_none() {
            end += 1;
        }
        let p_start = raw[start].0.unwrap_or(0.0);
        let p_end = raw[end].0.unwrap_or(line_len);
        let span = (end - start) as f64;
        for (offset, slot) in raw.iter_mut().enumerate().take(end).skip(start + 1) {
            let t = (offset - start) as f64 / span;
            slot.0 = Some(p_start + (p_end - p_start) * t);
        }
        i = end;
    }
    raw.into_iter()
        .map(|(p, c)| (p.unwrap_or(0.0), c))
        .collect()
}

/// Evaluate resolved gradient stops at scalar coordinate `t`.
fn sample_stops(stops: &[(f64, [f64; 4])], mut t: f64, repeating: bool) -> [u8; 4] {
    if stops.is_empty() {
        return [0, 0, 0, 0];
    }
    if stops.len() == 1 {
        return unpremul_rgba8(stops[0].1);
    }
    let first = stops[0].0;
    let last = stops[stops.len() - 1].0;
    if repeating {
        let period = last - first;
        if period <= 1e-6 || !period.is_finite() {
            return unpremul_rgba8(stops[stops.len() - 1].1);
        }
        t = first + (t - first).rem_euclid(period);
    }
    if t <= first {
        return unpremul_rgba8(stops[0].1);
    }
    if t >= last {
        return unpremul_rgba8(stops[stops.len() - 1].1);
    }
    // Binary search for the first stop with pos > t.
    let idx = stops.partition_point(|&(p, _)| p <= t);
    if idx == 0 {
        return unpremul_rgba8(stops[0].1);
    }
    if idx >= stops.len() {
        return unpremul_rgba8(stops[stops.len() - 1].1);
    }
    let (p0, c0) = stops[idx - 1];
    let (p1, c1) = stops[idx];
    let denom = p1 - p0;
    if denom <= 1e-9 {
        return unpremul_rgba8(c1);
    }
    let f = ((t - p0) / denom).clamp(0.0, 1.0);
    let blended = [
        c0[0] + (c1[0] - c0[0]) * f,
        c0[1] + (c1[1] - c0[1]) * f,
        c0[2] + (c1[2] - c0[2]) * f,
        c0[3] + (c1[3] - c0[3]) * f,
    ];
    unpremul_rgba8(blended)
}

/// Compute bounded pixel dimensions `(pw, ph)` for a CSS box `(w, h)`.
fn bounded_dims(width_css: f64, height_css: f64) -> Option<(u32, u32)> {
    if !(width_css > 0.0 && height_css > 0.0 && width_css.is_finite() && height_css.is_finite()) {
        return None;
    }
    let mut pw = width_css.ceil().clamp(1.0, f64::from(MAX_GRADIENT_DIM)) as u32;
    let mut ph = height_css.ceil().clamp(1.0, f64::from(MAX_GRADIENT_DIM)) as u32;
    let total = (pw as usize).saturating_mul(ph as usize);
    if total > MAX_GRADIENT_PIXELS {
        let scale = (MAX_GRADIENT_PIXELS as f64 / total as f64).sqrt();
        pw = ((f64::from(pw) * scale).floor() as u32).max(1);
        ph = ((f64::from(ph) * scale).floor() as u32).max(1);
    }
    Some((pw, ph))
}

fn linear_unit_vector(direction: LinearDirection, w: f64, h: f64) -> (f64, f64) {
    match direction {
        LinearDirection::Angle(deg) => {
            let rad = deg.to_radians();
            (rad.sin(), -rad.cos())
        }
        LinearDirection::ToSideOrCorner {
            horizontal,
            vertical,
        } => match (horizontal, vertical) {
            (Some(PositionSide::Right), None) => (1.0, 0.0),
            (Some(PositionSide::Left), None) => (-1.0, 0.0),
            (None, Some(PositionSide::Top)) => (0.0, -1.0),
            (None, Some(PositionSide::Bottom)) => (0.0, 1.0),
            (Some(hx), Some(vy)) => {
                // CSS Images 3 §3.2.1 magic corner: perpendicular to the line
                // connecting the two adjacent corners.
                let sx = if hx == PositionSide::Right { 1.0 } else { -1.0 };
                let sy = if vy == PositionSide::Bottom {
                    1.0
                } else {
                    -1.0
                };
                let vx = sx * h;
                let vy = sy * w;
                let len = (vx * vx + vy * vy).sqrt();
                if len > 1e-9 {
                    (vx / len, vy / len)
                } else {
                    (0.0, 1.0)
                }
            }
            _ => (0.0, 1.0),
        },
    }
}

fn rasterize_linear(
    g: &LinearGradient,
    w: f64,
    h: f64,
    pw: u32,
    ph: u32,
    current: Srgba,
) -> Option<Arc<Image>> {
    let (dx, dy) = linear_unit_vector(g.direction, w, h);
    let line_len = (w * dx.abs() + h * dy.abs()).max(1e-6);
    let stops = resolve_linear_stops(&g.stops, line_len, current);
    let (cx, cy) = (w * 0.5, h * 0.5);
    let half_len = line_len * 0.5;
    let sx = w / f64::from(pw);
    let sy = h / f64::from(ph);
    let mut pixels = vec![0u8; (pw as usize) * (ph as usize) * 4];
    for y in 0..ph {
        let py = (f64::from(y) + 0.5) * sy;
        let row_base = (py - cy) * dy + half_len;
        for x in 0..pw {
            let px = (f64::from(x) + 0.5) * sx;
            let t = (px - cx) * dx + row_base;
            let rgba = sample_stops(&stops, t, g.repeating);
            let idx = ((y as usize) * (pw as usize) + (x as usize)) * 4;
            pixels[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
    Image::new(pw, ph, pixels).map(Arc::new)
}

fn radial_radii(g: &RadialGradient, cx: f64, cy: f64, w: f64, h: f64) -> (f64, f64) {
    let dx_min = cx.abs().min((w - cx).abs());
    let dx_max = cx.abs().max((w - cx).abs());
    let dy_min = cy.abs().min((h - cy).abs());
    let dy_max = cy.abs().max((h - cy).abs());
    match (&g.shape, &g.size) {
        (RadialShape::Circle, RadialSize::Extent(extent)) => {
            let r = match extent {
                RadialExtent::ClosestSide => dx_min.min(dy_min),
                RadialExtent::FarthestSide => dx_max.max(dy_max),
                RadialExtent::ClosestCorner => (dx_min * dx_min + dy_min * dy_min).sqrt(),
                RadialExtent::FarthestCorner => (dx_max * dx_max + dy_max * dy_max).sqrt(),
            };
            (r, r)
        }
        (RadialShape::Circle, RadialSize::CircleLength(lp)) => {
            let r = length(lp, 0.0).unwrap_or(0.0).max(0.0);
            (r, r)
        }
        (RadialShape::Ellipse, RadialSize::Extent(extent)) => match extent {
            RadialExtent::ClosestSide => (dx_min, dy_min),
            RadialExtent::FarthestSide => (dx_max, dy_max),
            RadialExtent::ClosestCorner => (
                dx_min * std::f64::consts::SQRT_2,
                dy_min * std::f64::consts::SQRT_2,
            ),
            RadialExtent::FarthestCorner => (
                dx_max * std::f64::consts::SQRT_2,
                dy_max * std::f64::consts::SQRT_2,
            ),
        },
        (RadialShape::Ellipse, RadialSize::EllipseRadii(rx_lp, ry_lp)) => (
            length(rx_lp, w).unwrap_or(0.0).max(0.0),
            length(ry_lp, h).unwrap_or(0.0).max(0.0),
        ),
        (_, RadialSize::CircleLength(lp)) => {
            let r = length(lp, 0.0).unwrap_or(0.0).max(0.0);
            (r, r)
        }
        (_, RadialSize::EllipseRadii(rx_lp, ry_lp)) => (
            length(rx_lp, w).unwrap_or(0.0).max(0.0),
            length(ry_lp, h).unwrap_or(0.0).max(0.0),
        ),
    }
}

fn rasterize_radial(
    g: &RadialGradient,
    w: f64,
    h: f64,
    pw: u32,
    ph: u32,
    current: Srgba,
) -> Option<Arc<Image>> {
    let cx = length(&g.center.x.to_offset(), w).unwrap_or(w * 0.5);
    let cy = length(&g.center.y.to_offset(), h).unwrap_or(h * 0.5);
    let (rx, ry) = radial_radii(g, cx, cy, w, h);
    let degenerate = !(rx > 1e-6 && ry > 1e-6 && rx.is_finite() && ry.is_finite());
    let line_len = if degenerate { 1.0 } else { rx };
    let stops = resolve_linear_stops(&g.stops, line_len, current);
    let sx = w / f64::from(pw);
    let sy = h / f64::from(ph);
    let mut pixels = vec![0u8; (pw as usize) * (ph as usize) * 4];
    if degenerate {
        let fill = stops
            .last()
            .map_or([0, 0, 0, 0], |&(_, c)| unpremul_rgba8(c));
        for chunk in pixels.chunks_exact_mut(4) {
            chunk.copy_from_slice(&fill);
        }
        return Image::new(pw, ph, pixels).map(Arc::new);
    }
    for y in 0..ph {
        let py = (f64::from(y) + 0.5) * sy;
        let ny = (py - cy) / ry;
        let ny2 = ny * ny;
        for x in 0..pw {
            let px = (f64::from(x) + 0.5) * sx;
            let nx = (px - cx) / rx;
            let t = (nx * nx + ny2).sqrt() * rx;
            let rgba = sample_stops(&stops, t, g.repeating);
            let idx = ((y as usize) * (pw as usize) + (x as usize)) * 4;
            pixels[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
    Image::new(pw, ph, pixels).map(Arc::new)
}

fn rasterize_conic(
    g: &ConicGradient,
    w: f64,
    h: f64,
    pw: u32,
    ph: u32,
    current: Srgba,
) -> Option<Arc<Image>> {
    let cx = length(&g.center.x.to_offset(), w).unwrap_or(w * 0.5);
    let cy = length(&g.center.y.to_offset(), h).unwrap_or(h * 0.5);
    let stops = resolve_conic_stops(&g.stops, current);
    let sx = w / f64::from(pw);
    let sy = h / f64::from(ph);
    let mut pixels = vec![0u8; (pw as usize) * (ph as usize) * 4];
    for y in 0..ph {
        let py = (f64::from(y) + 0.5) * sy;
        let dy = py - cy;
        for x in 0..pw {
            let px = (f64::from(x) + 0.5) * sx;
            let dx = px - cx;
            // Clockwise from 12 o'clock (0, -1).
            let deg = (dx.atan2(-dy).to_degrees() - g.from_angle).rem_euclid(360.0);
            let rgba = sample_stops(&stops, deg, g.repeating);
            let idx = ((y as usize) * (pw as usize) + (x as usize)) * 4;
            pixels[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
    Image::new(pw, ph, pixels).map(Arc::new)
}

/// Rasterize a CSS gradient [`CssImage`] over a concrete object size of
/// `(width_css, height_css)` CSS pixels. Returns `None` for non-gradient
/// images or degenerate sizes.
pub(crate) fn rasterize_gradient(
    image: &CssImage,
    width_css: f64,
    height_css: f64,
    current_color: Srgba,
) -> Option<Arc<Image>> {
    let (pw, ph) = bounded_dims(width_css, height_css)?;
    match image {
        CssImage::LinearGradient(g) => {
            rasterize_linear(g, width_css, height_css, pw, ph, current_color)
        }
        CssImage::RadialGradient(g) => {
            rasterize_radial(g, width_css, height_css, pw, ph, current_color)
        }
        CssImage::ConicGradient(g) => {
            rasterize_conic(g, width_css, height_css, pw, ph, current_color)
        }
        CssImage::None | CssImage::Url(_) => None,
    }
}
