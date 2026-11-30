//! Canvas 2D paints: solid colors, linear/radial/conic gradients and image patterns.

use std::f64::consts::TAU;
use std::sync::Arc;

use rustic_css::{Color, CssParser};
use rustic_paint::{Image, Srgba, srgba};

use super::CanvasError;
use super::state::Affine2D;

/// One color stop in a Canvas 2D gradient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    /// Normalized stop position in `0.0..=1.0`.
    pub offset: f32,
    /// Straight-alpha sRGB color at this stop.
    pub color: Srgba,
}

/// A linear gradient (`CanvasGradient` from `createLinearGradient`).
#[derive(Clone, Debug, PartialEq)]
pub struct LinearGradient {
    /// Start x coordinate in user space.
    pub x0: f64,
    /// Start y coordinate in user space.
    pub y0: f64,
    /// End x coordinate in user space.
    pub x1: f64,
    /// End y coordinate in user space.
    pub y1: f64,
    /// Color stops in insertion order.
    pub stops: Vec<GradientStop>,
}

impl LinearGradient {
    /// Construct a linear gradient, validating that all coordinates are finite.
    pub fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Result<Self, CanvasError> {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err(CanvasError::InvalidArgument);
        }
        Ok(Self {
            x0,
            y0,
            x1,
            y1,
            stops: Vec::new(),
        })
    }

    /// Add a color stop at `offset` in `0.0..=1.0`.
    pub fn add_color_stop(&mut self, offset: f32, color: Srgba) -> Result<(), CanvasError> {
        validate_stop_offset(offset)?;
        self.stops.push(GradientStop { offset, color });
        Ok(())
    }
}

/// A two-circle conical radial gradient (`CanvasGradient` from `createRadialGradient`).
#[derive(Clone, Debug, PartialEq)]
pub struct RadialGradient {
    /// Start circle center x in user space.
    pub x0: f64,
    /// Start circle center y in user space.
    pub y0: f64,
    /// Start circle radius (`>= 0`).
    pub r0: f64,
    /// End circle center x in user space.
    pub x1: f64,
    /// End circle center y in user space.
    pub y1: f64,
    /// End circle radius (`>= 0`).
    pub r1: f64,
    /// Color stops in insertion order.
    pub stops: Vec<GradientStop>,
}

impl RadialGradient {
    /// Construct a two-circle radial gradient, validating finiteness and nonnegative radii.
    pub fn new(x0: f64, y0: f64, r0: f64, x1: f64, y1: f64, r1: f64) -> Result<Self, CanvasError> {
        if !(x0.is_finite()
            && y0.is_finite()
            && r0.is_finite()
            && x1.is_finite()
            && y1.is_finite()
            && r1.is_finite())
            || r0 < 0.0
            || r1 < 0.0
        {
            return Err(CanvasError::InvalidArgument);
        }
        Ok(Self {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
            stops: Vec::new(),
        })
    }

    /// Add a color stop at `offset` in `0.0..=1.0`.
    pub fn add_color_stop(&mut self, offset: f32, color: Srgba) -> Result<(), CanvasError> {
        validate_stop_offset(offset)?;
        self.stops.push(GradientStop { offset, color });
        Ok(())
    }
}

/// A conic sweep gradient (`CanvasGradient` from `createConicGradient`).
#[derive(Clone, Debug, PartialEq)]
pub struct ConicGradient {
    /// Starting angle in radians (0 points along +x, increasing clockwise).
    pub start_angle: f64,
    /// Center x coordinate in user space.
    pub x: f64,
    /// Center y coordinate in user space.
    pub y: f64,
    /// Color stops in insertion order.
    pub stops: Vec<GradientStop>,
}

impl ConicGradient {
    /// Construct a conic gradient, validating that all parameters are finite.
    pub fn new(start_angle: f64, x: f64, y: f64) -> Result<Self, CanvasError> {
        if !(start_angle.is_finite() && x.is_finite() && y.is_finite()) {
            return Err(CanvasError::InvalidArgument);
        }
        Ok(Self {
            start_angle,
            x,
            y,
            stops: Vec::new(),
        })
    }

