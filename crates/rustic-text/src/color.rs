//! Color glyphs (OpenType `COLR` v0 and v1 with `CPAL` palettes): a color
//! glyph's paint graph flattened into bounded drawing operations in font
//! units, for the painter to map onto the display list.
//!
//! skrifa walks the paint graph (cycle and depth checks included); this
//! adapter resolves palette entries, keeps the transform stack and turns
//! clip glyphs into outlines at the face's instance.

use skrifa::color::{Brush, ColorPainter, ColorStop, CompositeMode, Extend, Transform};
use skrifa::raw::types::BoundingBox;
use skrifa::{FontRef, GlyphId as SkrifaGlyph, MetadataProvider};

use crate::error::FontError;
use crate::face::{Face, GlyphId};
use crate::glyf::{Outline, OutlinePoint};
use crate::variation::Coords;

/// A straight-alpha sRGB color: red, green, blue, alpha.
pub type Rgba = [u8; 4];

/// One `CPAL` palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorPalette {
    /// The palette's entries.
    pub colors: Vec<Rgba>,
    /// Flagged usable with light backgrounds.
    pub light: bool,
    /// Flagged usable with dark backgrounds.
    pub dark: bool,
}

/// A 2D affine transform `[a, b, c, d, e, f]`: (x, y) maps to
/// (a·x + c·y + e, b·x + d·y + f).
pub type Affine = [f64; 6];

const IDENTITY: Affine = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `then(m, n)`: apply `n` first, then `m`.
pub fn compose(m: &Affine, n: &Affine) -> Affine {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

/// Apply `m` to a point.
pub fn apply(m: &Affine, (x, y): (f64, f64)) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// How a color line continues outside 0–1.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorExtend {
    /// The end colors continue.
    Pad,
    /// The line repeats.
    Repeat,
    /// The line repeats, reversed every other time.
    Reflect,
}

/// One gradient stop, its color resolved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorStopValue {
    /// Position on the color line.
    pub offset: f64,
    /// The color, alpha multiplied in.
    pub color: Rgba,
}

/// What a fill paints, in the coordinates of its transform.
#[derive(Clone, Debug, PartialEq)]
pub enum ColorBrush {
    /// One color.
    Solid(Rgba),
    /// A linear gradient from `p0` (offset 0) to `p1` (offset 1).
    Linear {
        /// Start point.
        p0: (f64, f64),
        /// End point.
        p1: (f64, f64),
        /// The color line.
        stops: Vec<ColorStopValue>,
        /// Outside 0–1.
        extend: ColorExtend,
    },
    /// A two-circle radial gradient.
    Radial {
        /// Start circle center.
        c0: (f64, f64),
        /// Start radius.
        r0: f64,
        /// End circle center.
        c1: (f64, f64),
        /// End radius.
        r1: f64,
        /// The color line.
        stops: Vec<ColorStopValue>,
        /// Outside 0–1.
        extend: ColorExtend,
    },
    /// A sweep gradient around `center`; angles in degrees, clockwise in
    /// font space (y up), offset 0 at `start` and 1 at `end`.
    Sweep {
        /// The center.
        center: (f64, f64),
        /// Angle of offset 0.
        start: f64,
        /// Angle of offset 1.
        end: f64,
        /// The color line.
        stops: Vec<ColorStopValue>,
        /// Outside 0–1.
        extend: ColorExtend,
    },
}

impl ColorBrush {
    /// The color at `t` on this brush's color line (premultiplied sRGB
    /// interpolation, as COLRv1 specifies), with `extend` applied.
    pub fn color_at(stops: &[ColorStopValue], extend: ColorExtend, t: f64) -> Rgba {
        let t = match extend {
            ColorExtend::Pad => t,
            ColorExtend::Repeat => t - t.floor(),
            ColorExtend::Reflect => {
                let m = t.rem_euclid(2.0);
                if m > 1.0 { 2.0 - m } else { m }
            }
        };
        let Some(first) = stops.first() else {
            return [0, 0, 0, 0];
        };
        if t <= first.offset {
            return first.color;
        }
        for pair in stops.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if t <= b.offset {
                let f = if b.offset > a.offset {
                    (t - a.offset) / (b.offset - a.offset)
                } else {
                    1.0
                };
                return mix(a.color, b.color, f);
            }
        }
        stops.last().map_or(first.color, |s| s.color)
    }
}

