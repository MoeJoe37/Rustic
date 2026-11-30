//! HTML Canvas 2D engine-side software renderer (`CanvasRenderingContext2D`,
//! `Path2D`, `ImageData`, `CanvasGradient`, `CanvasPattern`, `TextMetrics`,
//! `ImageBitmapData` and `DOMMatrix2D` / [`Affine2D`]).
//!
//! All rasterization, curve flattening, stroke expansion, compositing, shadow
//! blurring and text shaping execute in safe Rust under explicit memory,
//! pixel-work, path-point and state-stack budgets ([`CanvasLimits`]).

mod composite;
mod image;
mod paint;
mod path;
mod state;
mod text;

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use rustic_paint::{Image, Srgba};
use rustic_text::FontDatabase;

use crate::png::{PngError, encode_png};
use crate::raster::{RasterLimits, Surface};

pub use composite::CompositeOp;
pub use image::{
    ImageBitmapData, ImageBitmapOptions, ImageData, ImageOrientation, PremultiplyAlpha,
    ResizeQuality, premultiply_rgba_bytes, unpremultiply_rgba_bytes,
};
pub use paint::{
    CanvasPaint, CanvasPattern, ConicGradient, GradientStop, LinearGradient, PatternRepeat,
    RadialGradient, parse_css_color,
};
pub use path::{CanvasPath, CornerRadii, DEFAULT_MAX_PATH_POINTS, FlattenedSubpath, PathVerb};
pub use state::{
    Affine2D, CanvasFont, DrawState, FillRule, LineCap, LineJoin, SmoothingQuality, StrokeStyle,
    TextAlign, TextBaseline, TextDirection,
};
pub use text::{TextMetrics, default_font_database, parse_canvas_font, parse_letter_spacing};

use composite::{clear_polygons, composite_empty_unbounded, intersect_clip_mask, paint_polygons};
use image::{
    PixelSource, check_surface_budget, draw_pixel_source, get_image_data_struct,
    put_image_data_impl, unpremultiply_surface_pixels,
};
use paint::PaintSampler;
use path::point_in_polygons;
use text::{build_text_path, measure_text_impl};

/// Default maximum `save()`/`restore()` nesting depth.
pub const DEFAULT_MAX_STATE_DEPTH: usize = 1024;

/// Default maximum number of dash segments accepted by `set_line_dash`.
pub const DEFAULT_MAX_DASH_SEGMENTS: usize = 1024;

/// Resource budgets enforced across every [`Canvas2d`] allocation and drawing call.
#[derive(Clone, Copy, Debug)]
pub struct CanvasLimits {
    /// Backing surface dimensions, memory bytes, and raster pixel-work limits.
    pub raster: RasterLimits,
    /// Maximum nesting depth for [`Canvas2d::save`].
    pub max_state_depth: usize,
    /// Maximum flattened or stroke-expanded points per path operation.
    pub max_path_points: usize,
    /// Maximum dash array length accepted by [`Canvas2d::set_line_dash`].
    pub max_dash_segments: usize,
}

impl Default for CanvasLimits {
    fn default() -> Self {
        Self {
            raster: RasterLimits::default(),
            max_state_depth: DEFAULT_MAX_STATE_DEPTH,
            max_path_points: DEFAULT_MAX_PATH_POINTS,
            max_dash_segments: DEFAULT_MAX_DASH_SEGMENTS,
        }
    }
}

impl From<RasterLimits> for CanvasLimits {
    fn from(raster: RasterLimits) -> Self {
        Self {
            raster,
            ..Self::default()
        }
    }
}

/// Atomic error returned by budgeted or validated Canvas 2D operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CanvasError {
    /// Surface dimensions exceed [`CanvasLimits`] or overflow `width * height * 4`.
    SurfaceSize,
    /// Temporary coverage, clip or shadow buffer would exceed `max_bytes`.
    MemoryLimit,
    /// Pixel or blur work would exceed `max_work`.
    WorkLimit,
    /// Flattened or stroked path vertices exceeded `max_path_points`.
    PointLimit,
    /// `save()` depth exceeded `max_state_depth`.
    StateStackLimit,
    /// Out-of-range or invalid numeric/string argument (negative radius, stop offset, etc.).
    InvalidArgument,
    /// Zero dimension or mismatched RGBA byte length for image data or bitmap operations.
    InvalidImageData,
}

impl fmt::Display for CanvasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SurfaceSize => "canvas surface size exceeds budget or overflows",
            Self::MemoryLimit => "canvas temporary buffer exceeds memory budget",
            Self::WorkLimit => "canvas rasterization work limit exceeded",
            Self::PointLimit => "canvas path point budget exceeded",
            Self::StateStackLimit => "canvas save() state stack depth limit exceeded",
            Self::InvalidArgument => "invalid canvas argument",
            Self::InvalidImageData => "invalid canvas image data dimensions or buffer length",
        })
    }
}

impl Error for CanvasError {}

/// HTML Canvas 2D backing bitmap and drawing context (`CanvasRenderingContext2D`).
///
/// The backing surface stores premultiplied RGBA8 pixels when `width > 0` and
/// `height > 0`. Zero-sized canvases (`width == 0 || height == 0`) are
/// supported cleanly with no pixel allocation.
#[derive(Clone, Debug)]
pub struct Canvas2d {
    width: u32,
    height: u32,
    surface: Option<Surface>,
    limits: CanvasLimits,
    state: DrawState,
    state_stack: Vec<DrawState>,
    current_path: CanvasPath,
    fonts: Arc<FontDatabase>,
}

impl Canvas2d {
    /// Allocate a transparent `width × height` canvas using the bundled default
    /// font database and enforcing `limits`.
    ///
    /// Zero-width or zero-height canvases succeed with no backing buffer as long
    /// as both dimensions fit within `limits.raster.max_width`/`max_height`.
    pub fn new(width: u32, height: u32, limits: CanvasLimits) -> Result<Self, CanvasError> {
        Self::with_fonts(width, height, limits, default_font_database())
    }

