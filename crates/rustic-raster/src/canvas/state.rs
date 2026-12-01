//! Drawing state, 2D affine transforms, font settings and stroke/text enums
//! for the HTML Canvas 2D rasterizer.

use std::f64::consts::PI;
use std::sync::Arc;

use rustic_paint::Srgba;

use super::composite::CompositeOp;
use super::paint::CanvasPaint;

/// Deterministic `(sin, cos)` for an angle in radians, using exact quadrant
/// reduction and Horner-form Taylor series in plain `f64` arithmetic so
/// output pixels match across platforms.
pub(crate) fn sin_cos_rad(radians: f64) -> (f64, f64) {
    if !radians.is_finite() {
        return (0.0, 1.0);
    }
    let tau = 2.0 * PI;
    let mut r = radians % tau;
    if r < 0.0 {
        r += tau;
    }
    let half_pi = PI * 0.5;
    let quadrant = (r / half_pi).floor();
    let mut a = r - quadrant * half_pi;
    let quarter_pi = PI * 0.25;
    let swap = a > quarter_pi;
    if swap {
        a = half_pi - a;
    }
    let x2 = a * a;
    let sin = a
        * (1.0
            + x2 * (-1.0 / 6.0
                + x2 * (1.0 / 120.0
                    + x2 * (-1.0 / 5040.0
                        + x2 * (1.0 / 362_880.0
                            + x2 * (-1.0 / 39_916_800.0
                                + x2 * (1.0 / 6_227_020_800.0
                                    + x2 * (-1.0 / 1_307_674_368_000.0
                                        + x2 / 355_687_428_096_000.0))))))));
    let cos = 1.0
        + x2 * (-0.5
            + x2 * (1.0 / 24.0
                + x2 * (-1.0 / 720.0
                    + x2 * (1.0 / 40_320.0
                        + x2 * (-1.0 / 3_628_800.0
                            + x2 * (1.0 / 479_001_600.0
                                + x2 * (-1.0 / 87_178_291_200.0 + x2 / 20_922_789_888_000.0)))))));
    let (s, c) = if swap { (cos, sin) } else { (sin, cos) };
    match (quadrant as i32) & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// A 2D affine transformation matrix in Canvas 2D / DOMMatrix2D column order:
/// `(x, y)` maps to `(a*x + c*y + e, b*x + d*y + f)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine2D {
    /// Horizontal scaling (`m11`).
    pub a: f64,
    /// Vertical skewing (`m12`).
    pub b: f64,
    /// Horizontal skewing (`m21`).
    pub c: f64,
    /// Vertical scaling (`m22`).
    pub d: f64,
    /// Horizontal translation (`m41`).
    pub e: f64,
    /// Vertical translation (`m42`).
    pub f: f64,
}