/// Premultiplied interpolation of two straight-alpha colors.
fn mix(a: Rgba, b: Rgba, f: f64) -> Rgba {
    let alpha = |c: Rgba| f64::from(c[3]) / 255.0;
    let (aa, ba) = (alpha(a), alpha(b));
    let out_a = aa + (ba - aa) * f;
    if out_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    let channel = |i: usize| {
        let pa = f64::from(a[i]) * aa;
        let pb = f64::from(b[i]) * ba;
        ((pa + (pb - pa) * f) / out_a).round().clamp(0.0, 255.0) as u8
    };
    [
        channel(0),
        channel(1),
        channel(2),
        (out_a * 255.0).round() as u8,
    ]
}

/// How a layer merges with what is under it (`COLR` composite modes).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorComposite {
    /// Source over (the default for layers).
    SourceOver,
    /// A separable or non-separable blend mode, by its CSS name.
    Blend(&'static str),
    /// A Porter-Duff operator other than source-over, by its name; painted
    /// as source-over (TD-252).
    PorterDuff(&'static str),
}

fn composite(mode: CompositeMode) -> ColorComposite {
    use ColorComposite::{Blend, PorterDuff, SourceOver};
    match mode {
        CompositeMode::SrcOver => SourceOver,
        CompositeMode::Screen => Blend("screen"),
        CompositeMode::Overlay => Blend("overlay"),
        CompositeMode::Darken => Blend("darken"),
        CompositeMode::Lighten => Blend("lighten"),
        CompositeMode::ColorDodge => Blend("color-dodge"),
        CompositeMode::ColorBurn => Blend("color-burn"),
        CompositeMode::HardLight => Blend("hard-light"),
        CompositeMode::SoftLight => Blend("soft-light"),
        CompositeMode::Difference => Blend("difference"),
        CompositeMode::Exclusion => Blend("exclusion"),
        CompositeMode::Multiply => Blend("multiply"),
        CompositeMode::HslHue => Blend("hue"),
        CompositeMode::HslSaturation => Blend("saturation"),
        CompositeMode::HslColor => Blend("color"),
        CompositeMode::HslLuminosity => Blend("luminosity"),
        CompositeMode::Clear => PorterDuff("clear"),
        CompositeMode::Src => PorterDuff("src"),
        CompositeMode::Dest => PorterDuff("dest"),
        CompositeMode::DestOver => PorterDuff("dest-over"),
        CompositeMode::SrcIn => PorterDuff("src-in"),
        CompositeMode::DestIn => PorterDuff("dest-in"),
        CompositeMode::SrcOut => PorterDuff("src-out"),
        CompositeMode::DestOut => PorterDuff("dest-out"),
        CompositeMode::SrcAtop => PorterDuff("src-atop"),
        CompositeMode::DestAtop => PorterDuff("dest-atop"),
        CompositeMode::Xor => PorterDuff("xor"),
        CompositeMode::Plus => PorterDuff("plus"),
        _ => SourceOver,
    }
}

/// One drawing operation of a color glyph, in font units (y up).
#[derive(Clone, Debug, PartialEq)]
pub enum ColorOp {
    /// Until the matching [`ColorOp::PopClip`], paint only inside this
    /// outline (nonzero), already transformed.
    PushClip(Outline),
    /// End the innermost clip.
    PopClip,
    /// Fill the current clip with `brush`, whose geometry `transform` maps
    /// into font units.
    Fill {
        /// What to paint.
        brush: ColorBrush,
        /// Brush space to font units.
        transform: Affine,
    },
    /// Until the matching [`ColorOp::PopLayer`], paint into a layer merged
    /// down with this mode.
    PushLayer(ColorComposite),
    /// End the innermost layer.
    PopLayer,
}

/// Bounds on one color glyph.
const MAX_OPS: usize = 4096;
const MAX_POINTS: usize = 262_144;

struct Painter<'a> {
    face: &'a Face,
    coords: &'a Coords,
    palette: &'a [Rgba],
    foreground: Rgba,
    transforms: Vec<Affine>,
    ops: Vec<ColorOp>,
    points: usize,
    failed: Option<FontError>,
}