    /// Allocate a transparent `width × height` canvas with an explicit [`FontDatabase`].
    pub fn with_fonts(
        width: u32,
        height: u32,
        limits: CanvasLimits,
        fonts: Arc<FontDatabase>,
    ) -> Result<Self, CanvasError> {
        let surface = allocate_canvas_surface(width, height, limits.raster)?;
        Ok(Self {
            width,
            height,
            surface,
            limits,
            state: DrawState::default(),
            state_stack: Vec::new(),
            current_path: CanvasPath::new(),
            fonts,
        })
    }

    /// Replace the font database used by text operations (`measure_text`,
    /// `fill_text`, `stroke_text`).
    pub fn set_fonts(&mut self, fonts: Arc<FontDatabase>) {
        self.fonts = fonts;
    }

    /// Return the active [`FontDatabase`].
    pub fn fonts(&self) -> &Arc<FontDatabase> {
        &self.fonts
    }

    /// Return the active resource limits.
    pub const fn limits(&self) -> CanvasLimits {
        self.limits
    }

    /// Canvas width in device pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Canvas height in device pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Whether the canvas has zero area (`width == 0 || height == 0`).
    pub const fn is_empty(&self) -> bool {
        self.surface.is_none()
    }

    /// Resize the canvas atomically under [`Self::limits`], resetting pixels,
    /// drawing state, state stack and current path on success (matching HTML
    /// Canvas `width`/`height` attribute assignment).
    ///
    /// If the new dimensions exceed the budget, returns `Err(CanvasError::SurfaceSize)`
    /// leaving the existing pixels, dimensions and state completely untouched.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), CanvasError> {
        let surface = allocate_canvas_surface(width, height, self.limits.raster)?;
        self.width = width;
        self.height = height;
        self.surface = surface;
        self.state = DrawState::default();
        self.state_stack.clear();
        self.current_path.clear();
        Ok(())
    }

    /// Reset the backing bitmap to transparent black and restore default drawing
    /// state, empty state stack and empty current path (`ctx.reset()`).
    pub fn reset(&mut self) {
        self.clear();
        self.state = DrawState::default();
        self.state_stack.clear();
        self.current_path.clear();
    }

    /// Clear all backing pixels to transparent black without changing drawing
    /// state or current path.
    pub fn clear(&mut self) {
        if let Some(surface) = &mut self.surface {
            surface.pixels_mut_internal().fill(0);
        }
    }

    /// Read-only access to the premultiplied backing [`Surface`], or `None` when
    /// the canvas is zero-sized.
    pub fn surface(&self) -> Option<&Surface> {
        self.surface.as_ref()
    }

    /// Raw premultiplied RGBA8 backing bytes (`&[]` for zero-sized canvases).
    pub fn premultiplied_pixels(&self) -> &[u8] {
        self.surface.as_ref().map_or(&[], Surface::premultiplied)
    }

    /// Export straight-alpha RGBA8 pixels (`width * height * 4` bytes, or empty
    /// for zero-sized canvases) for PNG/JPEG encoding (`toDataURL`/`toBlob`).
    pub fn to_straight_rgba(&self) -> Result<Vec<u8>, CanvasError> {
        match &self.surface {
            Some(surface) => unpremultiply_surface_pixels(surface, self.limits.raster),
            None => Ok(Vec::new()),
        }
    }

    /// Export the canvas bitmap as a straight-alpha [`rustic_paint::Image`] for
    /// compositing into display lists, or `Ok(None)` when zero-sized.
    pub fn to_paint_image(&self) -> Result<Option<Arc<Image>>, CanvasError> {
        let Some(surface) = &self.surface else {
            return Ok(None);
        };
        let straight = unpremultiply_surface_pixels(surface, self.limits.raster)?;
        let img = Image::new(surface.width(), surface.height(), straight)
            .ok_or(CanvasError::SurfaceSize)?;
        Ok(Some(Arc::new(img)))
    }

    /// Read a single pixel as straight-alpha sRGB, or `None` if out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> Option<Srgba> {
        self.surface.as_ref().and_then(|s| s.pixel(x, y))
    }

    /// Encode the backing surface as deterministic PNG bytes (`None` if zero-sized).
    pub fn encode_png(&self, max_bytes: usize) -> Option<Result<Vec<u8>, PngError>> {
        self.surface.as_ref().map(|s| encode_png(s, max_bytes))
    }

    // -------------------------------------------------------------------------
    // State stack
    // -------------------------------------------------------------------------

    /// Push a copy of the current drawing state onto the state stack (`save()`).
    ///
    /// Fails atomically with [`CanvasError::StateStackLimit`] without modifying
    /// the stack when `state_depth() >= limits.max_state_depth`.
    pub fn save(&mut self) -> Result<(), CanvasError> {
        if self.state_stack.len() >= self.limits.max_state_depth {
            return Err(CanvasError::StateStackLimit);
        }
        self.state_stack.push(self.state.clone());
        Ok(())
    }

    /// Pop the most recently saved drawing state (`restore()`). Does nothing
    /// if the stack is empty.
    pub fn restore(&mut self) {
        if let Some(prev) = self.state_stack.pop() {
            self.state = prev;
        }
    }

    /// Number of saved states currently on the stack.
    pub fn state_depth(&self) -> usize {
        self.state_stack.len()
    }

    /// Read-only view of the active drawing state.
    pub fn state(&self) -> &DrawState {
        &self.state
    }

    /// Mutable view of the active drawing state.
    pub fn state_mut(&mut self) -> &mut DrawState {
        &mut self.state
    }

    // -------------------------------------------------------------------------
    // 2D affine transforms
    // -------------------------------------------------------------------------

    /// Post-multiply the current transform by a translation `(x, y)`.
    pub fn translate(&mut self, x: f64, y: f64) {
        self.state.translate(x, y);
    }

    /// Post-multiply the current transform by a scale `(x, y)`.
    pub fn scale(&mut self, x: f64, y: f64) {
        self.state.scale(x, y);
    }

    /// Post-multiply the current transform by a clockwise rotation in radians.
    pub fn rotate(&mut self, radians: f64) {
        self.state.rotate(radians);
    }

    /// Post-multiply the current transform by `(a, b, c, d, e, f)`.
    pub fn transform(&mut self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        self.state.transform(a, b, c, d, e, f);
    }

    /// Replace the current transform with `(a, b, c, d, e, f)`.
    pub fn set_transform(&mut self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        self.state.set_transform(a, b, c, d, e, f);
    }

    /// Replace the current transform with `matrix`, ignoring non-finite matrices.
    pub fn set_transform_matrix(&mut self, matrix: Affine2D) {
        if matrix.is_finite() {
            self.state.transform = matrix;
        }
    }

    /// Reset the current transform to the identity matrix.
    pub fn reset_transform(&mut self) {
        self.state.reset_transform();
    }

    /// Return a copy of the current transformation matrix (`DOMMatrix2D`).
    pub fn get_transform(&self) -> Affine2D {
        self.state.get_transform()
    }

    // -------------------------------------------------------------------------
    // Styles, compositing, shadows and text state
    // -------------------------------------------------------------------------

    /// Set `fillStyle` to a solid color, gradient or pattern.
    pub fn set_fill_style(&mut self, paint: impl Into<CanvasPaint>) {
        self.state.fill_style = paint.into();
    }

    /// Parse a CSS color string and set `fillStyle`; returns `false` (leaving
    /// `fillStyle` unchanged) if the color string is invalid.
    pub fn set_fill_style_css(&mut self, css: &str) -> bool {
        if let Some(color) = parse_css_color(css) {
            self.state.fill_style = CanvasPaint::Color(color);
            true
        } else {
            false
        }
    }

    /// Current `fillStyle`.
    pub fn fill_style(&self) -> &CanvasPaint {
        &self.state.fill_style
    }

    /// Set `strokeStyle` to a solid color, gradient or pattern.
    pub fn set_stroke_style(&mut self, paint: impl Into<CanvasPaint>) {
        self.state.stroke_style = paint.into();
    }

    /// Parse a CSS color string and set `strokeStyle`; returns `false` (leaving
    /// `strokeStyle` unchanged) if invalid.
    pub fn set_stroke_style_css(&mut self, css: &str) -> bool {
        if let Some(color) = parse_css_color(css) {
            self.state.stroke_style = CanvasPaint::Color(color);
            true
        } else {
            false
        }
    }

    /// Current `strokeStyle`.
    pub fn stroke_style(&self) -> &CanvasPaint {
        &self.state.stroke_style
    }

    /// Set `globalAlpha`, ignoring values outside `[0.0, 1.0]` or non-finite.
    pub fn set_global_alpha(&mut self, alpha: f32) {
        self.state.set_global_alpha(alpha);
    }

    /// Current `globalAlpha`.
    pub const fn global_alpha(&self) -> f32 {
        self.state.global_alpha
    }

    /// Set `globalCompositeOperation`.
    pub fn set_global_composite_operation(&mut self, op: CompositeOp) {
        self.state.composite_op = op;
    }

    /// Parse a `globalCompositeOperation` name and apply it; returns `false` if unknown.
    pub fn set_global_composite_operation_name(&mut self, name: &str) -> bool {
        if let Some(op) = CompositeOp::from_name(name) {
            self.state.composite_op = op;
            true
        } else {
            false
        }
    }

    /// Current `globalCompositeOperation`.
    pub const fn global_composite_operation(&self) -> CompositeOp {
        self.state.composite_op
    }

    /// Set `lineWidth`, ignoring `<= 0.0` or non-finite values.
    pub fn set_line_width(&mut self, width: f64) {
        self.state.set_line_width(width);
    }

    /// Current `lineWidth`.
    pub const fn line_width(&self) -> f64 {
        self.state.line_width
    }

    /// Set `lineCap`.
    pub fn set_line_cap(&mut self, cap: LineCap) {
        self.state.line_cap = cap;
    }

    /// Parse and set `lineCap`; returns `false` if unknown.
    pub fn set_line_cap_name(&mut self, name: &str) -> bool {
        if let Some(cap) = LineCap::from_name(name) {
            self.state.line_cap = cap;
            true
        } else {
            false
        }
    }

    /// Current `lineCap`.
    pub const fn line_cap(&self) -> LineCap {
        self.state.line_cap
    }

    /// Set `lineJoin`.
    pub fn set_line_join(&mut self, join: LineJoin) {
        self.state.line_join = join;
    }

    /// Parse and set `lineJoin`; returns `false` if unknown.
    pub fn set_line_join_name(&mut self, name: &str) -> bool {
        if let Some(join) = LineJoin::from_name(name) {
            self.state.line_join = join;
            true
        } else {
            false
        }
    }

    /// Current `lineJoin`.
    pub const fn line_join(&self) -> LineJoin {
        self.state.line_join
    }

    /// Set `miterLimit`, ignoring `<= 0.0` or non-finite values.
    pub fn set_miter_limit(&mut self, limit: f64) {
        self.state.set_miter_limit(limit);
    }

    /// Current `miterLimit`.
    pub const fn miter_limit(&self) -> f64 {
        self.state.miter_limit
    }

    /// Set `lineDash`, enforcing `limits.max_dash_segments` and ignoring arrays
    /// containing negative or non-finite values per HTML Canvas 2D.
    pub fn set_line_dash(&mut self, segments: &[f64]) -> Result<(), CanvasError> {
        if segments.iter().any(|&v| !v.is_finite() || v < 0.0) {
            return Ok(());
        }
        let stored_len = if segments.len() % 2 == 1 {
            segments
                .len()
                .checked_mul(2)
                .ok_or(CanvasError::MemoryLimit)?
        } else {
            segments.len()
        };
        if stored_len > self.limits.max_dash_segments {
            return Err(CanvasError::MemoryLimit);
        }
        self.state.set_line_dash(segments);
        Ok(())
    }

    /// Current dash array.
    pub fn get_line_dash(&self) -> &[f64] {
        self.state.get_line_dash()
    }

    /// Set `lineDashOffset`, ignoring non-finite values.
    pub fn set_line_dash_offset(&mut self, offset: f64) {
        self.state.set_line_dash_offset(offset);
    }

    /// Current `lineDashOffset`.
    pub const fn line_dash_offset(&self) -> f64 {
        self.state.line_dash_offset
    }

    /// Set `shadowOffsetX`, ignoring non-finite values.
    pub fn set_shadow_offset_x(&mut self, offset: f64) {
        self.state.set_shadow_offset_x(offset);
    }

    /// Current `shadowOffsetX`.
    pub const fn shadow_offset_x(&self) -> f64 {
        self.state.shadow_offset_x
    }

    /// Set `shadowOffsetY`, ignoring non-finite values.
    pub fn set_shadow_offset_y(&mut self, offset: f64) {
        self.state.set_shadow_offset_y(offset);
    }

    /// Current `shadowOffsetY`.
    pub const fn shadow_offset_y(&self) -> f64 {
        self.state.shadow_offset_y
    }

    /// Set `shadowBlur`, ignoring negative or non-finite values.
    pub fn set_shadow_blur(&mut self, blur: f64) {
        self.state.set_shadow_blur(blur);
    }

    /// Current `shadowBlur`.
    pub const fn shadow_blur(&self) -> f64 {
        self.state.shadow_blur
    }

    /// Set `shadowColor`.
    pub fn set_shadow_color(&mut self, color: Srgba) {
        self.state.shadow_color = color;
    }

    /// Parse a CSS color string and set `shadowColor`; returns `false` if invalid.
    pub fn set_shadow_color_css(&mut self, css: &str) -> bool {
        if let Some(color) = parse_css_color(css) {
            self.state.shadow_color = color;
            true
        } else {
            false
        }
    }

    /// Current `shadowColor`.
    pub const fn shadow_color(&self) -> Srgba {
        self.state.shadow_color
    }

    /// Parse a CSS `font` shorthand string and apply it; returns `false` if invalid.
    pub fn set_font(&mut self, css: &str) -> bool {
        if let Some(font) = parse_canvas_font(css) {
            self.state.font = font;
            true
        } else {
            false
        }
    }

    /// Current parsed [`CanvasFont`].
    pub fn font(&self) -> &CanvasFont {
        &self.state.font
    }

    /// Set `textAlign`.
    pub fn set_text_align(&mut self, align: TextAlign) {
        self.state.text_align = align;
    }

    /// Parse and set `textAlign`; returns `false` if unknown.
    pub fn set_text_align_name(&mut self, name: &str) -> bool {
        if let Some(align) = TextAlign::from_name(name) {
            self.state.text_align = align;
            true
        } else {
            false
        }
    }

    /// Current `textAlign`.
    pub const fn text_align(&self) -> TextAlign {
        self.state.text_align
    }

    /// Set `textBaseline`.
    pub fn set_text_baseline(&mut self, baseline: TextBaseline) {
        self.state.text_baseline = baseline;
    }

    /// Parse and set `textBaseline`; returns `false` if unknown.
    pub fn set_text_baseline_name(&mut self, name: &str) -> bool {
        if let Some(baseline) = TextBaseline::from_name(name) {
            self.state.text_baseline = baseline;
            true
        } else {
            false
        }
    }

    /// Current `textBaseline`.
    pub const fn text_baseline(&self) -> TextBaseline {
        self.state.text_baseline
    }

    /// Set `direction`.
    pub fn set_direction(&mut self, direction: TextDirection) {
        self.state.direction = direction;
    }

    /// Parse and set `direction`; returns `false` if unknown.
    pub fn set_direction_name(&mut self, name: &str) -> bool {
        if let Some(direction) = TextDirection::from_name(name) {
            self.state.direction = direction;
            true
        } else {
            false
        }
    }

    /// Current `direction`.
    pub const fn direction(&self) -> TextDirection {
        self.state.direction
    }

    /// Set `letterSpacing` in CSS pixels, ignoring non-finite values.
    pub fn set_letter_spacing(&mut self, spacing_px: f64) {
        self.state.set_letter_spacing(spacing_px);
    }

    /// Parse a CSS `<length>` string and set `letterSpacing`; returns `false` if invalid.
    pub fn set_letter_spacing_css(&mut self, css: &str) -> bool {
        if let Some(px) = parse_letter_spacing(css, self.state.font.size_px) {
            self.state.letter_spacing = px;
            true
        } else {
            false
        }
    }

    /// Current `letterSpacing` in CSS pixels.
    pub const fn letter_spacing(&self) -> f64 {
        self.state.letter_spacing
    }

    /// Set `imageSmoothingEnabled`.
    pub fn set_image_smoothing_enabled(&mut self, enabled: bool) {
        self.state.image_smoothing_enabled = enabled;
    }

    /// Current `imageSmoothingEnabled`.
    pub const fn image_smoothing_enabled(&self) -> bool {
        self.state.image_smoothing_enabled
    }

    /// Set `imageSmoothingQuality`.
    pub fn set_image_smoothing_quality(&mut self, quality: SmoothingQuality) {
        self.state.image_smoothing_quality = quality;
    }

    /// Parse and set `imageSmoothingQuality`; returns `false` if unknown.
    pub fn set_image_smoothing_quality_name(&mut self, name: &str) -> bool {
        if let Some(quality) = SmoothingQuality::from_name(name) {
            self.state.image_smoothing_quality = quality;
            true
        } else {
            false
        }
    }

    /// Current `imageSmoothingQuality`.
    pub const fn image_smoothing_quality(&self) -> SmoothingQuality {
        self.state.image_smoothing_quality
    }

    // -------------------------------------------------------------------------
    // Paint factory helpers
    // -------------------------------------------------------------------------

    /// Create a linear gradient (`createLinearGradient`).
    pub fn create_linear_gradient(
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    ) -> Result<LinearGradient, CanvasError> {
        LinearGradient::new(x0, y0, x1, y1)
    }

    /// Create a two-circle radial gradient (`createRadialGradient`).
    pub fn create_radial_gradient(
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
    ) -> Result<RadialGradient, CanvasError> {
        RadialGradient::new(x0, y0, r0, x1, y1, r1)
    }

    /// Create a conic sweep gradient (`createConicGradient`).
    pub fn create_conic_gradient(
        start_angle: f64,
        x: f64,
        y: f64,
    ) -> Result<ConicGradient, CanvasError> {
        ConicGradient::new(start_angle, x, y)
    }

    /// Create an image pattern (`createPattern`), validating the repetition keyword.
    pub fn create_pattern(
        image: Arc<Image>,
        repetition: &str,
    ) -> Result<CanvasPattern, CanvasError> {
        let repeat = PatternRepeat::from_name(repetition).ok_or(CanvasError::InvalidArgument)?;
        Ok(CanvasPattern::new(image, repeat))
    }

    /// Create a pattern from another [`Canvas2d`]; returns `Ok(None)` when the
    /// source canvas is zero-sized per HTML Canvas 2D.
    pub fn create_pattern_from_canvas(
        source: &Canvas2d,
        repetition: &str,
    ) -> Result<Option<CanvasPattern>, CanvasError> {
        let repeat = PatternRepeat::from_name(repetition).ok_or(CanvasError::InvalidArgument)?;
        let Some(image) = source.to_paint_image()? else {
            return Ok(None);
        };
        Ok(Some(CanvasPattern::new(image, repeat)))
    }

    // -------------------------------------------------------------------------
    // Current default path building (points transformed by CTM at call time)
    // -------------------------------------------------------------------------

    /// Reset the current default path (`beginPath()`).
    pub fn begin_path(&mut self) {
        self.current_path.clear();
    }

    /// Close the current subpath (`closePath()`).
    pub fn close_path(&mut self) {
        self.current_path.close_path();
    }

    /// Start a new subpath at `(x, y)` transformed by the active CTM (`moveTo`).
    pub fn move_to(&mut self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        let (tx, ty) = self.state.transform.apply(x, y);
        self.current_path.move_to(tx, ty);
    }

    /// Add a line segment to `(x, y)` transformed by the active CTM (`lineTo`).
    pub fn line_to(&mut self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        let (tx, ty) = self.state.transform.apply(x, y);
        self.current_path.line_to(tx, ty);
    }

    /// Add a quadratic Bézier curve transformed by the active CTM (`quadraticCurveTo`).
    pub fn quadratic_curve_to(&mut self, cpx: f64, cpy: f64, x: f64, y: f64) {
        if !(cpx.is_finite() && cpy.is_finite() && x.is_finite() && y.is_finite()) {
            return;
        }
        let (tcx, tcy) = self.state.transform.apply(cpx, cpy);
        let (tx, ty) = self.state.transform.apply(x, y);
        self.current_path.quadratic_curve_to(tcx, tcy, tx, ty);
    }

    /// Add a cubic Bézier curve transformed by the active CTM (`bezierCurveTo`).
    pub fn bezier_curve_to(&mut self, cp1x: f64, cp1y: f64, cp2x: f64, cp2y: f64, x: f64, y: f64) {
        if !(cp1x.is_finite()
            && cp1y.is_finite()
            && cp2x.is_finite()
            && cp2y.is_finite()
            && x.is_finite()
            && y.is_finite())
        {
            return;
        }
        let (tc1x, tc1y) = self.state.transform.apply(cp1x, cp1y);
        let (tc2x, tc2y) = self.state.transform.apply(cp2x, cp2y);
        let (tx, ty) = self.state.transform.apply(x, y);
        self.current_path
            .bezier_curve_to(tc1x, tc1y, tc2x, tc2y, tx, ty);
    }

    /// Add a circular arc transformed by the active CTM (`arc`).
    pub fn arc(
        &mut self,
        x: f64,
        y: f64,
        radius: f64,
        start_angle: f64,
        end_angle: f64,
        counterclockwise: bool,
    ) -> Result<(), CanvasError> {
        let mut tmp = CanvasPath::new();
        tmp.arc(x, y, radius, start_angle, end_angle, counterclockwise)?;
        self.append_connected_user_path(&tmp);
        Ok(())
    }

    /// Add an elliptical arc transformed by the active CTM (`ellipse`).
    #[allow(
        clippy::too_many_arguments,
        reason = "matches the HTML Canvas 2D ellipse() signature directly"
    )]
    pub fn ellipse(
        &mut self,
        x: f64,
        y: f64,
        radius_x: f64,
        radius_y: f64,
        rotation: f64,
        start_angle: f64,
        end_angle: f64,
        counterclockwise: bool,
    ) -> Result<(), CanvasError> {
        let mut tmp = CanvasPath::new();
        tmp.ellipse(
            x,
            y,
            radius_x,
            radius_y,
            rotation,
            start_angle,
            end_angle,
            counterclockwise,
        )?;
        self.append_connected_user_path(&tmp);
        Ok(())
    }

    /// Add a tangent circular arc transformed by the active CTM (`arcTo`).
    pub fn arc_to(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        radius: f64,
    ) -> Result<(), CanvasError> {
        if !(x1.is_finite()
            && y1.is_finite()
            && x2.is_finite()
            && y2.is_finite()
            && radius.is_finite())
        {
            return Ok(());
        }
        if radius < 0.0 {
            return Err(CanvasError::InvalidArgument);
        }
        let ctm = self.state.transform;
        let Some((cx, cy)) = self.current_path.current_point() else {
            self.move_to(x1, y1);
            return Ok(());
        };
        let Some(inv_ctm) = ctm.inverse() else {
            return Ok(());
        };
        let (x0, y0) = inv_ctm.apply(cx, cy);
        let mut tmp = CanvasPath::new();
        tmp.move_to(x0, y0);
        tmp.arc_to(x1, y1, x2, y2, radius)?;
        for &verb in tmp.verbs().iter().skip(1) {
            apply_verb_transformed(&mut self.current_path, verb, ctm);
        }
        Ok(())
    }

    /// Add a closed rectangle subpath transformed by the active CTM (`rect`).
    pub fn rect(&mut self, x: f64, y: f64, width: f64, height: f64) {
        let mut tmp = CanvasPath::new();
        tmp.rect(x, y, width, height);
        self.current_path.add_path(&tmp, self.state.transform);
    }

    /// Add a closed rounded rectangle subpath transformed by the active CTM (`roundRect`).
    pub fn round_rect(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        radii: &[CornerRadii],
    ) -> Result<(), CanvasError> {
        let mut tmp = CanvasPath::new();
        tmp.round_rect(x, y, width, height, radii)?;
        self.current_path.add_path(&tmp, self.state.transform);
        Ok(())
    }

    /// Read-only access to the current default path (stored in device coordinates).
    pub fn current_path(&self) -> &CanvasPath {
        &self.current_path
    }

    fn append_connected_user_path(&mut self, tmp: &CanvasPath) {
        let ctm = self.state.transform;
        let had_current = self.current_path.current_point().is_some();
        for (i, &verb) in tmp.verbs().iter().enumerate() {
            if i == 0 && had_current {
                if let PathVerb::MoveTo(x, y) = verb {
                    let (tx, ty) = ctm.apply(x, y);
                    self.current_path.line_to(tx, ty);
                    continue;
                }
            }
            apply_verb_transformed(&mut self.current_path, verb, ctm);
        }
    }

    // -------------------------------------------------------------------------
    // Rectangles
    // -------------------------------------------------------------------------

    /// Fill an axis-aligned rectangle in user space (`fillRect`).
    pub fn fill_rect(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> Result<(), CanvasError> {
        if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
            return Ok(());
        }
        if width == 0.0 || height == 0.0 {
            return Ok(());
        }
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        let ctm = self.state.transform;
        let quad = vec![
            ctm.apply(x, y),
            ctm.apply(x + width, y),
            ctm.apply(x + width, y + height),
            ctm.apply(x, y + height),
        ];
        let sampler = PaintSampler::new(
            &self.state.fill_style,
            ctm,
            self.state.image_smoothing_enabled,
        );
        paint_polygons(
            surface,
            &[quad],
            FillRule::NonZero,
            &sampler,
            &self.state,
            self.limits.raster,
        )
    }

    /// Stroke an axis-aligned rectangle in user space (`strokeRect`).
    pub fn stroke_rect(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> Result<(), CanvasError> {
        if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
            return Ok(());
        }
        if width == 0.0 && height == 0.0 {
            return Ok(());
        }
        let mut rect_path = CanvasPath::new();
        if width == 0.0 || height == 0.0 {
            rect_path.move_to(x, y);
            rect_path.line_to(x + width, y + height);
        } else {
            rect_path.rect(x, y, width, height);
        }
        self.stroke_path(&rect_path)
    }

    /// Clear a rectangle in user space to transparent black (`clearRect`).
    pub fn clear_rect(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> Result<(), CanvasError> {
        if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
            return Ok(());
        }
        if width == 0.0 || height == 0.0 {
            return Ok(());
        }
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        let ctm = self.state.transform;
        let quad = vec![
            ctm.apply(x, y),
            ctm.apply(x + width, y),
            ctm.apply(x + width, y + height),
            ctm.apply(x, y + height),
        ];
        clear_polygons(surface, &[quad], &self.state, self.limits.raster)
    }

    // -------------------------------------------------------------------------
    // Path fill, stroke and clip
    // -------------------------------------------------------------------------

    /// Fill the current default path using `rule` (`fill()`).
    pub fn fill(&mut self, rule: FillRule) -> Result<(), CanvasError> {
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        let subpaths = self
            .current_path
            .flatten(Affine2D::IDENTITY, self.limits.max_path_points)?;
        let polygons: Vec<Vec<(f64, f64)>> = subpaths
            .into_iter()
            .filter(|s| s.points.len() >= 3)
            .map(|s| s.points)
            .collect();
        let sampler = PaintSampler::new(
            &self.state.fill_style,
            self.state.transform,
            self.state.image_smoothing_enabled,
        );
        paint_polygons(
            surface,
            &polygons,
            rule,
            &sampler,
            &self.state,
            self.limits.raster,
        )
    }

    /// Fill an explicit [`CanvasPath`] (`Path2D`) transformed by the active CTM (`fill(path)`).
    pub fn fill_path(&mut self, path: &CanvasPath, rule: FillRule) -> Result<(), CanvasError> {
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        let subpaths = path.flatten(self.state.transform, self.limits.max_path_points)?;
        let polygons: Vec<Vec<(f64, f64)>> = subpaths
            .into_iter()
            .filter(|s| s.points.len() >= 3)
            .map(|s| s.points)
            .collect();
        let sampler = PaintSampler::new(
            &self.state.fill_style,
            self.state.transform,
            self.state.image_smoothing_enabled,
        );
        paint_polygons(
            surface,
            &polygons,
            rule,
            &sampler,
            &self.state,
            self.limits.raster,
        )
    }

    /// Stroke the current default path (`stroke()`).
    pub fn stroke(&mut self) -> Result<(), CanvasError> {
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        let ctm = self.state.transform;
        let stroke_style = self.state.stroke_params();
        let polygons = if ctm.is_identity() {
            self.current_path.expand_stroke(
                &stroke_style,
                Affine2D::IDENTITY,
                self.limits.max_path_points,
            )?
        } else {
            let Some(inv_ctm) = ctm.inverse() else {
                if self.state.composite_op.is_unbounded() {
                    composite_empty_unbounded(surface, &self.state);
                }
                return Ok(());
            };
            let user_path = self.current_path.transformed(inv_ctm);
            user_path.expand_stroke(&stroke_style, ctm, self.limits.max_path_points)?
        };
        let sampler = PaintSampler::new(
            &self.state.stroke_style,
            ctm,
            self.state.image_smoothing_enabled,
        );
        paint_polygons(
            surface,
            &polygons,
            FillRule::NonZero,
            &sampler,
            &self.state,
            self.limits.raster,
        )
    }

    /// Stroke an explicit [`CanvasPath`] (`Path2D`) transformed by the active CTM (`stroke(path)`).
    pub fn stroke_path(&mut self, path: &CanvasPath) -> Result<(), CanvasError> {
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        let ctm = self.state.transform;
        let stroke_style = self.state.stroke_params();
        let polygons = path.expand_stroke(&stroke_style, ctm, self.limits.max_path_points)?;
        let sampler = PaintSampler::new(
            &self.state.stroke_style,
            ctm,
            self.state.image_smoothing_enabled,
        );
        paint_polygons(
            surface,
            &polygons,
            FillRule::NonZero,
            &sampler,
            &self.state,
            self.limits.raster,
        )
    }

    /// Intersect the current clipping region with the current default path (`clip()`).
    pub fn clip(&mut self, rule: FillRule) -> Result<(), CanvasError> {
        if self.surface.is_none() {
            return Ok(());
        }
        let subpaths = self
            .current_path
            .flatten(Affine2D::IDENTITY, self.limits.max_path_points)?;
        let polygons: Vec<Vec<(f64, f64)>> = subpaths
            .into_iter()
            .filter(|s| s.points.len() >= 3)
            .map(|s| s.points)
            .collect();
        intersect_clip_mask(
            self.width,
            self.height,
            &polygons,
            rule,
            &mut self.state,
            self.limits.raster,
        )
    }

    /// Intersect the current clipping region with an explicit [`CanvasPath`] (`clip(path)`).
    pub fn clip_path(&mut self, path: &CanvasPath, rule: FillRule) -> Result<(), CanvasError> {
        if self.surface.is_none() {
            return Ok(());
        }
        let subpaths = path.flatten(self.state.transform, self.limits.max_path_points)?;
        let polygons: Vec<Vec<(f64, f64)>> = subpaths
            .into_iter()
            .filter(|s| s.points.len() >= 3)
            .map(|s| s.points)
            .collect();
        intersect_clip_mask(
            self.width,
            self.height,
            &polygons,
            rule,
            &mut self.state,
            self.limits.raster,
        )
    }

    // -------------------------------------------------------------------------
    // Hit testing (coordinates in canvas device pixels per HTML Canvas 2D)
    // -------------------------------------------------------------------------

    /// Test whether canvas-space `(x, y)` lies inside the current default path (`isPointInPath`).
    pub fn is_point_in_path(&self, x: f64, y: f64, rule: FillRule) -> bool {
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        let Ok(subpaths) = self
            .current_path
            .flatten(Affine2D::IDENTITY, self.limits.max_path_points)
        else {
            return false;
        };
        let polygons: Vec<&[(f64, f64)]> = subpaths
            .iter()
            .filter(|s| s.points.len() >= 3)
            .map(|s| s.points.as_slice())
            .collect();
        point_in_polygons(&polygons, x, y, rule)
    }

    /// Test whether canvas-space `(x, y)` lies inside `path` transformed by the active CTM.
    pub fn is_point_in_path_with(&self, path: &CanvasPath, x: f64, y: f64, rule: FillRule) -> bool {
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        let Ok(subpaths) = path.flatten(self.state.transform, self.limits.max_path_points) else {
            return false;
        };
        let polygons: Vec<&[(f64, f64)]> = subpaths
            .iter()
            .filter(|s| s.points.len() >= 3)
            .map(|s| s.points.as_slice())
            .collect();
        point_in_polygons(&polygons, x, y, rule)
    }

    /// Test whether canvas-space `(x, y)` lies on the stroked outline of the
    /// current default path (`isPointInStroke`).
    pub fn is_point_in_stroke(&self, x: f64, y: f64) -> bool {
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        let ctm = self.state.transform;
        let stroke_style = self.state.stroke_params();
        let polygons = if ctm.is_identity() {
            let Ok(p) = self.current_path.expand_stroke(
                &stroke_style,
                Affine2D::IDENTITY,
                self.limits.max_path_points,
            ) else {
                return false;
            };
            p
        } else {
            let Some(inv_ctm) = ctm.inverse() else {
                return false;
            };
            let user_path = self.current_path.transformed(inv_ctm);
            let Ok(p) = user_path.expand_stroke(&stroke_style, ctm, self.limits.max_path_points)
            else {
                return false;
            };
            p
        };
        let refs: Vec<&[(f64, f64)]> = polygons.iter().map(Vec::as_slice).collect();
        point_in_polygons(&refs, x, y, FillRule::NonZero)
    }

    /// Test whether canvas-space `(x, y)` lies on the stroked outline of `path`
    /// transformed by the active CTM.
    pub fn is_point_in_stroke_with(&self, path: &CanvasPath, x: f64, y: f64) -> bool {
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        let stroke_style = self.state.stroke_params();
        let Ok(polygons) = path.expand_stroke(
            &stroke_style,
            self.state.transform,
            self.limits.max_path_points,
        ) else {
            return false;
        };
        let refs: Vec<&[(f64, f64)]> = polygons.iter().map(Vec::as_slice).collect();
        point_in_polygons(&refs, x, y, FillRule::NonZero)
    }

    // -------------------------------------------------------------------------
    // Images and pixel data
    // -------------------------------------------------------------------------

    /// 3-argument `drawImage(image, dx, dy)`.
    pub fn draw_image(&mut self, image: &Image, dx: f64, dy: f64) -> Result<(), CanvasError> {
        let w = f64::from(image.width());
        let h = f64::from(image.height());
        self.draw_image_subrect(image, (0.0, 0.0, w, h), (dx, dy, w, h))
    }

    /// 5-argument `drawImage(image, dx, dy, dw, dh)`.
    pub fn draw_image_scaled(
        &mut self,
        image: &Image,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    ) -> Result<(), CanvasError> {
        let w = f64::from(image.width());
        let h = f64::from(image.height());
        self.draw_image_subrect(image, (0.0, 0.0, w, h), (dx, dy, dw, dh))
    }

    /// 9-argument `drawImage(image, sx, sy, sw, sh, dx, dy, dw, dh)`.
    pub fn draw_image_subrect(
        &mut self,
        image: &Image,
        src: (f64, f64, f64, f64),
        dst: (f64, f64, f64, f64),
    ) -> Result<(), CanvasError> {
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        draw_pixel_source(
            surface,
            PixelSource::StraightImage(image),
            src,
            dst,
            &self.state,
            self.limits.raster,
        )
    }

    /// Draw another [`Canvas2d`] onto this canvas (9-argument form).
    pub fn draw_canvas(
        &mut self,
        source: &Canvas2d,
        src: (f64, f64, f64, f64),
        dst: (f64, f64, f64, f64),
    ) -> Result<(), CanvasError> {
        let (Some(dst_surface), Some(src_surface)) = (&mut self.surface, &source.surface) else {
            return Ok(());
        };
        draw_pixel_source(
            dst_surface,
            PixelSource::PremulSurface(src_surface),
            src,
            dst,
            &self.state,
            self.limits.raster,
        )
    }

    /// Draw this canvas onto itself by snapshotting its backing surface under budget.
    pub fn draw_canvas_self(
        &mut self,
        src: (f64, f64, f64, f64),
        dst: (f64, f64, f64, f64),
    ) -> Result<(), CanvasError> {
        let Some(surface) = &self.surface else {
            return Ok(());
        };
        check_surface_budget(surface.width(), surface.height(), self.limits.raster)?;
        let snapshot = surface.clone();
        let Some(dst_surface) = &mut self.surface else {
            return Ok(());
        };
        draw_pixel_source(
            dst_surface,
            PixelSource::PremulSurface(&snapshot),
            src,
            dst,
            &self.state,
            self.limits.raster,
        )
    }

    /// Draw an [`ImageBitmapData`] onto this canvas (9-argument form).
    pub fn draw_bitmap(
        &mut self,
        bitmap: &ImageBitmapData,
        src: (f64, f64, f64, f64),
        dst: (f64, f64, f64, f64),
    ) -> Result<(), CanvasError> {
        let image = bitmap.to_paint_image();
        self.draw_image_subrect(&image, src, dst)
    }

    /// Allocate a blank `width × height` [`ImageData`] under [`Self::limits`] (`createImageData`).
    pub fn create_image_data(&self, width: u32, height: u32) -> Result<ImageData, CanvasError> {
        ImageData::new(width, height, self.limits.raster)
    }

    /// Read straight-alpha RGBA8 pixels from `(sx, sy, sw, sh)` (`getImageData`).
    pub fn get_image_data(
        &self,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
    ) -> Result<ImageData, CanvasError> {
        get_image_data_struct(self.surface.as_ref(), sx, sy, sw, sh, self.limits.raster)
    }

    /// Write straight-alpha RGBA8 pixels from [`ImageData`] directly to `(dx, dy)`
    /// with optional dirty rect `(dirty_x, dirty_y, dirty_w, dirty_h)` (`putImageData`).
    pub fn put_image_data(
        &mut self,
        image_data: &ImageData,
        dx: i32,
        dy: i32,
        dirty: Option<(i32, i32, i32, i32)>,
    ) -> Result<(), CanvasError> {
        self.put_image_data_bytes(
            image_data.data(),
            image_data.width(),
            image_data.height(),
            dx,
            dy,
            dirty,
        )
    }

    /// Write a raw straight-alpha RGBA8 buffer `(sw, sh)` directly to `(dx, dy)`
    /// with optional dirty rect (`putImageData`).
    pub fn put_image_data_bytes(
        &mut self,
        data: &[u8],
        sw: u32,
        sh: u32,
        dx: i32,
        dy: i32,
        dirty: Option<(i32, i32, i32, i32)>,
    ) -> Result<(), CanvasError> {
        let expected = check_surface_budget(sw, sh, self.limits.raster)
            .map_err(|_| CanvasError::InvalidImageData)?;
        if sw == 0 || sh == 0 || data.len() != expected {
            return Err(CanvasError::InvalidImageData);
        }
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        put_image_data_impl(surface, data, sw, sh, dx, dy, dirty)
    }

    // -------------------------------------------------------------------------
    // Text
    // -------------------------------------------------------------------------

    /// Measure `text` with the active font, alignment, baseline, direction and
    /// letter spacing (`measureText`).
    pub fn measure_text(&self, text: &str) -> TextMetrics {
        measure_text_impl(&self.fonts, &self.state, text)
    }

    /// Fill `text` at `(x, y)` with optional `max_width` horizontal scaling (`fillText`).
    pub fn fill_text(
        &mut self,
        text: &str,
        x: f64,
        y: f64,
        max_width: Option<f64>,
    ) -> Result<(), CanvasError> {
        if self.surface.is_none() {
            return Ok(());
        }
        let Some(path) = build_text_path(
            &self.fonts,
            &self.state,
            text,
            x,
            y,
            max_width,
            self.limits.max_path_points,
        )?
        else {
            return Ok(());
        };
        self.fill_path(&path, FillRule::NonZero)
    }

    /// Stroke `text` at `(x, y)` with optional `max_width` horizontal scaling (`strokeText`).
    pub fn stroke_text(
        &mut self,
        text: &str,
        x: f64,
        y: f64,
        max_width: Option<f64>,
    ) -> Result<(), CanvasError> {
        if self.surface.is_none() {
            return Ok(());
        }
        let Some(path) = build_text_path(
            &self.fonts,
            &self.state,
            text,
            x,
            y,
            max_width,
            self.limits.max_path_points,
        )?
        else {
            return Ok(());
        };
        self.stroke_path(&path)
    }
}

