//! All 26 HTML Canvas 2D compositing and blending operators, exact-area
//! scanline coverage rasterization, clip mask intersection, and deterministic
//! separable Gaussian shadow pass.

use std::sync::Arc;

use rustic_paint::Srgba;

use super::CanvasError;
use super::paint::PaintSampler;
use super::state::{DrawState, FillRule};
use crate::raster::{RasterLimits, Surface};

/// All 26 HTML Canvas 2D `globalCompositeOperation` modes: 11 Porter-Duff
/// compositing operators and 15 CSS Compositing & Blending Level 1 blend modes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CompositeOp {
    /// Draw source over destination (`"source-over"`, default).
    #[default]
    SourceOver,
    /// Keep source only where destination is opaque (`"source-in"`, unbounded).
    SourceIn,
    /// Keep source only where destination is transparent (`"source-out"`, unbounded).
    SourceOut,
    /// Draw source where destination is opaque, keeping destination elsewhere (`"source-atop"`).
    SourceAtop,
    /// Draw destination over source (`"destination-over"`).
    DestinationOver,
    /// Keep destination only where source is opaque (`"destination-in"`, unbounded).
    DestinationIn,
    /// Keep destination only where source is transparent (`"destination-out"`).
    DestinationOut,
    /// Keep destination where source is opaque, drawing source elsewhere (`"destination-atop"`, unbounded).
    DestinationAtop,
    /// Additive sum clamped to 1.0 (`"lighter"`).
    Lighter,
    /// Replace destination with source (`"copy"`, unbounded).
    Copy,
    /// Keep non-overlapping regions of source and destination (`"xor"`).
    Xor,
    /// Multiply blend mode (`"multiply"`).
    Multiply,
    /// Screen blend mode (`"screen"`).
    Screen,
    /// Overlay blend mode (`"overlay"`).
    Overlay,
    /// Darken blend mode (`"darken"`).
    Darken,
    /// Lighten blend mode (`"lighten"`).
    Lighten,
    /// Color dodge blend mode (`"color-dodge"`).
    ColorDodge,
    /// Color burn blend mode (`"color-burn"`).
    ColorBurn,
    /// Hard light blend mode (`"hard-light"`).
    HardLight,
    /// Soft light blend mode (`"soft-light"`).
    SoftLight,
    /// Difference blend mode (`"difference"`).
    Difference,
    /// Exclusion blend mode (`"exclusion"`).
    Exclusion,
    /// Hue non-separable blend mode (`"hue"`).
    Hue,
    /// Saturation non-separable blend mode (`"saturation"`).
    Saturation,
    /// Color non-separable blend mode (`"color"`).
    Color,
    /// Luminosity non-separable blend mode (`"luminosity"`).
    Luminosity,
}

impl CompositeOp {
    /// All 26 supported HTML Canvas 2D `globalCompositeOperation` values.
    pub const ALL: [Self; 26] = [
        Self::SourceOver,
        Self::SourceIn,
        Self::SourceOut,
        Self::SourceAtop,
        Self::DestinationOver,
        Self::DestinationIn,
        Self::DestinationOut,
        Self::DestinationAtop,
        Self::Lighter,
        Self::Copy,
        Self::Xor,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::HardLight,
        Self::SoftLight,
        Self::Difference,
        Self::Exclusion,
        Self::Hue,
        Self::Saturation,
        Self::Color,
        Self::Luminosity,
    ];

    /// Parse a Canvas 2D `globalCompositeOperation` string.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "source-over" => Some(Self::SourceOver),
            "source-in" => Some(Self::SourceIn),
            "source-out" => Some(Self::SourceOut),
            "source-atop" => Some(Self::SourceAtop),
            "destination-over" => Some(Self::DestinationOver),
            "destination-in" => Some(Self::DestinationIn),
            "destination-out" => Some(Self::DestinationOut),
            "destination-atop" => Some(Self::DestinationAtop),
            "lighter" => Some(Self::Lighter),
            "copy" => Some(Self::Copy),
            "xor" => Some(Self::Xor),
            "multiply" => Some(Self::Multiply),
            "screen" => Some(Self::Screen),
            "overlay" => Some(Self::Overlay),
            "darken" => Some(Self::Darken),
            "lighten" => Some(Self::Lighten),
            "color-dodge" => Some(Self::ColorDodge),
            "color-burn" => Some(Self::ColorBurn),
            "hard-light" => Some(Self::HardLight),
            "soft-light" => Some(Self::SoftLight),
            "difference" => Some(Self::Difference),
            "exclusion" => Some(Self::Exclusion),
            "hue" => Some(Self::Hue),
            "saturation" => Some(Self::Saturation),
            "color" => Some(Self::Color),
            "luminosity" => Some(Self::Luminosity),
            _ => None,
        }
    }

    /// Canonical Canvas 2D `globalCompositeOperation` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SourceOver => "source-over",
            Self::SourceIn => "source-in",
            Self::SourceOut => "source-out",
            Self::SourceAtop => "source-atop",
            Self::DestinationOver => "destination-over",
            Self::DestinationIn => "destination-in",
            Self::DestinationOut => "destination-out",
            Self::DestinationAtop => "destination-atop",
            Self::Lighter => "lighter",
            Self::Copy => "copy",
            Self::Xor => "xor",
            Self::Multiply => "multiply",
            Self::Screen => "screen",
            Self::Overlay => "overlay",
            Self::Darken => "darken",
            Self::Lighten => "lighten",
            Self::ColorDodge => "color-dodge",
            Self::ColorBurn => "color-burn",
            Self::HardLight => "hard-light",
            Self::SoftLight => "soft-light",
            Self::Difference => "difference",
            Self::Exclusion => "exclusion",
            Self::Hue => "hue",
            Self::Saturation => "saturation",
            Self::Color => "color",
            Self::Luminosity => "luminosity",
        }
    }

    /// Whether a transparent source pixel (`alpha == 0`) still modifies the
    /// destination inside the clipping region (Porter-Duff unbounded operators).
    pub const fn is_unbounded(self) -> bool {
        matches!(
            self,
            Self::SourceIn
                | Self::SourceOut
                | Self::DestinationIn
                | Self::DestinationAtop
                | Self::Copy
        )
    }
}