impl Default for Affine2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2D {
    /// The identity transformation.
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// Construct a matrix from its six Canvas 2D components.
    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self { a, b, c, d, e, f }
    }

    /// Construct a translation matrix.
    pub const fn translate(x: f64, y: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: x,
            f: y,
        }
    }

    /// Construct a scaling matrix.
    pub const fn scale(x: f64, y: f64) -> Self {
        Self {
            a: x,
            b: 0.0,
            c: 0.0,
            d: y,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Construct a clockwise rotation matrix in Canvas y-down coordinates
    /// from an angle in radians.
    pub fn rotate(radians: f64) -> Self {
        let (s, c) = sin_cos_rad(radians);
        Self {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Whether every component is finite.
    pub fn is_finite(&self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.e.is_finite()
            && self.f.is_finite()
    }

    /// Whether this matrix is exactly the identity.
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    /// Determinant `a*d - b*c`.
    pub fn determinant(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// Invert this matrix, or return `None` when singular or non-finite.
    pub fn inverse(&self) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }
        let det = self.determinant();
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let inv = Self {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        };
        inv.is_finite().then_some(inv)
    }

    /// Whether this matrix has a finite inverse.
    pub fn is_invertible(&self) -> bool {
        self.inverse().is_some()
    }

    /// Apply this transform to `(x, y)`.
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// Matrix product `self * other`: applies `other` first, then `self`.
    /// This matches Canvas 2D `ctx.transform(...)` post-multiplication.
    pub fn then(&self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    /// Upper bound on how much a unit vector stretches under this transform,
    /// used to pick curve flattening resolution in device pixels.
    pub fn max_scale(&self) -> f64 {
        let sx = (self.a * self.a + self.b * self.b).sqrt();
        let sy = (self.c * self.c + self.d * self.d).sqrt();
        let m = sx.max(sy);
        if m.is_finite() && m > 0.0 {
            m.clamp(1e-3, 1e6)
        } else {
            1.0
        }
    }
}

/// Polygon fill winding rule.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FillRule {
    /// Non-zero winding rule (`"nonzero"`).
    #[default]
    NonZero,
    /// Even-odd parity rule (`"evenodd"`).
    EvenOdd,
}

impl FillRule {
    /// Parse a Canvas 2D fill rule name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "nonzero" => Some(Self::NonZero),
            "evenodd" => Some(Self::EvenOdd),
            _ => None,
        }
    }

    /// Canonical Canvas 2D fill rule string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NonZero => "nonzero",
            Self::EvenOdd => "evenodd",
        }
    }
}

/// Stroke line end cap style (`CanvasLineCap`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineCap {
    /// Flat edge ending at the endpoint (`"butt"`).
    #[default]
    Butt,
    /// Semicircle extending past the endpoint by half the line width (`"round"`).
    Round,
    /// Square extending past the endpoint by half the line width (`"square"`).
    Square,
}

impl LineCap {
    /// Parse a Canvas 2D `lineCap` value.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "butt" => Some(Self::Butt),
            "round" => Some(Self::Round),
            "square" => Some(Self::Square),
            _ => None,
        }
    }

    /// Canonical Canvas 2D `lineCap` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Butt => "butt",
            Self::Round => "round",
            Self::Square => "square",
        }
    }
}

/// Stroke corner join style (`CanvasLineJoin`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineJoin {
    /// Sharp corner clipped to bevel when exceeding `miterLimit` (`"miter"`).
    #[default]
    Miter,
    /// Circular arc connecting the two outer stroke edges (`"round"`).
    Round,
    /// Flat triangle connecting the two outer stroke edges (`"bevel"`).
    Bevel,
}

impl LineJoin {
    /// Parse a Canvas 2D `lineJoin` value.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "miter" => Some(Self::Miter),
            "round" => Some(Self::Round),
            "bevel" => Some(Self::Bevel),
            _ => None,
        }
    }

    /// Canonical Canvas 2D `lineJoin` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Miter => "miter",
            Self::Round => "round",
            Self::Bevel => "bevel",
        }
    }
}

/// Parameters controlling stroke expansion and `isPointInStroke`.
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    /// Line thickness in user-space pixels.
    pub line_width: f64,
    /// Endpoint cap style.
    pub line_cap: LineCap,
    /// Corner join style.
    pub line_join: LineJoin,
    /// Maximum ratio of miter length to half line width.
    pub miter_limit: f64,
    /// Alternating on/off dash lengths (even length or empty).
    pub line_dash: Vec<f64>,
    /// Starting offset into `line_dash`.
    pub line_dash_offset: f64,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
        }
    }
}

/// Horizontal text alignment (`CanvasTextAlign`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextAlign {
    /// Aligned to the inline start edge (`"start"`).
    #[default]
    Start,
    /// Aligned to the inline end edge (`"end"`).
    End,
    /// Left-aligned (`"left"`).
    Left,
    /// Right-aligned (`"right"`).
    Right,
    /// Centered (`"center"`).
    Center,
}

impl TextAlign {
    /// Parse a Canvas 2D `textAlign` value.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "start" => Some(Self::Start),
            "end" => Some(Self::End),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "center" => Some(Self::Center),
            _ => None,
        }
    }

    /// Canonical Canvas 2D `textAlign` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
            Self::Left => "left",
            Self::Right => "right",
            Self::Center => "center",
        }
    }
}

