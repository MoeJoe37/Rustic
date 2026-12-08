//! Stroke geometry for CSS border styles, outline styles, and text decoration
//! styles (`dashed`, `dotted`, `double`, `groove`, `ridge`, `wavy`).
//!
//! All geometry is built with deterministic constants and finite arithmetic
//! (no platform trigonometric drift) and bounded segment counts so adversarial
//! box dimensions cannot exhaust memory or display-list budgets.

use crate::color::Srgba;
use crate::display::PathPoint;

/// Maximum dashes, dots, or wave samples generated along a single edge or span.
const MAX_STROKE_SEGMENTS: usize = 4096;

/// `cos(π/4) = sin(π/4)`.
const SQRT1_2: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// `tan(π/8) = √2 − 1`, the quadratic Bezier control-point offset for an
/// eight-segment circle approximation (error < 0.03% of radius).
const TAN_PI_8: f64 = 0.414_213_562_373_095_05;

/// Sixteen deterministic samples of `sin(k · π / 8)` for `k` in `0..16`.
const WAVE_SIN: [f64; 16] = [
    0.0,
    0.382_683_432_365_089_8,
    SQRT1_2,
    0.923_879_532_511_286_7,
    1.0,
    0.923_879_532_511_286_7,
    SQRT1_2,
    0.382_683_432_365_089_8,
    0.0,
    -0.382_683_432_365_089_8,
    -SQRT1_2,
    -0.923_879_532_511_286_7,
    -1.0,
    -0.923_879_532_511_286_7,
    -SQRT1_2,
    -0.382_683_432_365_089_8,
];

fn on(x: f64, y: f64) -> PathPoint {
    PathPoint {
        x,
        y,
        on_curve: true,
    }
}

fn off(x: f64, y: f64) -> PathPoint {
    PathPoint {
        x,
        y,
        on_curve: false,
    }
}

/// The darkened 3D shade of `c`: two thirds of each RGB channel, alpha kept.
pub(crate) fn darker(c: Srgba) -> Srgba {
    let scale = |v: u8| ((u16::from(v) * 2 + 1) / 3) as u8;
    Srgba {
        r: scale(c.r),
        g: scale(c.g),
        b: scale(c.b),
        a: c.a,
    }
}

/// A lightened 3D shade of `c` (one third toward white, alpha kept), used as
/// the highlight when `darker(c)` cannot distinguish from `c` (e.g. black).
fn lighter(c: Srgba) -> Srgba {
    let lift = |v: u8| {
        let v = u16::from(v);
        (v + (255 - v + 1) / 3).min(255) as u8
    };
    Srgba {
        r: lift(c.r),
        g: lift(c.g),
        b: lift(c.b),
        a: c.a,
    }
}

/// `(outer_color, inner_color)` for a `groove` (`groove == true`) or `ridge`
/// (`groove == false`) stroke on either a top/left side (`top_left == true`)
/// or a bottom/right side (`top_left == false`).
pub(crate) fn groove_ridge_colors(c: Srgba, groove: bool, top_left: bool) -> (Srgba, Srgba) {
    let dark = darker(c);
    let light = if dark == c { lighter(c) } else { c };
    // `groove` looks carved in: top/left outer is dark & inner is light;
    // bottom/right is inverted. `ridge` is the exact reverse.
    let outer_dark = groove == top_left;
    if outer_dark {
        (dark, light)
    } else {
        (light, dark)
    }
}