/// Composite one premultiplied RGBA pixel `src` over `dst` (channels in `0.0..=1.0`).
pub(crate) fn composite_pixel(op: CompositeOp, src: [f64; 4], dst: [f64; 4]) -> [f64; 4] {
    let sa = src[3].clamp(0.0, 1.0);
    let da = dst[3].clamp(0.0, 1.0);
    let out = match op {
        CompositeOp::SourceOver => {
            let k = 1.0 - sa;
            [
                src[0] + dst[0] * k,
                src[1] + dst[1] * k,
                src[2] + dst[2] * k,
                sa + da * k,
            ]
        }
        CompositeOp::SourceIn => [src[0] * da, src[1] * da, src[2] * da, sa * da],
        CompositeOp::SourceOut => {
            let k = 1.0 - da;
            [src[0] * k, src[1] * k, src[2] * k, sa * k]
        }
        CompositeOp::SourceAtop => {
            let k = 1.0 - sa;
            [
                src[0] * da + dst[0] * k,
                src[1] * da + dst[1] * k,
                src[2] * da + dst[2] * k,
                da,
            ]
        }
        CompositeOp::DestinationOver => {
            let k = 1.0 - da;
            [
                src[0] * k + dst[0],
                src[1] * k + dst[1],
                src[2] * k + dst[2],
                sa * k + da,
            ]
        }
        CompositeOp::DestinationIn => [dst[0] * sa, dst[1] * sa, dst[2] * sa, da * sa],
        CompositeOp::DestinationOut => {
            let k = 1.0 - sa;
            [dst[0] * k, dst[1] * k, dst[2] * k, da * k]
        }
        CompositeOp::DestinationAtop => {
            let k = 1.0 - da;
            [
                src[0] * k + dst[0] * sa,
                src[1] * k + dst[1] * sa,
                src[2] * k + dst[2] * sa,
                sa,
            ]
        }
        CompositeOp::Lighter => [
            (src[0] + dst[0]).min(1.0),
            (src[1] + dst[1]).min(1.0),
            (src[2] + dst[2]).min(1.0),
            (sa + da).min(1.0),
        ],
        CompositeOp::Copy => src,
        CompositeOp::Xor => {
            let ks = 1.0 - da;
            let kd = 1.0 - sa;
            [
                src[0] * ks + dst[0] * kd,
                src[1] * ks + dst[1] * kd,
                src[2] * ks + dst[2] * kd,
                sa * ks + da * kd,
            ]
        }
        _ => {
            // CSS Compositing & Blending Level 1 blend modes use source-over alpha.
            if sa == 0.0 {
                return dst;
            }
            let cs = [
                (src[0] / sa).clamp(0.0, 1.0),
                (src[1] / sa).clamp(0.0, 1.0),
                (src[2] / sa).clamp(0.0, 1.0),
            ];
            let cb = if da > 0.0 {
                [
                    (dst[0] / da).clamp(0.0, 1.0),
                    (dst[1] / da).clamp(0.0, 1.0),
                    (dst[2] / da).clamp(0.0, 1.0),
                ]
            } else {
                [0.0; 3]
            };
            let blended = blend_rgb(op, cb, cs);
            let ao = sa + da * (1.0 - sa);
            let ks = sa * (1.0 - da);
            let kd = da * (1.0 - sa);
            let kb = sa * da;
            [
                cs[0] * ks + cb[0] * kd + blended[0] * kb,
                cs[1] * ks + cb[1] * kd + blended[1] * kb,
                cs[2] * ks + cb[2] * kd + blended[2] * kb,
                ao,
            ]
        }
    };
    let a = out[3].clamp(0.0, 1.0);
    [
        out[0].clamp(0.0, a),
        out[1].clamp(0.0, a),
        out[2].clamp(0.0, a),
        a,
    ]
}