/// Vertical text baseline (`CanvasTextBaseline`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextBaseline {
    /// Top of the em square (`"top"`).
    Top,
    /// Hanging baseline (`"hanging"`).
    Hanging,
    /// Middle of the em square (`"middle"`).
    Middle,
    /// Alphabetic baseline (`"alphabetic"`).
    #[default]
    Alphabetic,
    /// Ideographic baseline (`"ideographic"`).
    Ideographic,
    /// Bottom of the bounding box (`"bottom"`).
    Bottom,
}

impl TextBaseline {
    /// Parse a Canvas 2D `textBaseline` value.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "top" => Some(Self::Top),
            "hanging" => Some(Self::Hanging),
            "middle" => Some(Self::Middle),
            "alphabetic" => Some(Self::Alphabetic),
            "ideographic" => Some(Self::Ideographic),
            "bottom" => Some(Self::Bottom),
            _ => None,
        }
    }

    /// Canonical Canvas 2D `textBaseline` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Hanging => "hanging",
            Self::Middle => "middle",
            Self::Alphabetic => "alphabetic",
            Self::Ideographic => "ideographic",
            Self::Bottom => "bottom",
        }
    }
}

/// Text base direction (`CanvasDirection`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextDirection {
    /// Left-to-right (`"ltr"`).
    Ltr,
    /// Right-to-left (`"rtl"`).
    Rtl,
    /// Inherit from document/element (`"inherit"`, defaults to LTR).
    #[default]
    Inherit,
}

impl TextDirection {
    /// Parse a Canvas 2D `direction` value.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ltr" => Some(Self::Ltr),
            "rtl" => Some(Self::Rtl),
            "inherit" => Some(Self::Inherit),
            _ => None,
        }
    }

    /// Canonical Canvas 2D `direction` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
            Self::Inherit => "inherit",
        }
    }
}

/// Image smoothing filter quality (`ImageSmoothingQuality`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SmoothingQuality {
    /// Low quality (`"low"`).
    #[default]
    Low,
    /// Medium quality (`"medium"`).
    Medium,
    /// High quality (`"high"`).
    High,
}

impl SmoothingQuality {
    /// Parse a Canvas 2D `imageSmoothingQuality` value.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// Canonical Canvas 2D `imageSmoothingQuality` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Parsed CSS font specification for Canvas 2D text operations.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasFont {
    /// Font size in CSS pixels.
    pub size_px: f64,
    /// CSS font weight in `1.0..=1000.0` (400 = normal, 700 = bold).
    pub weight: f64,
    /// Whether `font-style: italic` is active.
    pub italic: bool,
    /// Whether `font-style: oblique` is active.
    pub oblique: bool,
    /// Whether `font-variant: small-caps` is active.
    pub small_caps: bool,
    /// CSS font stretch percentage (`100.0` = normal).
    pub stretch: f64,
    /// Ordered family list (named families or lowercase generic keywords).
    pub families: Vec<String>,
    /// Serialized CSS font shorthand string.
    pub serialized: String,
}

impl Default for CanvasFont {
    fn default() -> Self {
        Self {
            size_px: 10.0,
            weight: 400.0,
            italic: false,
            oblique: false,
            small_caps: false,
            stretch: 100.0,
            families: vec!["sans-serif".to_owned()],
            serialized: "10px sans-serif".to_owned(),
        }
    }
}

/// Opaque black (`rgba(0, 0, 0, 1)`), the default fill and stroke color.
pub(crate) const OPAQUE_BLACK: Srgba = Srgba {
    r: 0,
    g: 0,
    b: 0,
    a: 255,
};

/// Transparent black (`rgba(0, 0, 0, 0)`), the default shadow color.
pub(crate) const TRANSPARENT_BLACK: Srgba = Srgba {
    r: 0,
    g: 0,
    b: 0,
    a: 0,
};

