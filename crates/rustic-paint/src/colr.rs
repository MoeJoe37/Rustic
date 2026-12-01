//! Color glyphs (`COLR` v0/v1, `text.color`): a glyph's drawing operations
//! from `rustic-text` mapped into CSS pixels as polygon fills, clip layers
//! and blend groups.
//!
//! Clip glyphs are flattened to polygons. A solid fill covers the current
//! clip's bounds; a gradient paints as bands of one color each (slabs for
//! linear, nested discs in increasing offset for radial, wedges for sweep)
//! over those bounds, the clip layers cutting them to shape, as inline SVG
//! gradients do.

use rustic_css::BlendMode;
use rustic_text::{Affine, ColorBrush, ColorComposite, ColorExtend, ColorOp, Outline};

use crate::color::Srgba;

/// One painting operation in CSS pixels.
pub(crate) enum Op {
    /// Fill the polygons (nonzero).
    Fill(Vec<Vec<(f64, f64)>>, Srgba),
    /// Until the matching [`Op::EndClip`], keep only what the polygons cover.
    BeginClip(Vec<Vec<(f64, f64)>>),
    EndClip,
    /// Until the matching [`Op::EndGroup`], paint into a group blended with
    /// this mode.
    BeginGroup(BlendMode),
    EndGroup,
}

/// Most bands one gradient fill paints.
const MAX_BANDS: usize = 512;
/// Bands per unit of gradient offset.
const BANDS_PER_UNIT: f64 = 64.0;

fn compose(m: &Affine, n: &Affine) -> Affine {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

fn apply(m: &Affine, (x, y): (f64, f64)) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn invert(m: &Affine) -> Option<Affine> {
    let det = m[0] * m[3] - m[1] * m[2];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    Some([a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])])
}

fn srgba(c: [u8; 4]) -> Srgba {
    Srgba {
        r: c[0],
        g: c[1],
        b: c[2],
        a: c[3],
    }
}

fn blend(composite: ColorComposite) -> BlendMode {
    let ColorComposite::Blend(name) = composite else {
        return BlendMode::Normal;
    };
    [
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::ColorDodge,
        BlendMode::ColorBurn,
        BlendMode::HardLight,
        BlendMode::SoftLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ]
    .into_iter()
    .find(|b| b.name() == name)
    .unwrap_or(BlendMode::Normal)
}

/// An outline (quadratic TrueType contours) mapped by `m` and flattened.
fn polygons(outline: &Outline, m: &Affine) -> Vec<Vec<(f64, f64)>> {
    let mut out = Vec::new();
    for contour in outline.contours() {
        let n = contour.len();
        if n < 2 {
            continue;
        }
        let pt = |i: usize| {
            let p = contour[i % n];
            ((p.x, p.y), p.on_curve)
        };
        // Start at an on-curve point (or the midpoint of two off-curve ones).
        let start = (0..n).find(|&i| pt(i).1);
        let (first, offset) = match start {
            Some(i) => (pt(i).0, i),
            None => {
                let (a, b) = (pt(0).0, pt(1).0);
                (((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0), 1)
            }
        };
        let mut poly = vec![apply(m, first)];
        let mut current = first;
        let mut control: Option<(f64, f64)> = None;
        let quad = |poly: &mut Vec<(f64, f64)>, a: (f64, f64), c: (f64, f64), b: (f64, f64)| {
            for k in 1..=8 {
                let t = f64::from(k) / 8.0;
                let u = 1.0 - t;
                poly.push(apply(
                    m,
                    (
                        u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0,
                        u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1,
                    ),
                ));
            }
        };
        for k in 1..=n {
            let (p, on) = pt(offset + k);
            match (on, control) {
                (true, None) => {
                    poly.push(apply(m, p));
                    current = p;
                }
                (true, Some(c)) => {
                    quad(&mut poly, current, c, p);
                    current = p;
                    control = None;
                }
                (false, None) => control = Some(p),
                (false, Some(c)) => {
                    let mid = ((c.0 + p.0) / 2.0, (c.1 + p.1) / 2.0);
                    quad(&mut poly, current, c, mid);
                    current = mid;
                    control = Some(p);
                }
            }
        }
        if let Some(c) = control {
            quad(&mut poly, current, c, first);
        }
        if poly.len() >= 3 && poly.iter().all(|p| p.0.is_finite() && p.1.is_finite()) {
            out.push(poly);
        }
    }
    out
}

type Bounds = (f64, f64, f64, f64);

fn bounds_of(polys: &[Vec<(f64, f64)>]) -> Option<Bounds> {
    let mut b: Option<Bounds> = None;
    for &(x, y) in polys.iter().flatten() {
        b = Some(match b {
            None => (x, y, x, y),
            Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
        });
    }
    b
}

fn intersect(a: Bounds, b: Bounds) -> Bounds {
    (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3))
}