fn blend_rgb(op: CompositeOp, cb: [f64; 3], cs: [f64; 3]) -> [f64; 3] {
    let sep = |f: &dyn Fn(f64, f64) -> f64| [f(cb[0], cs[0]), f(cb[1], cs[1]), f(cb[2], cs[2])];
    let multiply = |b: f64, s: f64| b * s;
    let screen = |b: f64, s: f64| b + s - b * s;
    let hard_light = |b: f64, s: f64| {
        if s <= 0.5 {
            multiply(b, 2.0 * s)
        } else {
            screen(b, 2.0 * s - 1.0)
        }
    };
    let lum = |c: [f64; 3]| 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
    let clip_color = |c: [f64; 3]| {
        let l = lum(c);
        let n = c[0].min(c[1]).min(c[2]);
        let x = c[0].max(c[1]).max(c[2]);
        let mut c = c;
        if n < 0.0 && l - n != 0.0 {
            c = c.map(|v| l + (v - l) * l / (l - n));
        }
        if x > 1.0 && x - l != 0.0 {
            c = c.map(|v| l + (v - l) * (1.0 - l) / (x - l));
        }
        c
    };
    let set_lum = |c: [f64; 3], l: f64| {
        let d = l - lum(c);
        clip_color(c.map(|v| v + d))
    };
    let sat = |c: [f64; 3]| c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]);
    let set_sat = |c: [f64; 3], s: f64| {
        let n = c[0].min(c[1]).min(c[2]);
        let x = c[0].max(c[1]).max(c[2]);
        if x > n {
            c.map(|v| (v - n) * s / (x - n))
        } else {
            [0.0; 3]
        }
    };
    match op {
        CompositeOp::Multiply => sep(&multiply),
        CompositeOp::Screen => sep(&screen),
        CompositeOp::Overlay => sep(&|b, s| hard_light(s, b)),
        CompositeOp::Darken => sep(&f64::min),
        CompositeOp::Lighten => sep(&f64::max),
        CompositeOp::ColorDodge => sep(&|b, s| {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        CompositeOp::ColorBurn => sep(&|b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        CompositeOp::HardLight => sep(&hard_light),
        CompositeOp::SoftLight => sep(&|b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        CompositeOp::Difference => sep(&|b, s| (b - s).abs()),
        CompositeOp::Exclusion => sep(&|b, s| b + s - 2.0 * b * s),
        CompositeOp::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        CompositeOp::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        CompositeOp::Color => set_lum(cs, lum(cb)),
        CompositeOp::Luminosity => set_lum(cb, lum(cs)),
        _ => cs,
    }
}

#[inline]
pub(crate) fn write_composited(dst_bytes: &mut [u8], op: CompositeOp, src: [f64; 4], clip: f64) {
    if clip <= 0.0 {
        return;
    }
    if src[3] <= 0.0 && !op.is_unbounded() {
        return;
    }
    let dst = [
        f64::from(dst_bytes[0]) / 255.0,
        f64::from(dst_bytes[1]) / 255.0,
        f64::from(dst_bytes[2]) / 255.0,
        f64::from(dst_bytes[3]) / 255.0,
    ];
    let comp = composite_pixel(op, src, dst);
    let out = if clip >= 1.0 {
        comp
    } else {
        let keep = 1.0 - clip;
        [
            dst[0] * keep + comp[0] * clip,
            dst[1] * keep + comp[1] * clip,
            dst[2] * keep + comp[2] * clip,
            dst[3] * keep + comp[3] * clip,
        ]
    };
    let a = (out[3] * 255.0).round().clamp(0.0, 255.0) as u8;
    dst_bytes[0] = ((out[0] * 255.0).round().clamp(0.0, 255.0) as u8).min(a);
    dst_bytes[1] = ((out[1] * 255.0).round().clamp(0.0, 255.0) as u8).min(a);
    dst_bytes[2] = ((out[2] * 255.0).round().clamp(0.0, 255.0) as u8).min(a);
    dst_bytes[3] = a;
}

/// Sutherland–Hodgman polygon clip against axis-aligned `bounds = (x0, y0, x1, y1)`.
fn clip_polygon(contour: &[(f64, f64)], bounds: (f64, f64, f64, f64)) -> Vec<(f64, f64)> {
    let mut points = contour.to_vec();
    let (x0, y0, x1, y1) = bounds;
    for (axis, bound, greater) in [(0, x0, true), (0, x1, false), (1, y0, true), (1, y1, false)] {
        if points.is_empty() {
            break;
        }
        let inside = |p: (f64, f64)| {
            let v = if axis == 0 { p.0 } else { p.1 };
            if greater { v >= bound } else { v <= bound }
        };
        let cross = |a: (f64, f64), b: (f64, f64)| {
            let (av, bv) = if axis == 0 { (a.0, b.0) } else { (a.1, b.1) };
            let denom = bv - av;
            let t = if denom != 0.0 {
                (bound - av) / denom
            } else {
                0.0
            };
            let x = a.0 + (b.0 - a.0) * t;
            let y = a.1 + (b.1 - a.1) * t;
            if axis == 0 { (bound, y) } else { (x, bound) }
        };
        let input = std::mem::take(&mut points);
        let mut prev = input[input.len() - 1];
        for &curr in &input {
            match (inside(prev), inside(curr)) {
                (true, true) => points.push(curr),
                (true, false) => points.push(cross(prev, curr)),
                (false, true) => {
                    points.push(cross(prev, curr));
                    points.push(curr);
                }
                (false, false) => {}
            }
            prev = curr;
        }
    }
    points
}

fn accumulate_edge(
    acc: &mut [f64],
    stride: usize,
    w: usize,
    h: usize,
    p0: (f64, f64),
    p1: (f64, f64),
) {
    if p0.1 == p1.1 {
        return;
    }
    let (dir, p0, p1) = if p0.1 < p1.1 {
        (1.0, p0, p1)
    } else {
        (-1.0, p1, p0)
    };
    let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
    let max_x = w as f64;
    let mut x = p0.0.clamp(0.0, max_x);
    let first = p0.1.floor().max(0.0) as usize;
    let last = (p1.1.ceil().max(0.0) as usize).min(h);
    for row in first..last {
        let top = (row as f64).max(p0.1);
        let bottom = ((row + 1) as f64).min(p1.1);
        let dy = bottom - top;
        if dy <= 0.0 {
            continue;
        }
        let x_next = (x + dxdy * dy).clamp(0.0, max_x);
        let d = dy * dir;
        let (xa, xb) = if x < x_next { (x, x_next) } else { (x_next, x) };
        let line = &mut acc[row * stride..(row + 1) * stride];
        let xa_floor = xa.floor();
        let ia = (xa_floor as usize).min(w);
        let ib = (xb.ceil() as usize).min(w);
        if ib <= ia + 1 {
            let mid = (0.5 * (x + x_next) - xa_floor).clamp(0.0, 1.0);
            line[ia] += d - d * mid;
            line[ia + 1] += d * mid;
        } else {
            let s = 1.0 / (xb - xa);
            let fa = xa - xa_floor;
            let a0 = 0.5 * s * (1.0 - fa) * (1.0 - fa);
            let fb = xb - ib as f64 + 1.0;
            let am = 0.5 * s * fb * fb;
            line[ia] += d * a0;
            if ib == ia + 2 {
                line[ia + 1] += d * (1.0 - a0 - am);
            } else {
                let a1 = s * (1.5 - fa);
                line[ia + 1] += d * (a1 - a0);
                for cell in &mut line[ia + 2..ib - 1] {
                    *cell += d * s;
                }
                let a2 = a1 + (ib - ia - 3) as f64 * s;
                line[ib - 1] += d * (1.0 - a2 - am);
            }
            line[ib] += d * am;
        }
        x = x_next;
    }
}

/// Compute exact-area antialiased coverage in `0.0..=1.0` for `polygons` over
/// the pixel window `(bx, by, bw, bh)`.
pub(crate) fn rasterize_coverage(
    polygons: &[Vec<(f64, f64)>],
    (bx, by, bw, bh): (f64, f64, usize, usize),
    rule: FillRule,
    limits: RasterLimits,
) -> Result<Vec<f64>, CanvasError> {
    if bw == 0 || bh == 0 {
        return Ok(Vec::new());
    }
    let stride = bw.checked_add(2).ok_or(CanvasError::MemoryLimit)?;
    let acc_len = stride.checked_mul(bh).ok_or(CanvasError::MemoryLimit)?;
    let acc_bytes = acc_len
        .checked_mul(std::mem::size_of::<f64>())
        .ok_or(CanvasError::MemoryLimit)?;
    if acc_bytes > limits.max_bytes {
        return Err(CanvasError::MemoryLimit);
    }
    if (acc_len as u64) > limits.max_work {
        return Err(CanvasError::WorkLimit);
    }

    let mut acc = vec![0.0_f64; acc_len];
    let window = (bx, by, bx + bw as f64, by + bh as f64);
    for poly in polygons {
        if poly.len() < 3 {
            continue;
        }
        let clipped = clip_polygon(poly, window);
        if clipped.len() < 3 {
            continue;
        }
        let mut prev = clipped[clipped.len() - 1];
        for &curr in &clipped {
            accumulate_edge(
                &mut acc,
                stride,
                bw,
                bh,
                (prev.0 - bx, prev.1 - by),
                (curr.0 - bx, curr.1 - by),
            );
            prev = curr;
        }
    }

    let out_len = bw.checked_mul(bh).ok_or(CanvasError::MemoryLimit)?;
    let mut out = vec![0.0_f64; out_len];
    let even_odd = rule == FillRule::EvenOdd;
    for row in 0..bh {
        let mut sum = 0.0;
        for col in 0..bw {
            sum += acc[row * stride + col];
            out[row * bw + col] = if even_odd {
                let t = sum.abs() % 2.0;
                if t > 1.0 { 2.0 - t } else { t }
            } else {
                sum.abs().min(1.0)
            };
        }
    }
    Ok(out)
}

/// Tight bounding box of `polygons` intersected with `limit = (x0, y0, x1, y1)`.
pub(crate) fn polygon_window(
    polygons: &[Vec<(f64, f64)>],
    limit: (f64, f64, f64, f64),
) -> Option<(f64, f64, usize, usize)> {
    let mut b = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for p in polygons.iter().filter(|c| c.len() >= 3).flatten() {
        if p.0.is_finite() && p.1.is_finite() {
            b.0 = b.0.min(p.0);
            b.1 = b.1.min(p.1);
            b.2 = b.2.max(p.0);
            b.3 = b.3.max(p.1);
        }
    }
    if !(b.0 < b.2 && b.1 < b.3) {
        return None;
    }
    let x0 = b.0.max(limit.0).floor();
    let y0 = b.1.max(limit.1).floor();
    let x1 = b.2.min(limit.2).ceil();
    let y1 = b.3.min(limit.3).ceil();
    (x0 < x1 && y0 < y1).then_some((x0, y0, (x1 - x0) as usize, (y1 - y0) as usize))
}

/// Deterministic `e^-x` for `x >= 0` in plain `f64` arithmetic.
fn exp_neg(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 || x > 745.0 {
        return if x < 0.0 { 1.0 } else { 0.0 };
    }
    let mut halvings = 0;
    let mut r = x;
    while r > 0.5 {
        r *= 0.5;
        halvings += 1;
    }
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..=16 {
        term *= -r / f64::from(k);
        sum += term;
    }
    for _ in 0..halvings {
        sum *= sum;
    }
    sum
}

fn box_size(sigma: f64) -> isize {
    (sigma * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5).floor() as isize
}

pub(crate) fn shadow_blur_reach(sigma: f64) -> usize {
    if sigma.is_nan() || sigma <= 0.001 {
        return 0;
    }
    let exact = (3.0 * sigma).ceil();
    let boxes = if sigma >= 2.0 {
        2.0 * box_size(sigma) as f64
    } else {
        0.0
    };
    let reach = exact.max(boxes) + 2.0;
    if reach < 10_000.0 {
        reach as usize
    } else {
        10_000
    }
}

const BOX_ONE: f64 = 4_294_967_296.0;

fn box_pass(line: &mut [f64], lo: isize, hi: isize, prefix: &mut Vec<i64>) {
    let n = line.len() as isize;
    prefix.clear();
    prefix.push(0);
    let mut sum = 0i64;
    let fixed: Vec<i64> = line.iter().map(|&v| (v * BOX_ONE).round() as i64).collect();
    for &v in &fixed {
        sum = sum.saturating_add(v);
        prefix.push(sum);
    }
    let width = (hi - lo + 1) as f64;
    let out: Vec<f64> = (0..n)
        .map(|x| {
            let (a, b) = (x + lo, x + hi);
            let ca = a.clamp(0, n);
            let cb = (b + 1).clamp(0, n);
            let inside = if cb > ca {
                prefix[cb as usize] - prefix[ca as usize]
            } else {
                0
            };
            inside as f64 / BOX_ONE / width
        })
        .collect();
    line.copy_from_slice(&out);
}

fn blur_line(line: &mut [f64], sigma: f64, kernel: &[f64], prefix: &mut Vec<i64>) {
    if line.is_empty() {
        return;
    }
    if sigma >= 2.0 {
        let d = box_size(sigma).max(1);
        if d % 2 == 1 {
            let h = (d - 1) / 2;
            for _ in 0..3 {
                box_pass(line, -h, h, prefix);
            }
        } else {
            let h = d / 2;
            box_pass(line, -h, h - 1, prefix);
            box_pass(line, -h + 1, h, prefix);
            box_pass(line, -h, h, prefix);
        }
        return;
    }
    let r = kernel.len() / 2;
    let n = line.len();
    let input = line.to_vec();
    for (x, out) in line.iter_mut().enumerate() {
        let mut sum = 0.0;
        for (k, w) in kernel.iter().enumerate() {
            let i = (x + k).saturating_sub(r).min(n - 1);
            sum += w * input[i];
        }
        *out = sum;
    }
}

fn gaussian_kernel(sigma: f64) -> Vec<f64> {
    if sigma >= 2.0 {
        return Vec::new();
    }
    let r = (3.0 * sigma).ceil() as i32;
    let weights: Vec<f64> = (-r..=r)
        .map(|k| exp_neg(f64::from(k * k) / (2.0 * sigma * sigma)))
        .collect();
    let total: f64 = weights.iter().sum();
    weights.into_iter().map(|w| w / total).collect()
}

/// Separable Gaussian blur of a `w × h` alpha buffer in place.
pub(crate) fn blur_alpha(
    values: &mut [f64],
    (w, h): (usize, usize),
    sigma: f64,
    limits: RasterLimits,
) -> Result<(), CanvasError> {
    if sigma.is_nan() || sigma <= 0.001 || w == 0 || h == 0 {
        return Ok(());
    }
    let kernel = gaussian_kernel(sigma);
    let passes = if kernel.is_empty() { 3 } else { kernel.len() } as u64;
    let work = 2u64
        .saturating_mul(passes)
        .saturating_mul((w as u64).saturating_mul(h as u64));
    if work > limits.max_work {
        return Err(CanvasError::WorkLimit);
    }
    let mut prefix = Vec::new();
    for row in values.chunks_exact_mut(w) {
        blur_line(row, sigma, &kernel, &mut prefix);
    }
    let mut col_buf = vec![0.0; h];
    for x in 0..w {
        for (y, cell) in col_buf.iter_mut().enumerate() {
            *cell = values[y * w + x];
        }
        blur_line(&mut col_buf, sigma, &kernel, &mut prefix);
        for (y, &cell) in col_buf.iter().enumerate() {
            values[y * w + x] = cell;
        }
    }
    Ok(())
}

/// Composite a blurred, offset shadow derived from `alpha_buf` (covering
/// device-space `(ax, ay, aw, ah)`) onto `surface`.
#[allow(
    clippy::too_many_arguments,
    reason = "shadow pass needs surface, alpha buffer geometry, blur/offset/tint, clip and limits"
)]
pub(crate) fn composite_shadow_from_alpha(
    surface: &mut Surface,
    alpha_buf: &[f64],
    (ax, ay, aw, ah): (f64, f64, usize, usize),
    state: &DrawState,
    limits: RasterLimits,
) -> Result<(), CanvasError> {
    if !state.has_shadow() {
        return Ok(());
    }
    let cw = surface.width() as usize;
    let ch = surface.height() as usize;
    let sigma = (state.shadow_blur * 0.5).max(0.0);
    let pad = shadow_blur_reach(sigma).min(cw.max(ch).saturating_add(64));
    let ew = aw
        .checked_add(pad.saturating_mul(2))
        .ok_or(CanvasError::MemoryLimit)?;
    let eh = ah
        .checked_add(pad.saturating_mul(2))
        .ok_or(CanvasError::MemoryLimit)?;
    let buf_len = ew.checked_mul(eh).ok_or(CanvasError::MemoryLimit)?;
    let buf_bytes = buf_len
        .checked_mul(std::mem::size_of::<f64>())
        .ok_or(CanvasError::MemoryLimit)?;
    if buf_bytes > limits.max_bytes {
        return Err(CanvasError::MemoryLimit);
    }

    let mut blurred = vec![0.0_f64; buf_len];
    for row in 0..ah {
        let dst_start = (row + pad) * ew + pad;
        let src_start = row * aw;
        blurred[dst_start..dst_start + aw].copy_from_slice(&alpha_buf[src_start..src_start + aw]);
    }
    blur_alpha(&mut blurred, (ew, eh), sigma, limits)?;

    let ex = ax - pad as f64;
    let ey = ay - pad as f64;
    let ox = state.shadow_offset_x;
    let oy = state.shadow_offset_y;
    let sc = state.shadow_color;
    let sc_a = f64::from(sc.a) / 255.0;
    let sc_rgb = [
        (f64::from(sc.r) / 255.0) * sc_a,
        (f64::from(sc.g) / 255.0) * sc_a,
        (f64::from(sc.b) / 255.0) * sc_a,
    ];
    let op = state.composite_op;
    let clip_mask = state.clip_mask.as_deref();

    let (rx0, ry0, rx1, ry1) = if op.is_unbounded() {
        (0usize, 0usize, cw, ch)
    } else {
        let x0 = (ex + ox).floor().max(0.0).min(cw as f64) as usize;
        let y0 = (ey + oy).floor().max(0.0).min(ch as f64) as usize;
        let x1 = (ex + ew as f64 + ox).ceil().max(0.0).min(cw as f64) as usize;
        let y1 = (ey + eh as f64 + oy).ceil().max(0.0).min(ch as f64) as usize;
        (x0, y0, x1, y1)
    };

    let sample_blurred = |sx: isize, sy: isize| -> f64 {
        if sx < 0 || sy < 0 || sx >= ew as isize || sy >= eh as isize {
            0.0
        } else {
            blurred[sy as usize * ew + sx as usize]
        }
    };

    let pixels = surface.pixels_mut_internal();
    for py in ry0..ry1 {
        let src_y = py as f64 - oy - ey;
        let iy = src_y.floor() as isize;
        let fy = src_y - iy as f64;
        for px in rx0..rx1 {
            let idx = py * cw + px;
            let clip = clip_mask.map_or(1.0, |m| f64::from(m[idx]) / 255.0);
            if clip <= 0.0 {
                continue;
            }
            let src_x = px as f64 - ox - ex;
            let ix = src_x.floor() as isize;
            let fx = src_x - ix as f64;
            let a = sample_blurred(ix, iy) * (1.0 - fx) * (1.0 - fy)
                + sample_blurred(ix + 1, iy) * fx * (1.0 - fy)
                + sample_blurred(ix, iy + 1) * (1.0 - fx) * fy
                + sample_blurred(ix + 1, iy + 1) * fx * fy;
            let a = a.clamp(0.0, 1.0);
            let src = if a > 0.0 {
                [sc_rgb[0] * a, sc_rgb[1] * a, sc_rgb[2] * a, sc_a * a]
            } else {
                [0.0; 4]
            };
            write_composited(&mut pixels[idx * 4..idx * 4 + 4], op, src, clip);
        }
    }
    Ok(())
}

/// Paint `polygons` onto `surface` using `sampler`, `rule`, `state` (alpha,
/// shadow, composite op, clip mask) and `limits`.
pub(crate) fn paint_polygons(
    surface: &mut Surface,
    polygons: &[Vec<(f64, f64)>],
    rule: FillRule,
    sampler: &PaintSampler,
    state: &DrawState,
    limits: RasterLimits,
) -> Result<(), CanvasError> {
    let cw = surface.width() as usize;
    let ch = surface.height() as usize;
    let global_alpha = f64::from(state.global_alpha).clamp(0.0, 1.0);
    let op = state.composite_op;
    let has_shadow = state.has_shadow();

    if has_shadow {
        let sigma = (state.shadow_blur * 0.5).max(0.0);
        let reach = shadow_blur_reach(sigma) as f64;
        let ox = state.shadow_offset_x;
        let oy = state.shadow_offset_y;
        // Include off-canvas parts of the shape whose shadow can enter the canvas.
        let shadow_src_limit = (
            (-ox - reach).min(0.0),
            (-oy - reach).min(0.0),
            (cw as f64 - ox + reach).max(cw as f64),
            (ch as f64 - oy + reach).max(ch as f64),
        );
        if let Some((sx, sy, sw, sh)) = polygon_window(polygons, shadow_src_limit) {
            let cover = rasterize_coverage(polygons, (sx, sy, sw, sh), rule, limits)?;
            let mut alpha_buf = vec![0.0_f64; sw * sh];
            for row in 0..sh {
                let py = sy + row as f64 + 0.5;
                for col in 0..sw {
                    let c = cover[row * sw + col];
                    if c > 0.0 {
                        let px = sx + col as f64 + 0.5;
                        let p = sampler.sample(px, py);
                        alpha_buf[row * sw + col] = (p[3] * c * global_alpha).clamp(0.0, 1.0);
                    }
                }
            }
            composite_shadow_from_alpha(surface, &alpha_buf, (sx, sy, sw, sh), state, limits)?;
        } else if op.is_unbounded() {
            composite_empty_unbounded(surface, state);
        }
    }

    let canvas_bounds = (0.0, 0.0, cw as f64, ch as f64);
    let win = polygon_window(polygons, canvas_bounds);
    let Some((bx, by, bw, bh)) = win else {
        if op.is_unbounded() {
            composite_empty_unbounded(surface, state);
        }
        return Ok(());
    };

    let cover = rasterize_coverage(polygons, (bx, by, bw, bh), rule, limits)?;
    let ox = bx as usize;
    let oy = by as usize;
    let clip_mask = state.clip_mask.as_deref();
    let pixels = surface.pixels_mut_internal();

    if !op.is_unbounded() {
        for row in 0..bh {
            let py = oy + row;
            let py_c = py as f64 + 0.5;
            for col in 0..bw {
                let c = cover[row * bw + col];
                if c <= 0.0 {
                    continue;
                }
                let px = ox + col;
                let idx = py * cw + px;
                let clip = clip_mask.map_or(1.0, |m| f64::from(m[idx]) / 255.0);
                if clip <= 0.0 {
                    continue;
                }
                let p = sampler.sample(px as f64 + 0.5, py_c);
                let factor = c * global_alpha;
                let src = [p[0] * factor, p[1] * factor, p[2] * factor, p[3] * factor];
                write_composited(&mut pixels[idx * 4..idx * 4 + 4], op, src, clip);
            }
        }
    } else {
        for py in 0..ch {
            let py_c = py as f64 + 0.5;
            for px in 0..cw {
                let idx = py * cw + px;
                let clip = clip_mask.map_or(1.0, |m| f64::from(m[idx]) / 255.0);
                if clip <= 0.0 {
                    continue;
                }
                let src = if px >= ox && px < ox + bw && py >= oy && py < oy + bh {
                    let c = cover[(py - oy) * bw + (px - ox)];
                    if c > 0.0 {
                        let p = sampler.sample(px as f64 + 0.5, py_c);
                        let factor = c * global_alpha;
                        [p[0] * factor, p[1] * factor, p[2] * factor, p[3] * factor]
                    } else {
                        [0.0; 4]
                    }
                } else {
                    [0.0; 4]
                };
                write_composited(&mut pixels[idx * 4..idx * 4 + 4], op, src, clip);
            }
        }
    }
    Ok(())
}

/// Composite an empty (all-transparent) source with an unbounded operator over
/// the clipped canvas.
pub(crate) fn composite_empty_unbounded(surface: &mut Surface, state: &DrawState) {
    let op = state.composite_op;
    if !op.is_unbounded() {
        return;
    }
    let cw = surface.width() as usize;
    let ch = surface.height() as usize;
    let clip_mask = state.clip_mask.as_deref();
    let pixels = surface.pixels_mut_internal();
    for idx in 0..(cw * ch) {
        let clip = clip_mask.map_or(1.0, |m| f64::from(m[idx]) / 255.0);
        if clip <= 0.0 {
            continue;
        }
        write_composited(&mut pixels[idx * 4..idx * 4 + 4], op, [0.0; 4], clip);
    }
}

/// Clear pixels covered by `polygons` (subject to active clip mask) to
/// transparent black, bypassing `globalAlpha`, `composite_op` and shadows.
pub(crate) fn clear_polygons(
    surface: &mut Surface,
    polygons: &[Vec<(f64, f64)>],
    state: &DrawState,
    limits: RasterLimits,
) -> Result<(), CanvasError> {
    let cw = surface.width() as usize;
    let ch = surface.height() as usize;
    let Some((bx, by, bw, bh)) = polygon_window(polygons, (0.0, 0.0, cw as f64, ch as f64)) else {
        return Ok(());
    };
    let cover = rasterize_coverage(polygons, (bx, by, bw, bh), FillRule::NonZero, limits)?;
    let ox = bx as usize;
    let oy = by as usize;
    let clip_mask = state.clip_mask.as_deref();
    let pixels = surface.pixels_mut_internal();
    for row in 0..bh {
        let py = oy + row;
        for col in 0..bw {
            let c = cover[row * bw + col];
            if c <= 0.0 {
                continue;
            }
            let px = ox + col;
            let idx = py * cw + px;
            let clip = clip_mask.map_or(1.0, |m| f64::from(m[idx]) / 255.0);
            let clear = c * clip;
            if clear <= 0.0 {
                continue;
            }
            let p = &mut pixels[idx * 4..idx * 4 + 4];
            if clear >= 1.0 {
                p.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                let keep = 1.0 - clear;
                for ch_byte in p.iter_mut() {
                    *ch_byte = (f64::from(*ch_byte) * keep).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    Ok(())
}

/// Intersect `state.clip_mask` with the antialiased coverage of `polygons`
/// under `rule`, allocating a fresh `Arc<Vec<u8>>` so saved snapshots remain immutable.
pub(crate) fn intersect_clip_mask(
    width: u32,
    height: u32,
    polygons: &[Vec<(f64, f64)>],
    rule: FillRule,
    state: &mut DrawState,
    limits: RasterLimits,
) -> Result<(), CanvasError> {
    let cw = width as usize;
    let ch = height as usize;
    let len = cw.checked_mul(ch).ok_or(CanvasError::MemoryLimit)?;
    if len > limits.max_bytes {
        return Err(CanvasError::MemoryLimit);
    }
    let mut new_mask = vec![0u8; len];
    if let Some((bx, by, bw, bh)) = polygon_window(polygons, (0.0, 0.0, cw as f64, ch as f64)) {
        let cover = rasterize_coverage(polygons, (bx, by, bw, bh), rule, limits)?;
        let ox = bx as usize;
        let oy = by as usize;
        for row in 0..bh {
            let py = oy + row;
            for col in 0..bw {
                let c = (cover[row * bw + col] * 255.0).round().clamp(0.0, 255.0) as u8;
                new_mask[py * cw + (ox + col)] = c;
            }
        }
    }
    if let Some(existing) = &state.clip_mask {
        for (dst, &prev) in new_mask.iter_mut().zip(existing.iter()) {
            *dst = ((u32::from(*dst) * u32::from(prev) + 127) / 255) as u8;
        }
    }
    state.clip_mask = Some(Arc::new(new_mask));
    Ok(())
}

/// Helper for premultiplying a straight-alpha [`Srgba`] pixel to `[r, g, b, a]` bytes.
#[inline]
pub(crate) fn premultiply_rgba(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    if a == 0 {
        return [0, 0, 0, 0];
    }
    if a == 255 {
        return [r, g, b, 255];
    }
    let af = u32::from(a);
    [
        ((u32::from(r) * af + 127) / 255) as u8,
        ((u32::from(g) * af + 127) / 255) as u8,
        ((u32::from(b) * af + 127) / 255) as u8,
        a,
    ]
}

/// Silence unused import warning for Srgba if only used in signatures.
#[allow(
    dead_code,
    reason = "helper for converting Srgba directly to premul bytes"
)]
pub(crate) fn premultiply_srgba(c: Srgba) -> [u8; 4] {
    premultiply_rgba(c.r, c.g, c.b, c.a)
}