/// The saveable drawing state of a [`super::Canvas2d`] context.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawState {
    /// Current transformation matrix (user space to canvas device pixels).
    pub transform: Affine2D,
    /// Current fill paint (`fillStyle`).
    pub fill_style: CanvasPaint,
    /// Current stroke paint (`strokeStyle`).
    pub stroke_style: CanvasPaint,
    /// Global alpha multiplier in `0.0..=1.0`.
    pub global_alpha: f32,
    /// Compositing / blending mode (`globalCompositeOperation`).
    pub composite_op: CompositeOp,
    /// Stroke line width in user-space pixels.
    pub line_width: f64,
    /// Stroke line cap style.
    pub line_cap: LineCap,
    /// Stroke line join style.
    pub line_join: LineJoin,
    /// Maximum miter ratio before bevel fallback.
    pub miter_limit: f64,
    /// Stroke dash pattern (always even length or empty when set via [`Self::set_line_dash`]).
    pub line_dash: Vec<f64>,
    /// Starting phase offset into `line_dash`.
    pub line_dash_offset: f64,
    /// Horizontal shadow offset in canvas pixels.
    pub shadow_offset_x: f64,
    /// Vertical shadow offset in canvas pixels.
    pub shadow_offset_y: f64,
    /// Shadow blur radius in canvas pixels (`>= 0`).
    pub shadow_blur: f64,
    /// Shadow color (`shadowColor`).
    pub shadow_color: Srgba,
    /// Current text font.
    pub font: CanvasFont,
    /// Horizontal text alignment.
    pub text_align: TextAlign,
    /// Vertical text baseline.
    pub text_baseline: TextBaseline,
    /// Text base direction.
    pub direction: TextDirection,
    /// Additional horizontal spacing between characters in CSS pixels (`letterSpacing`).
    pub letter_spacing: f64,
    /// Whether image drawing uses smoothing (bilinear vs nearest).
    pub image_smoothing_enabled: bool,
    /// Requested image smoothing quality.
    pub image_smoothing_quality: SmoothingQuality,
    /// Active antialiased clip mask (`width * height` coverage bytes in `0..=255`),
    /// shared via `Arc` across `save()`/`restore()` snapshots.
    pub clip_mask: Option<Arc<Vec<u8>>>,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            transform: Affine2D::IDENTITY,
            fill_style: CanvasPaint::Color(OPAQUE_BLACK),
            stroke_style: CanvasPaint::Color(OPAQUE_BLACK),
            global_alpha: 1.0,
            composite_op: CompositeOp::SourceOver,
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            shadow_blur: 0.0,
            shadow_color: TRANSPARENT_BLACK,
            font: CanvasFont::default(),
            text_align: TextAlign::Start,
            text_baseline: TextBaseline::Alphabetic,
            direction: TextDirection::Inherit,
            letter_spacing: 0.0,
            image_smoothing_enabled: true,
            image_smoothing_quality: SmoothingQuality::Low,
            clip_mask: None,
        }
    }
}

impl DrawState {
    /// Post-multiply the current transform by a translation `(x, y)`.
    /// Non-finite arguments are ignored per the HTML Canvas 2D specification.
    pub fn translate(&mut self, x: f64, y: f64) {
        if x.is_finite() && y.is_finite() {
            self.transform = self.transform.then(Affine2D::translate(x, y));
        }
    }

    /// Post-multiply the current transform by a scale `(x, y)`.
    /// Non-finite arguments are ignored.
    pub fn scale(&mut self, x: f64, y: f64) {
        if x.is_finite() && y.is_finite() {
            self.transform = self.transform.then(Affine2D::scale(x, y));
        }
    }

    /// Post-multiply the current transform by a clockwise rotation in radians.
    /// Non-finite arguments are ignored.
    pub fn rotate(&mut self, radians: f64) {
        if radians.is_finite() {
            self.transform = self.transform.then(Affine2D::rotate(radians));
        }
    }