    /// Add a color stop at `offset` in `0.0..=1.0`.
    pub fn add_color_stop(&mut self, offset: f32, color: Srgba) -> Result<(), CanvasError> {
        validate_stop_offset(offset)?;
        self.stops.push(GradientStop { offset, color });
        Ok(())
    }
}

/// Repetition behavior for a [`CanvasPattern`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PatternRepeat {
    /// Repeat horizontally and vertically (`"repeat"`).
    #[default]
    Repeat,
    /// Repeat horizontally only (`"repeat-x"`).
    RepeatX,
    /// Repeat vertically only (`"repeat-y"`).
    RepeatY,
    /// Do not repeat (`"no-repeat"`).
    NoRepeat,
}

impl PatternRepeat {
    /// Parse a Canvas 2D pattern repetition string (`""` maps to `Repeat`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "" | "repeat" => Some(Self::Repeat),
            "repeat-x" => Some(Self::RepeatX),
            "repeat-y" => Some(Self::RepeatY),
            "no-repeat" => Some(Self::NoRepeat),
            _ => None,
        }
    }

    /// Canonical Canvas 2D repetition string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Repeat => "repeat",
            Self::RepeatX => "repeat-x",
            Self::RepeatY => "repeat-y",
            Self::NoRepeat => "no-repeat",
        }
    }
}

/// A repeating image pattern (`CanvasPattern`).
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasPattern {
    /// Source straight-alpha RGBA image.
    pub image: Arc<Image>,
    /// Tiling mode along the x and y axes.
    pub repeat: PatternRepeat,
    /// Pattern-to-user transformation matrix (`setTransform`).
    pub transform: Affine2D,
}

impl CanvasPattern {
    /// Create a new pattern with the identity transform.
    pub fn new(image: Arc<Image>, repeat: PatternRepeat) -> Self {
        Self {
            image,
            repeat,
            transform: Affine2D::IDENTITY,
        }
    }

    /// Update the pattern transform, ignoring non-finite matrices.
    pub fn set_transform(&mut self, transform: Affine2D) {
        if transform.is_finite() {
            self.transform = transform;
        }
    }
}

/// Fill or stroke paint source for Canvas 2D.
#[derive(Clone, Debug, PartialEq)]
pub enum CanvasPaint {
    /// Solid sRGB color with straight alpha.
    Color(Srgba),
    /// Linear gradient in current user coordinate space.
    LinearGradient {
        /// Start x coordinate.
        x0: f64,
        /// Start y coordinate.
        y0: f64,
        /// End x coordinate.
        x1: f64,
        /// End y coordinate.
        y1: f64,
        /// Color stops.
        stops: Vec<GradientStop>,
    },
    /// Two-circle radial cone gradient in current user coordinate space.
    RadialGradient {
        /// Start circle center x.
        x0: f64,
        /// Start circle center y.
        y0: f64,
        /// Start circle radius.
        r0: f64,
        /// End circle center x.
        x1: f64,
        /// End circle center y.
        y1: f64,
        /// End circle radius.
        r1: f64,
        /// Color stops.
        stops: Vec<GradientStop>,
    },
    /// Conic sweep gradient in current user coordinate space.
    ConicGradient {
        /// Starting angle in radians.
        start_angle: f64,
        /// Center x coordinate.
        x: f64,
        /// Center y coordinate.
        y: f64,
        /// Color stops.
        stops: Vec<GradientStop>,
    },
    /// Image pattern in current user coordinate space.
    Pattern {
        /// Source straight-alpha RGBA image.
        image: Arc<Image>,
        /// Repetition behavior.
        repeat: PatternRepeat,
        /// Pattern-to-user transform.
        transform: Affine2D,
    },
}

impl From<Srgba> for CanvasPaint {
    fn from(color: Srgba) -> Self {
        Self::Color(color)
    }
}

impl From<LinearGradient> for CanvasPaint {
    fn from(g: LinearGradient) -> Self {
        Self::LinearGradient {
            x0: g.x0,
            y0: g.y0,
            x1: g.x1,
            y1: g.y1,
            stops: g.stops,
        }
    }
}