/// A clockwise axis-aligned rectangle contour in CSS pixels.
pub(crate) fn rect_contour(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<PathPoint> {
    vec![on(x0, y0), on(x1, y0), on(x1, y1), on(x0, y1)]
}

/// A clockwise dot contour centered at `(cx, cy)` with radius `r`: a crisp
/// square at hairline widths (`r <= 0.75`) so 1px dots retain full pixel
/// coverage, and an 8-quadratic TrueType circle at wider strokes.
pub(crate) fn dot_contour(cx: f64, cy: f64, r: f64) -> Vec<PathPoint> {
    if r <= 0.75 {
        return rect_contour(cx - r, cy - r, cx + r, cy + r);
    }
    let d = r * SQRT1_2;
    let t = r * TAN_PI_8;
    vec![
        on(cx, cy - r),
        off(cx + t, cy - r),
        on(cx + d, cy - d),
        off(cx + r, cy - t),
        on(cx + r, cy),
        off(cx + r, cy + t),
        on(cx + d, cy + d),
        off(cx + t, cy + r),
        on(cx, cy + r),
        off(cx - t, cy + r),
        on(cx - d, cy + d),
        off(cx - r, cy + t),
        on(cx - r, cy),
        off(cx - r, cy - t),
        on(cx - d, cy - d),
        off(cx - t, cy - r),
    ]
}

/// Contours for a straight dashed stroke along `[start, end]` on the main axis
/// and `[cross_lo, cross_hi]` on the cross axis.
///
/// Dash length is `3 * thickness` and gap is `2 * thickness` (each floored to
/// `1px` for sub-pixel strokes), clipped cleanly to `[start, end]`. When
/// `lead_gap` is true and the edge is long enough, the pattern starts after a
/// single gap so vertical edges do not collide with horizontal corner dashes.
pub(crate) fn dashed_edge_contours(
    horizontal: bool,
    start: f64,
    end: f64,
    cross_lo: f64,
    cross_hi: f64,
    thickness: f64,
    lead_gap: bool,
) -> Vec<Vec<PathPoint>> {
    let len = end - start;
    if !(len > 0.0 && thickness > 0.0 && cross_hi > cross_lo) {
        return Vec::new();
    }
    let dash = (3.0 * thickness).max(1.0);
    let gap = (2.0 * thickness).max(1.0);
    let period = dash + gap;
    let mut cursor = if lead_gap && len > gap + thickness {
        start + gap
    } else {
        start
    };
    let make_rect = |a: f64, b: f64| {
        if horizontal {
            rect_contour(a, cross_lo, b, cross_hi)
        } else {
            rect_contour(cross_lo, a, cross_hi, b)
        }
    };
    let remaining = end - cursor;
    if remaining / period > MAX_STROKE_SEGMENTS as f64 {
        return vec![make_rect(start, end)];
    }
    let mut contours = Vec::new();
    while cursor < end && contours.len() < MAX_STROKE_SEGMENTS {
        let seg_end = (cursor + dash).min(end);
        if seg_end > cursor {
            contours.push(make_rect(cursor, seg_end));
        }
        cursor += period;
    }
    contours
}

/// Contours for a straight dotted stroke along `[start, end]` on the main axis
/// and `[cross_lo, cross_hi]` on the cross axis.
///
/// Dots have diameter `thickness` and center-to-center spacing `2 * thickness`.
/// When `lead_gap` / `trail_gap` are set (e.g. vertical edges between top and
/// bottom borders), dots leave space for the adjacent corner dots.
#[allow(
    clippy::too_many_arguments,
    reason = "axis bounds and corner gap flags"
)]
pub(crate) fn dotted_edge_contours(
    horizontal: bool,
    start: f64,
    end: f64,
    cross_lo: f64,
    cross_hi: f64,
    thickness: f64,
    lead_gap: bool,
    trail_gap: bool,
) -> Vec<Vec<PathPoint>> {
    let len = end - start;
    if !(len > 0.0 && thickness > 0.0 && cross_hi > cross_lo) {
        return Vec::new();
    }
    let r = thickness / 2.0;
    let step = (2.0 * thickness).max(1.0);
    let cross_center = (cross_lo + cross_hi) / 2.0;
    let first = if lead_gap && len >= 2.0 * thickness {
        start + thickness + r
    } else {
        start + r
    };
    let limit_end = if trail_gap && len >= 2.0 * thickness {
        end - thickness * 0.5
    } else {
        end
    };
    if first > limit_end {
        // Very short edge: place a single centered dot so the side stays visible.
        let c = (start + end) / 2.0;
        let dot_r = r.min(len / 2.0);
        let (cx, cy) = if horizontal {
            (c, cross_center)
        } else {
            (cross_center, c)
        };
        return vec![dot_contour(cx, cy, dot_r)];
    }
    if (limit_end - first) / step > MAX_STROKE_SEGMENTS as f64 {
        let rect = if horizontal {
            rect_contour(start, cross_lo, end, cross_hi)
        } else {
            rect_contour(cross_lo, start, cross_hi, end)
        };
        return vec![rect];
    }
    let mut contours = Vec::new();
    let mut k = 0usize;
    while contours.len() < MAX_STROKE_SEGMENTS {
        let c = first + (k as f64) * step;
        if c + r > limit_end + 1e-6 {
            if k == 0 {
                let mid = (start + end) / 2.0;
                let (cx, cy) = if horizontal {
                    (mid, cross_center)
                } else {
                    (cross_center, mid)
                };
                contours.push(dot_contour(cx, cy, r.min(len / 2.0)));
            }
            break;
        }
        let (cx, cy) = if horizontal {
            (c, cross_center)
        } else {
            (cross_center, c)
        };
        contours.push(dot_contour(cx, cy, r));
        k += 1;
    }
    contours
}