fn rect((x0, y0, x1, y1): Bounds) -> Vec<(f64, f64)> {
    vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

/// The operations of one color glyph, with `place` mapping font units to
/// CSS pixels and `em` the glyph's em box in CSS pixels (the area painted
/// when a fill has no clip).
pub(crate) fn ops(source: &[ColorOp], place: &Affine, em: Bounds) -> Vec<Op> {
    let mut out = Vec::new();
    let mut clips: Vec<Bounds> = vec![em];
    for op in source {
        match op {
            ColorOp::PushClip(outline) => {
                let polys = polygons(outline, place);
                let current = *clips.last().unwrap_or(&em);
                let b = bounds_of(&polys).map_or((0.0, 0.0, 0.0, 0.0), |b| intersect(b, current));
                clips.push(b);
                out.push(Op::BeginClip(polys));
            }
            ColorOp::PopClip => {
                if clips.len() > 1 {
                    clips.pop();
                    out.push(Op::EndClip);
                }
            }
            ColorOp::PushLayer(mode) => out.push(Op::BeginGroup(blend(*mode))),
            ColorOp::PopLayer => out.push(Op::EndGroup),
            ColorOp::Fill { brush, transform } => {
                let region = *clips.last().unwrap_or(&em);
                if region.2 <= region.0 || region.3 <= region.1 {
                    continue;
                }
                // A pixel of margin so antialiased clip edges are covered.
                let region = (
                    region.0 - 1.0,
                    region.1 - 1.0,
                    region.2 + 1.0,
                    region.3 + 1.0,
                );
                fill(&mut out, brush, &compose(place, transform), region);
            }
        }
    }
    out
}

fn fill(out: &mut Vec<Op>, brush: &ColorBrush, m: &Affine, region: Bounds) {
    let solid =
        |out: &mut Vec<Op>, color: [u8; 4]| out.push(Op::Fill(vec![rect(region)], srgba(color)));
    let Some(inverse) = invert(m) else {
        return;
    };
    // The region's corners in brush space.
    let corners: Vec<(f64, f64)> = rect(region).iter().map(|&p| apply(&inverse, p)).collect();
    let map = |poly: Vec<(f64, f64)>| poly.into_iter().map(|p| apply(m, p)).collect::<Vec<_>>();
    match brush {
        ColorBrush::Solid(c) => solid(out, *c),
        ColorBrush::Linear {
            p0,
            p1,
            stops,
            extend,
        } => {
            let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
            let len2 = dx * dx + dy * dy;
            if len2 <= 1e-12 || stops.len() < 2 {
                if let Some(s) = stops.last() {
                    solid(out, s.color);
                }
                return;
            }
            let t_of = |p: (f64, f64)| ((p.0 - p0.0) * dx + (p.1 - p0.1) * dy) / len2;
            let ts: Vec<f64> = corners.iter().map(|&p| t_of(p)).collect();
            let (tmin, tmax) = ts
                .iter()
                .fold((f64::MAX, f64::MIN), |(a, b), &t| (a.min(t), b.max(t)));
            // Half-width of a slab along the normal, in brush units.
            let len = len2.sqrt();
            let (nx, ny) = (-dy / len, dx / len);
            let reach = corners
                .iter()
                .map(|p| ((p.0 - p0.0) * nx + (p.1 - p0.1) * ny).abs())
                .fold(0.0, f64::max)
                + 1.0;
            let at = |t: f64| (p0.0 + dx * t, p0.1 + dy * t);
            let slab = |t0: f64, t1: f64| {
                let (a, b) = (at(t0), at(t1));
                vec![
                    (a.0 + nx * reach, a.1 + ny * reach),
                    (b.0 + nx * reach, b.1 + ny * reach),
                    (b.0 - nx * reach, b.1 - ny * reach),
                    (a.0 - nx * reach, a.1 - ny * reach),
                ]
            };
            for (t0, t1, t) in bands(tmin, tmax, *extend) {
                let color = ColorBrush::color_at(stops, *extend, t);
                // Opaque bands reach under the next one, hiding seams.
                let t1 = if color[3] == 255 {
                    t1 + (t1 - t0) * 0.5
                } else {
                    t1
                };
                out.push(Op::Fill(vec![map(slab(t0, t1))], srgba(color)));
            }
        }
        ColorBrush::Radial {
            c0,
            r0,
            c1,
            r1,
            stops,
            extend,
        } => {
            if stops.is_empty() {
                return;
            }
            let reach = corners
                .iter()
                .map(|p| {
                    let d0 = ((p.0 - c0.0).powi(2) + (p.1 - c0.1).powi(2)).sqrt();
                    let d1 = ((p.0 - c1.0).powi(2) + (p.1 - c1.1).powi(2)).sqrt();
                    d0.max(d1)
                })
                .fold(0.0, f64::max)
                + 1.0;
            let dr = r1 - r0;
            let dc = ((c1.0 - c0.0).powi(2) + (c1.1 - c0.1).powi(2)).sqrt();
            let speed = dr.abs().max(dc);
            if speed <= 1e-9 {
                return;
            }
            // Offsets whose circles can still reach the region.
            let span = (reach / speed).min(64.0);
            // Each band is the disc of its outer circle. Growing circles
            // paint outside in, shrinking ones inside out, so each point
            // keeps the band of the circle through it (the pad bands are
            // the outermost and innermost discs).
            let mut list = bands(-span, 1.0 + span, *extend);
            if dr >= 0.0 {
                list.reverse();
            }
            for (t0, t1, t) in list {
                let far = if dr >= 0.0 { t1 } else { t0 };
                let radius = r0 + dr * far;
                if radius <= 0.0 {
                    continue;
                }
                let center = (c0.0 + (c1.0 - c0.0) * far, c0.1 + (c1.1 - c0.1) * far);
                let color = ColorBrush::color_at(stops, *extend, t);
                let disc: Vec<(f64, f64)> = (0..48)
                    .map(|i| {
                        let (s, c) = (std::f64::consts::TAU * f64::from(i) / 48.0).sin_cos();
                        (center.0 + radius * c, center.1 + radius * s)
                    })
                    .collect();
                out.push(Op::Fill(vec![map(disc)], srgba(color)));
            }
        }
        ColorBrush::Sweep {
            center,
            start,
            end,
            stops,
            extend,
        } => {
            if stops.is_empty() {
                return;
            }
            let reach = corners
                .iter()
                .map(|p| ((p.0 - center.0).powi(2) + (p.1 - center.1).powi(2)).sqrt())
                .fold(0.0, f64::max)
                + 1.0;
            let span = end - start;
            // Two-degree wedges over the full turn; angles clockwise with
            // y up, so a point at angle a lies at (cos a, -sin a).
            for k in 0..180 {
                let (a0, a1) = (f64::from(k) * 2.0, f64::from(k + 1) * 2.0);
                let mid = (a0 + a1) / 2.0;
                let t = if span.abs() <= 1e-9 {
                    if mid < *start { 0.0 } else { 1.0 }
                } else {
                    (mid - start) / span
                };
                let color = ColorBrush::color_at(stops, *extend, t);
                let point = |a: f64| {
                    let (s, c) = a.to_radians().sin_cos();
                    (center.0 + reach * 1.5 * c, center.1 - reach * 1.5 * s)
                };
                let wedge = vec![*center, point(a0 - 0.25), point(mid), point(a1 + 0.25)];
                out.push(Op::Fill(vec![map(wedge)], srgba(color)));
            }
        }
    }
}

/// Bands `(from, to, sample)` covering offsets `lo..hi`: one band for each
/// padded end, `BANDS_PER_UNIT` per unit elsewhere, at most `MAX_BANDS`.
fn bands(lo: f64, hi: f64, extend: ColorExtend) -> Vec<(f64, f64, f64)> {
    let mut out = Vec::new();
    if !(lo.is_finite() && hi.is_finite()) || hi <= lo {
        return out;
    }
    let (inner_lo, inner_hi) = match extend {
        ColorExtend::Pad => (lo.max(0.0), hi.min(1.0)),
        _ => (lo, hi),
    };
    if extend == ColorExtend::Pad && lo < inner_lo {
        out.push((lo, inner_lo, 0.0));
    }
    if inner_hi > inner_lo {
        let n = (((inner_hi - inner_lo) * BANDS_PER_UNIT).ceil() as usize).clamp(1, MAX_BANDS);
        let step = (inner_hi - inner_lo) / n as f64;
        for k in 0..n {
            let t0 = inner_lo + step * k as f64;
            out.push((t0, t0 + step, t0 + step / 2.0));
        }
    }
    if extend == ColorExtend::Pad && hi > inner_hi {
        out.push((inner_hi, hi, 1.0));
    }
    out
}