impl From<RadialGradient> for CanvasPaint {
    fn from(g: RadialGradient) -> Self {
        Self::RadialGradient {
            x0: g.x0,
            y0: g.y0,
            x1: g.x1,
            y1: g.y1,
            r0: g.r0,
            r1: g.r1,
            stops: g.stops,
        }
    }
}

impl From<ConicGradient> for CanvasPaint {
    fn from(g: ConicGradient) -> Self {
        Self::ConicGradient {
            start_angle: g.start_angle,
            x: g.x,
            y: g.y,
            stops: g.stops,
        }
    }
}

impl From<CanvasPattern> for CanvasPaint {
    fn from(p: CanvasPattern) -> Self {
        Self::Pattern {
            image: p.image,
            repeat: p.repeat,
            transform: p.transform,
        }
    }
}

fn validate_stop_offset(offset: f32) -> Result<(), CanvasError> {
    if !offset.is_finite() || !(0.0..=1.0).contains(&offset) {
        return Err(CanvasError::InvalidArgument);
    }
    Ok(())
}

/// Parse a CSS color string into 8-bit straight-alpha sRGB for `fillStyle`,
/// `strokeStyle`, `shadowColor` and gradient stops.
pub fn parse_css_color(input: &str) -> Option<Srgba> {
    let parser = CssParser::default();
    let parsed = parser.component_values(input).ok()?;
    let mut values = parsed.value.iter().filter(|v| !v.is_whitespace());
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let color = Color::parse(first)?;
    srgba(&color)
}

/// Precomputed sampler for evaluating a [`CanvasPaint`] at device pixel centers.
pub(crate) enum PaintSampler {
    Solid([f64; 4]),
    Linear {
        inv_ctm: Affine2D,
        x0: f64,
        y0: f64,
        dx: f64,
        dy: f64,
        inv_len_sq: f64,
        stops: Vec<GradientStop>,
    },
    Radial {
        inv_ctm: Affine2D,
        x0: f64,
        y0: f64,
        r0: f64,
        dx: f64,
        dy: f64,
        dr: f64,
        a: f64,
        stops: Vec<GradientStop>,
    },
    Conic {
        inv_ctm: Affine2D,
        start_angle: f64,
        x: f64,
        y: f64,
        stops: Vec<GradientStop>,
    },
    Pattern {
        inv_total: Affine2D,
        image: Arc<Image>,
        repeat: PatternRepeat,
        smooth: bool,
    },
    Empty,
}