/// Contours for a wavy text decoration stroke along `[start, end]` centered at
/// `center_cross`, oscillating sinusoidally with thickness `thickness`.
pub(crate) fn wavy_span_contours(
    horizontal: bool,
    start: f64,
    end: f64,
    center_cross: f64,
    thickness: f64,
) -> Vec<Vec<PathPoint>> {
    let len = end - start;
    if !(len > 0.0 && thickness > 0.0) {
        return Vec::new();
    }
    let amp = (1.5 * thickness).max(1.25);
    let half_wave = (2.0 * amp).max(2.0 * thickness);
    let full_wave = 2.0 * half_wave;
    let half_stroke = (thickness * 0.6).max(0.5);
    let raw_step = full_wave / 16.0;
    let sample_count = ((len / raw_step).ceil() as usize).clamp(2, MAX_STROKE_SEGMENTS);
    let step = len / sample_count as f64;

    let sample_wave = |s: f64| -> f64 {
        let phase = (s / full_wave) * 16.0;
        let idx = phase.floor();
        let frac = phase - idx;
        let i0 = (idx as isize).rem_euclid(16) as usize;
        let i1 = (i0 + 1) % 16;
        amp * (WAVE_SIN[i0] + (WAVE_SIN[i1] - WAVE_SIN[i0]) * frac)
    };

    let mut upper = Vec::with_capacity(sample_count + 1);
    let mut lower = Vec::with_capacity(sample_count + 1);
    for i in 0..=sample_count {
        let s = if i == sample_count {
            len
        } else {
            i as f64 * step
        };
        let off = sample_wave(s);
        let main = start + s;
        let top = center_cross + off - half_stroke;
        let bot = center_cross + off + half_stroke;
        if horizontal {
            upper.push(on(main, top));
            lower.push(on(main, bot));
        } else {
            upper.push(on(top, main));
            lower.push(on(bot, main));
        }
    }
    lower.reverse();
    upper.extend(lower);
    vec![upper]
}

/// Stroke a closed polygon centerline with repeating dashes or dots of width
/// `thickness`, used for rounded-corner `dashed` / `dotted` borders and
/// outlines.
pub(crate) fn stroke_closed_polyline(
    points: &[(f64, f64)],
    thickness: f64,
    dotted: bool,
) -> Vec<Vec<PathPoint>> {
    if points.len() < 3 || thickness <= 0.0 || !thickness.is_finite() {
        return Vec::new();
    }
    // Cumulative arc lengths along the closed loop.
    let mut cumulative = Vec::with_capacity(points.len() + 1);
    cumulative.push(0.0_f64);
    let mut total = 0.0_f64;
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        let seg = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        total += seg;
        cumulative.push(total);
    }
    if total <= 0.0 || !total.is_finite() {
        return Vec::new();
    }

    let sample_at = |s: f64| -> ((f64, f64), (f64, f64)) {
        let s = s.clamp(0.0, total);
        let idx = match cumulative.binary_search_by(|v| v.total_cmp(&s)) {
            Ok(i) => i.min(points.len() - 1),
            Err(i) => i.saturating_sub(1).min(points.len() - 1),
        };
        let a = points[idx];
        let b = points[(idx + 1) % points.len()];
        let seg_len = cumulative[idx + 1] - cumulative[idx];
        if seg_len <= 1e-12 {
            return (a, (1.0, 0.0));
        }
        let t = ((s - cumulative[idx]) / seg_len).clamp(0.0, 1.0);
        let pos = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        let dir = ((b.0 - a.0) / seg_len, (b.1 - a.1) / seg_len);
        (pos, dir)
    };

    let r = thickness / 2.0;
    let mut contours = Vec::new();
    if dotted {
        let step = (2.0 * thickness).max(1.0);
        let count = ((total / step).floor() as usize).clamp(1, MAX_STROKE_SEGMENTS);
        let actual_step = total / count as f64;
        for k in 0..count {
            let ((cx, cy), _) = sample_at((k as f64 + 0.5) * actual_step);
            contours.push(dot_contour(cx, cy, r));
        }
        return contours;
    }

    let dash = (3.0 * thickness).max(1.0);
    let gap = (2.0 * thickness).max(1.0);
    let period = dash + gap;
    let count = ((total / period).round() as usize).clamp(1, MAX_STROKE_SEGMENTS);
    let actual_period = total / count as f64;
    let actual_dash = (actual_period * (dash / period)).min(actual_period);
    for k in 0..count {
        let s0 = k as f64 * actual_period;
        let s1 = (s0 + actual_dash).min(total);
        // Sample the dash ribbon with a few intermediate points so curved
        // corners stay smooth.
        let steps = ((s1 - s0) / thickness.max(1.0)).ceil().clamp(1.0, 16.0) as usize;
        let mut left = Vec::with_capacity(steps + 1);
        let mut right = Vec::with_capacity(steps + 1);
        for j in 0..=steps {
            let s = s0 + (s1 - s0) * (j as f64 / steps as f64);
            let ((px, py), (dx, dy)) = sample_at(s);
            let (nx, ny) = (-dy * r, dx * r);
            left.push(on(px + nx, py + ny));
            right.push(on(px - nx, py - ny));
        }
        right.reverse();
        left.extend(right);
        contours.push(left);
    }
    contours
}