fn allocate_canvas_surface(
    width: u32,
    height: u32,
    limits: RasterLimits,
) -> Result<Option<Surface>, CanvasError> {
    if width > limits.max_width || height > limits.max_height {
        return Err(CanvasError::SurfaceSize);
    }
    if width == 0 || height == 0 {
        return Ok(None);
    }
    Surface::new(width, height, limits)
        .map(Some)
        .map_err(|_| CanvasError::SurfaceSize)
}

fn apply_verb_transformed(path: &mut CanvasPath, verb: PathVerb, ctm: Affine2D) {
    match verb {
        PathVerb::MoveTo(x, y) => {
            let (tx, ty) = ctm.apply(x, y);
            path.move_to(tx, ty);
        }
        PathVerb::LineTo(x, y) => {
            let (tx, ty) = ctm.apply(x, y);
            path.line_to(tx, ty);
        }
        PathVerb::QuadTo(cx, cy, x, y) => {
            let (tcx, tcy) = ctm.apply(cx, cy);
            let (tx, ty) = ctm.apply(x, y);
            path.quadratic_curve_to(tcx, tcy, tx, ty);
        }
        PathVerb::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
            let (tc1x, tc1y) = ctm.apply(c1x, c1y);
            let (tc2x, tc2y) = ctm.apply(c2x, c2y);
            let (tx, ty) = ctm.apply(x, y);
            path.bezier_curve_to(tc1x, tc1y, tc2x, tc2y, tx, ty);
        }
        PathVerb::Close => path.close_path(),
    }
}