impl PaintSampler {
    pub(crate) fn new(paint: &CanvasPaint, ctm: Affine2D, smooth: bool) -> Self {
        match paint {
            CanvasPaint::Color(c) => Self::Solid(srgba_to_premul(*c)),
            CanvasPaint::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
            } => {
                let Some(inv_ctm) = ctm.inverse() else {
                    return Self::Empty;
                };
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len_sq = dx * dx + dy * dy;
                if stops.is_empty() || len_sq == 0.0 || !len_sq.is_finite() {
                    return Self::Empty;
                }
                Self::Linear {
                    inv_ctm,
                    x0: *x0,
                    y0: *y0,
                    dx,
                    dy,
                    inv_len_sq: 1.0 / len_sq,
                    stops: sort_stops(stops),
                }
            }
            CanvasPaint::RadialGradient {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
                stops,
            } => {
                let Some(inv_ctm) = ctm.inverse() else {
                    return Self::Empty;
                };
                if stops.is_empty() || (x0 == x1 && y0 == y1 && r0 == r1) {
                    return Self::Empty;
                }
                let dx = x1 - x0;
                let dy = y1 - y0;
                let dr = r1 - r0;
                let a = dx * dx + dy * dy - dr * dr;
                Self::Radial {
                    inv_ctm,
                    x0: *x0,
                    y0: *y0,
                    r0: *r0,
                    dx,
                    dy,
                    dr,
                    a,
                    stops: sort_stops(stops),
                }
            }
            CanvasPaint::ConicGradient {
                start_angle,
                x,
                y,
                stops,
            } => {
                let Some(inv_ctm) = ctm.inverse() else {
                    return Self::Empty;
                };
                if stops.is_empty() {
                    return Self::Empty;
                }
                Self::Conic {
                    inv_ctm,
                    start_angle: *start_angle,
                    x: *x,
                    y: *y,
                    stops: sort_stops(stops),
                }
            }
            CanvasPaint::Pattern {
                image,
                repeat,
                transform,
            } => {
                let total = ctm.then(*transform);
                let Some(inv_total) = total.inverse() else {
                    return Self::Empty;
                };
                Self::Pattern {
                    inv_total,
                    image: Arc::clone(image),
                    repeat: *repeat,
                    smooth,
                }
            }
        }
    }

    /// Evaluate the paint at device-space coordinate `(px, py)` (typically pixel center
    /// `(x + 0.5, y + 0.5)`), returning premultiplied RGBA channels in `0.0..=1.0`.
    pub(crate) fn sample(&self, px: f64, py: f64) -> [f64; 4] {
        match self {
            Self::Solid(c) => *c,
            Self::Empty => [0.0; 4],
            Self::Linear {
                inv_ctm,
                x0,
                y0,
                dx,
                dy,
                inv_len_sq,
                stops,
            } => {
                let (ux, uy) = inv_ctm.apply(px, py);
                let t = ((ux - x0) * dx + (uy - y0) * dy) * inv_len_sq;
                sample_stops(stops, t)
            }
            Self::Radial {
                inv_ctm,
                x0,
                y0,
                r0,
                dx,
                dy,
                dr,
                a,
                stops,
            } => {
                let (ux, uy) = inv_ctm.apply(px, py);
                let rx = ux - x0;
                let ry = uy - y0;
                let b = rx * dx + ry * dy + r0 * dr;
                let c = rx * rx + ry * ry - r0 * r0;
                let w = if a.abs() < 1e-12 {
                    if b.abs() < 1e-12 {
                        return [0.0; 4];
                    }
                    let root = c / (2.0 * b);
                    if r0 + root * dr >= 0.0 {
                        root
                    } else {
                        return [0.0; 4];
                    }
                } else {
                    let disc = b * b - a * c;
                    if disc < 0.0 {
                        return [0.0; 4];
                    }
                    let s = disc.sqrt();
                    let w1 = (b + s) / a;
                    let w2 = (b - s) / a;
                    let (hi, lo) = if w1 >= w2 { (w1, w2) } else { (w2, w1) };
                    if r0 + hi * dr >= 0.0 {
                        hi
                    } else if r0 + lo * dr >= 0.0 {
                        lo
                    } else {
                        return [0.0; 4];
                    }
                };
                sample_stops(stops, w)
            }
            Self::Conic {
                inv_ctm,
                start_angle,
                x,
                y,
                stops,
            } => {
                let (ux, uy) = inv_ctm.apply(px, py);
                let angle = (uy - y).atan2(ux - x) - start_angle;
                let t = angle.rem_euclid(TAU) / TAU;
                sample_stops(stops, t)
            }
            Self::Pattern {
                inv_total,
                image,
                repeat,
                smooth,
            } => {
                let (u, v) = inv_total.apply(px, py);
                sample_pattern(image, u, v, *repeat, *smooth)
            }
        }
    }
}

fn srgba_to_premul(c: Srgba) -> [f64; 4] {
    let a = f64::from(c.a) / 255.0;
    [
        (f64::from(c.r) / 255.0) * a,
        (f64::from(c.g) / 255.0) * a,
        (f64::from(c.b) / 255.0) * a,
        a,
    ]
}

fn sort_stops(stops: &[GradientStop]) -> Vec<GradientStop> {
    let mut out: Vec<GradientStop> = stops
        .iter()
        .copied()
        .filter(|s| s.offset.is_finite())
        .collect();
    // Stable sort preserves insertion order for duplicate offsets (hard stops).
    out.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    out
}