impl Painter<'_> {
    fn current(&self) -> Affine {
        self.transforms.last().copied().unwrap_or(IDENTITY)
    }

    fn push(&mut self, op: ColorOp) {
        if self.failed.is_some() {
            return;
        }
        if self.ops.len() >= MAX_OPS {
            self.failed = Some(FontError::LimitExceeded("color glyph operations"));
            return;
        }
        self.ops.push(op);
    }

    fn color(&self, index: u16, alpha: f32) -> Rgba {
        let mut c = if index == 0xFFFF {
            self.foreground
        } else {
            self.palette
                .get(usize::from(index))
                .copied()
                .unwrap_or(self.foreground)
        };
        let a = f64::from(c[3]) * f64::from(alpha.clamp(0.0, 1.0));
        c[3] = a.round() as u8;
        c
    }

    fn stops(&self, stops: &[ColorStop]) -> Vec<ColorStopValue> {
        stops
            .iter()
            .take(256)
            .filter(|s| s.offset.is_finite())
            .map(|s| ColorStopValue {
                offset: f64::from(s.offset),
                color: self.color(s.palette_index, s.alpha),
            })
            .collect()
    }

    fn outline(&mut self, glyph: SkrifaGlyph) -> Option<Outline> {
        let id = u16::try_from(glyph.to_u32()).ok()?;
        let outline = match self.face.outline_at(GlyphId(id), self.coords) {
            Ok(o) => o,
            Err(e) => {
                self.failed = Some(e);
                return None;
            }
        };
        let m = self.current();
        Some(self.transformed(outline, &m))
    }

    fn transformed(&mut self, mut outline: Outline, m: &Affine) -> Outline {
        for contour in &mut outline.contours {
            self.points += contour.len();
            for p in contour.iter_mut() {
                let (x, y) = apply(m, (p.x, p.y));
                p.x = x;
                p.y = y;
            }
        }
        if self.points > MAX_POINTS {
            self.failed = Some(FontError::LimitExceeded("color glyph points"));
        }
        outline
    }

    fn brush(&self, brush: Brush<'_>) -> ColorBrush {
        let extend = |e: Extend| match e {
            Extend::Repeat => ColorExtend::Repeat,
            Extend::Reflect => ColorExtend::Reflect,
            _ => ColorExtend::Pad,
        };
        let pt = |p: skrifa::raw::types::Point<f32>| (f64::from(p.x), f64::from(p.y));
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => ColorBrush::Solid(self.color(palette_index, alpha)),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend: e,
            } => ColorBrush::Linear {
                p0: pt(p0),
                p1: pt(p1),
                stops: self.stops(color_stops),
                extend: extend(e),
            },
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend: e,
            } => ColorBrush::Radial {
                c0: pt(c0),
                r0: f64::from(r0),
                c1: pt(c1),
                r1: f64::from(r1),
                stops: self.stops(color_stops),
                extend: extend(e),
            },
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend: e,
            } => ColorBrush::Sweep {
                center: pt(c0),
                start: f64::from(start_angle),
                end: f64::from(end_angle),
                stops: self.stops(color_stops),
                extend: extend(e),
            },
        }
    }
}