    /// Post-multiply the current transform by `(a, b, c, d, e, f)`.
    /// Non-finite arguments are ignored.
    pub fn transform(&mut self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        let m = Affine2D::new(a, b, c, d, e, f);
        if m.is_finite() {
            self.transform = self.transform.then(m);
        }
    }

    /// Replace the current transform with `(a, b, c, d, e, f)`.
    /// Non-finite arguments are ignored.
    pub fn set_transform(&mut self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        let m = Affine2D::new(a, b, c, d, e, f);
        if m.is_finite() {
            self.transform = m;
        }
    }

    /// Reset the current transform to the identity matrix.
    pub fn reset_transform(&mut self) {
        self.transform = Affine2D::IDENTITY;
    }

    /// Return a copy of the current transformation matrix.
    pub fn get_transform(&self) -> Affine2D {
        self.transform
    }

    /// Set `globalAlpha`, ignoring values outside `[0.0, 1.0]` or non-finite.
    pub fn set_global_alpha(&mut self, alpha: f32) {
        if alpha.is_finite() && (0.0..=1.0).contains(&alpha) {
            self.global_alpha = alpha;
        }
    }

    /// Set `lineWidth`, ignoring zero, negative, or non-finite values.
    pub fn set_line_width(&mut self, width: f64) {
        if width.is_finite() && width > 0.0 {
            self.line_width = width;
        }
    }

    /// Set `miterLimit`, ignoring zero, negative, or non-finite values.
    pub fn set_miter_limit(&mut self, limit: f64) {
        if limit.is_finite() && limit > 0.0 {
            self.miter_limit = limit;
        }
    }

    /// Set `lineDash`, ignoring the call if any segment is negative or non-finite.
    /// Odd-length patterns are duplicated per the HTML Canvas 2D specification.
    pub fn set_line_dash(&mut self, segments: &[f64]) {
        if segments.iter().any(|&v| !v.is_finite() || v < 0.0) {
            return;
        }
        let mut dash = segments.to_vec();
        if dash.len() % 2 == 1 {
            dash.extend_from_within(..);
        }
        self.line_dash = dash;
    }

    /// Return the current dash pattern.
    pub fn get_line_dash(&self) -> &[f64] {
        &self.line_dash
    }

    /// Set `lineDashOffset`, ignoring non-finite values.
    pub fn set_line_dash_offset(&mut self, offset: f64) {
        if offset.is_finite() {
            self.line_dash_offset = offset;
        }
    }

    /// Set `shadowOffsetX`, ignoring non-finite values.
    pub fn set_shadow_offset_x(&mut self, offset: f64) {
        if offset.is_finite() {
            self.shadow_offset_x = offset;
        }
    }

    /// Set `shadowOffsetY`, ignoring non-finite values.
    pub fn set_shadow_offset_y(&mut self, offset: f64) {
        if offset.is_finite() {
            self.shadow_offset_y = offset;
        }
    }

    /// Set `shadowBlur`, ignoring negative or non-finite values.
    pub fn set_shadow_blur(&mut self, blur: f64) {
        if blur.is_finite() && blur >= 0.0 {
            self.shadow_blur = blur;
        }
    }

    /// Set `letterSpacing` in CSS pixels, ignoring non-finite values.
    pub fn set_letter_spacing(&mut self, spacing_px: f64) {
        if spacing_px.is_finite() {
            self.letter_spacing = spacing_px;
        }
    }

    /// Whether the shadow pass is active for drawing operations.
    pub fn has_shadow(&self) -> bool {
        self.shadow_color.a > 0
            && (self.shadow_blur > 0.0
                || self.shadow_offset_x != 0.0
                || self.shadow_offset_y != 0.0)
    }

    /// Snapshot the current stroke parameters as a [`StrokeStyle`].
    pub fn stroke_params(&self) -> StrokeStyle {
        StrokeStyle {
            line_width: self.line_width,
            line_cap: self.line_cap,
            line_join: self.line_join,
            miter_limit: self.miter_limit,
            line_dash: self.line_dash.clone(),
            line_dash_offset: self.line_dash_offset,
        }
    }
}