/// Interpolate sorted gradient stops in straight RGBA space per HTML Canvas 2D,
/// returning premultiplied channels in `0.0..=1.0`.
fn sample_stops(stops: &[GradientStop], t: f64) -> [f64; 4] {
    if stops.is_empty() || !t.is_finite() {
        return [0.0; 4];
    }
    let t = t.clamp(0.0, 1.0);
    let first = stops[0];
    if t <= f64::from(first.offset) {
        return srgba_to_premul(first.color);
    }
    let last = stops[stops.len() - 1];
    if t >= f64::from(last.offset) {
        return srgba_to_premul(last.color);
    }
    // Find the rightmost stop with offset <= t, and the next stop.
    let mut idx = 0;
    for (i, s) in stops.iter().enumerate() {
        if f64::from(s.offset) <= t {
            idx = i;
        } else {
            break;
        }
    }
    let s0 = stops[idx];
    let s1 = stops[(idx + 1).min(stops.len() - 1)];
    let o0 = f64::from(s0.offset);
    let o1 = f64::from(s1.offset);
    let span = o1 - o0;
    if span <= 0.0 {
        return srgba_to_premul(s0.color);
    }
    let f = ((t - o0) / span).clamp(0.0, 1.0);
    let r = (f64::from(s0.color.r) + (f64::from(s1.color.r) - f64::from(s0.color.r)) * f) / 255.0;
    let g = (f64::from(s0.color.g) + (f64::from(s1.color.g) - f64::from(s0.color.g)) * f) / 255.0;
    let b = (f64::from(s0.color.b) + (f64::from(s1.color.b) - f64::from(s0.color.b)) * f) / 255.0;
    let a = (f64::from(s0.color.a) + (f64::from(s1.color.a) - f64::from(s0.color.a)) * f) / 255.0;
    [r * a, g * a, b * a, a]
}

fn sample_pattern(image: &Image, u: f64, v: f64, repeat: PatternRepeat, smooth: bool) -> [f64; 4] {
    let w = image.width() as usize;
    let h = image.height() as usize;
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let wf = w as f64;
    let hf = h as f64;
    let wrap_x = matches!(repeat, PatternRepeat::Repeat | PatternRepeat::RepeatX);
    let wrap_y = matches!(repeat, PatternRepeat::Repeat | PatternRepeat::RepeatY);
    if !wrap_x && (u < 0.0 || u >= wf) {
        return [0.0; 4];
    }
    if !wrap_y && (v < 0.0 || v >= hf) {
        return [0.0; 4];
    }
    let u = if wrap_x { u.rem_euclid(wf) } else { u };
    let v = if wrap_y { v.rem_euclid(hf) } else { v };
    let pixels = image.pixels();
    let texel = |ix: usize, iy: usize| {
        let i = (iy * w + ix) * 4;
        let a = f64::from(pixels[i + 3]) / 255.0;
        [
            (f64::from(pixels[i]) / 255.0) * a,
            (f64::from(pixels[i + 1]) / 255.0) * a,
            (f64::from(pixels[i + 2]) / 255.0) * a,
            a,
        ]
    };
    if !smooth {
        let ix = (u.floor() as isize).clamp(0, (w - 1) as isize) as usize;
        let iy = (v.floor() as isize).clamp(0, (h - 1) as isize) as usize;
        return texel(ix, iy);
    }
    let sx = u - 0.5;
    let sy = v - 0.5;
    let ix0 = sx.floor() as isize;
    let iy0 = sy.floor() as isize;
    let fx = sx - ix0 as f64;
    let fy = sy - iy0 as f64;
    let resolve = |i: isize, n: usize, wrap: bool| -> usize {
        if wrap {
            i.rem_euclid(n as isize) as usize
        } else {
            i.clamp(0, (n - 1) as isize) as usize
        }
    };
    let x0 = resolve(ix0, w, wrap_x);
    let x1 = resolve(ix0 + 1, w, wrap_x);
    let y0 = resolve(iy0, h, wrap_y);
    let y1 = resolve(iy0 + 1, h, wrap_y);
    let p00 = texel(x0, y0);
    let p10 = texel(x1, y0);
    let p01 = texel(x0, y1);
    let p11 = texel(x1, y1);
    let mut out = [0.0; 4];
    for c in 0..4 {
        let top = p00[c] + (p10[c] - p00[c]) * fx;
        let bot = p01[c] + (p11[c] - p01[c]) * fx;
        out[c] = top + (bot - top) * fy;
    }
    out
}