fn affine(t: &Transform) -> Affine {
    [
        f64::from(t.xx),
        f64::from(t.yx),
        f64::from(t.xy),
        f64::from(t.yy),
        f64::from(t.dx),
        f64::from(t.dy),
    ]
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, transform: Transform) {
        let m = compose(&self.current(), &affine(&transform));
        if m.iter().all(|v| v.is_finite()) {
            self.transforms.push(m);
        } else {
            self.transforms.push(self.current());
            self.failed = Some(FontError::LimitExceeded("non-finite color transform"));
        }
    }

    fn pop_transform(&mut self) {
        self.transforms.pop();
    }

    fn push_clip_glyph(&mut self, glyph_id: SkrifaGlyph) {
        let outline = self.outline(glyph_id).unwrap_or_default();
        self.push(ColorOp::PushClip(outline));
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox<f32>) {
        let (x0, y0) = (f64::from(clip_box.x_min), f64::from(clip_box.y_min));
        let (x1, y1) = (f64::from(clip_box.x_max), f64::from(clip_box.y_max));
        let rect = Outline {
            contours: vec![
                [(x0, y0), (x0, y1), (x1, y1), (x1, y0)]
                    .iter()
                    .map(|&(x, y)| OutlinePoint {
                        x,
                        y,
                        on_curve: true,
                    })
                    .collect(),
            ],
        };
        let m = self.current();
        let rect = self.transformed(rect, &m);
        self.push(ColorOp::PushClip(rect));
    }

    fn pop_clip(&mut self) {
        self.push(ColorOp::PopClip);
    }

    fn fill(&mut self, brush: Brush<'_>) {
        let brush = self.brush(brush);
        let transform = self.current();
        self.push(ColorOp::Fill { brush, transform });
    }

    fn fill_glyph(
        &mut self,
        glyph_id: SkrifaGlyph,
        brush_transform: Option<Transform>,
        brush: Brush<'_>,
    ) {
        self.push_clip_glyph(glyph_id);
        let brush = self.brush(brush);
        let transform = match brush_transform {
            Some(t) => compose(&self.current(), &affine(&t)),
            None => self.current(),
        };
        self.push(ColorOp::Fill { brush, transform });
        self.pop_clip();
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        self.push(ColorOp::PushLayer(composite(composite_mode)));
    }

    fn pop_layer(&mut self) {
        self.push(ColorOp::PopLayer);
    }
}

impl Face {
    /// The face's `CPAL` palettes; empty without one.
    pub fn palettes(&self) -> Vec<ColorPalette> {
        let Ok(font) = FontRef::new(self.bytes()) else {
            return Vec::new();
        };
        let palettes = font.color_palettes();
        (0..palettes.len().min(256))
            .filter_map(|i| palettes.get(i))
            .map(|p| {
                let flags = p.palette_type().map_or(0, |t| t.bits());
                ColorPalette {
                    colors: p
                        .colors()
                        .iter()
                        .map(|c| [c.red, c.green, c.blue, c.alpha])
                        .collect(),
                    light: flags & 1 != 0,
                    dark: flags & 2 != 0,
                }
            })
            .collect()
    }

    /// Whether the face has a `COLR` (v0 or v1) color glyph for `glyph`.
    pub fn has_color_glyph(&self, glyph: GlyphId) -> bool {
        FontRef::new(self.bytes()).is_ok_and(|font| {
            font.color_glyphs()
                .get(SkrifaGlyph::new(u32::from(glyph.0)))
                .is_some()
        })
    }

    /// The drawing operations of `glyph`'s color representation at the
    /// instance `coords`, with palette entries from `palette` and entry
    /// 0xFFFF (and missing entries) in `foreground`. `Ok(None)` when the
    /// glyph has no color representation.
    pub fn color_glyph(
        &self,
        glyph: GlyphId,
        coords: &Coords,
        palette: &[Rgba],
        foreground: Rgba,
    ) -> Result<Option<Vec<ColorOp>>, FontError> {
        let bad = || FontError::Invalid {
            table: crate::error::Tag(*b"COLR"),
            reason: "invalid color glyph",
        };
        let Ok(font) = FontRef::new(self.bytes()) else {
            return Ok(None);
        };
        let glyphs = font.color_glyphs();
        let Some(color) = glyphs.get(SkrifaGlyph::new(u32::from(glyph.0))) else {
            return Ok(None);
        };
        let normalized = coords.normalized();
        let mut painter = Painter {
            face: self,
            coords,
            palette,
            foreground,
            transforms: Vec::new(),
            ops: Vec::new(),
            points: 0,
            failed: None,
        };
        color
            .paint(normalized.as_slice(), &mut painter)
            .map_err(|_| bad())?;
        if let Some(e) = painter.failed {
            return Err(e);
        }
        Ok(Some(painter.ops))
    }
}
