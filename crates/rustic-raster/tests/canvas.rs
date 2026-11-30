//! Comprehensive analytical, integration and negative tests for
//! `rustic_raster::canvas` (HTML Canvas 2D software renderer).

use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::sync::Arc;

use rustic_paint::{Image, Srgba};
use rustic_raster::RasterLimits;
use rustic_raster::canvas::{
    Affine2D, Canvas2d, CanvasError, CanvasLimits, CanvasPaint, CanvasPath, CanvasPattern,
    CompositeOp, ConicGradient, CornerRadii, FillRule, ImageBitmapData, ImageBitmapOptions,
    ImageData, ImageOrientation, LineCap, LineJoin, LinearGradient, PatternRepeat,
    PremultiplyAlpha, RadialGradient, ResizeQuality, SmoothingQuality, StrokeStyle, TextAlign,
    TextBaseline, TextDirection, parse_canvas_font, parse_css_color, parse_letter_spacing,
    premultiply_rgba_bytes, unpremultiply_rgba_bytes,
};

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Srgba {
    Srgba { r, g, b, a }
}

fn px(canvas: &Canvas2d, x: u32, y: u32) -> [u8; 4] {
    let c = canvas.pixel(x, y).expect("pixel inside canvas bounds");
    [c.r, c.g, c.b, c.a]
}

fn approx_eq(a: u8, b: u8, tol: u8) -> bool {
    a.abs_diff(b) <= tol
}

fn assert_px_approx(canvas: &Canvas2d, x: u32, y: u32, expected: [u8; 4], tol: u8) {
    let got = px(canvas, x, y);
    assert!(
        approx_eq(got[0], expected[0], tol)
            && approx_eq(got[1], expected[1], tol)
            && approx_eq(got[2], expected[2], tol)
            && approx_eq(got[3], expected[3], tol),
        "pixel ({x}, {y}): got {got:?}, expected {expected:?} (tol {tol})"
    );
}

fn count_opaque_pixels(canvas: &Canvas2d) -> usize {
    let mut n = 0;
    for y in 0..canvas.height() {
        for x in 0..canvas.width() {
            if px(canvas, x, y)[3] > 0 {
                n += 1;
            }
        }
    }
    n
}

fn ink_x_bounds(canvas: &Canvas2d) -> Option<(u32, u32)> {
    let mut min_x = u32::MAX;
    let mut max_x = 0u32;
    let mut found = false;
    for y in 0..canvas.height() {
        for x in 0..canvas.width() {
            if px(canvas, x, y)[3] > 0 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                found = true;
            }
        }
    }
    found.then_some((min_x, max_x))
}

fn make_2x2_image() -> Arc<Image> {
    // (0,0)=Red, (1,0)=Green, (0,1)=Blue, (1,1)=White
    let pixels = vec![
        255, 0, 0, 255, // (0,0)
        0, 255, 0, 255, // (1,0)
        0, 0, 255, 255, // (0,1)
        255, 255, 255, 255, // (1,1)
    ];
    Arc::new(Image::new(2, 2, pixels).expect("valid 2x2 image"))
}

// =============================================================================
// 1. Allocation, budget enforcement, zero-sized canvas, clear/reset/resize
// =============================================================================

#[test]
fn allocation_zero_sized_clear_reset_and_atomic_resize() {
    // Zero-sized canvases succeed cleanly with no pixel backing.
    for (w, h) in [(0, 0), (0, 16), (16, 0)] {
        let mut c = Canvas2d::new(w, h, CanvasLimits::default()).expect("zero-sized canvas");
        assert!(c.is_empty());
        assert_eq!(c.width(), w);
        assert_eq!(c.height(), h);
        assert!(c.surface().is_none());
        assert!(c.premultiplied_pixels().is_empty());
        assert!(c.to_straight_rgba().unwrap().is_empty());
        assert!(c.to_paint_image().unwrap().is_none());
        assert!(c.encode_png(1024).is_none());
        assert!(
            Canvas2d::create_pattern_from_canvas(&c, "repeat")
                .unwrap()
                .is_none()
        );
        // Drawing ops are clean no-ops.
        c.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();
        c.stroke_rect(0.0, 0.0, 10.0, 10.0).unwrap();
        c.clear_rect(0.0, 0.0, 10.0, 10.0).unwrap();
        c.clip(FillRule::NonZero).unwrap();
        c.fill_text("Hi", 0.0, 10.0, None).unwrap();
        // getImageData on zero-sized canvas returns transparent black pixels.
        let data = c.get_image_data(0, 0, 2, 2).unwrap();
        assert_eq!(data.data(), &[0u8; 16]);
    }

    // Budget enforcement and atomic resize.
    let limits = CanvasLimits {
        raster: RasterLimits {
            max_width: 64,
            max_height: 64,
            max_bytes: 32 * 32 * 4,
            max_work: 1 << 20,
        },
        ..CanvasLimits::default()
    };
    assert_eq!(
        Canvas2d::new(65, 1, limits).unwrap_err(),
        CanvasError::SurfaceSize
    );
    assert_eq!(
        Canvas2d::new(64, 64, limits).unwrap_err(),
        CanvasError::SurfaceSize
    );
    assert_eq!(
        Canvas2d::new(u32::MAX, u32::MAX, limits).unwrap_err(),
        CanvasError::SurfaceSize
    );

    let mut c = Canvas2d::new(16, 16, limits).unwrap();
    c.set_fill_style(rgba(200, 100, 50, 255));
    c.fill_rect(2.0, 2.0, 4.0, 4.0).unwrap();
    c.translate(5.0, 5.0);
    c.save().unwrap();
    assert_eq!(px(&c, 3, 3), [200, 100, 50, 255]);

    // Over-budget resize fails atomically without modifying pixels or state.
    assert_eq!(c.resize(64, 64).unwrap_err(), CanvasError::SurfaceSize);
    assert_eq!(c.width(), 16);
    assert_eq!(c.height(), 16);
    assert_eq!(c.state_depth(), 1);
    assert_eq!(c.get_transform(), Affine2D::translate(5.0, 5.0));
    assert_eq!(px(&c, 3, 3), [200, 100, 50, 255]);

    // clear() erases pixels while keeping state.
    c.clear();
    assert_eq!(px(&c, 3, 3), [0, 0, 0, 0]);
    assert_eq!(c.state_depth(), 1);
    assert_eq!(c.get_transform(), Affine2D::translate(5.0, 5.0));

    // reset() erases pixels and resets state, stack and path.
    c.fill_rect(0.0, 0.0, 4.0, 4.0).unwrap();
    c.begin_path();
    c.rect(0.0, 0.0, 5.0, 5.0);
    c.reset();
    assert_eq!(count_opaque_pixels(&c), 0);
    assert_eq!(c.state_depth(), 0);
    assert_eq!(c.get_transform(), Affine2D::IDENTITY);
    assert!(c.current_path().is_empty());

    // Valid resize updates dimensions and resets state.
    c.translate(3.0, 4.0);
    c.resize(8, 12).unwrap();
    assert_eq!((c.width(), c.height()), (8, 12));
    assert_eq!(c.get_transform(), Affine2D::IDENTITY);
}

// =============================================================================
// 2. State stack save()/restore() and depth cap
// =============================================================================

#[test]
fn state_stack_save_restore_and_depth_limit() {
    let limits = CanvasLimits {
        max_state_depth: 3,
        ..CanvasLimits::default()
    };
    let mut c = Canvas2d::new(20, 20, limits).unwrap();

    // Restore on empty stack is a safe no-op.
    c.restore();
    assert_eq!(c.state_depth(), 0);

    c.set_fill_style(rgba(10, 20, 30, 255));
    c.set_global_alpha(0.5);
    c.set_line_width(4.0);
    c.set_line_cap(LineCap::Round);
    c.set_line_join(LineJoin::Bevel);
    c.set_miter_limit(5.0);
    c.set_line_dash(&[3.0, 2.0]).unwrap();
    c.set_line_dash_offset(1.5);
    c.set_shadow_blur(4.0);
    c.set_shadow_offset_x(2.0);
    c.set_shadow_offset_y(3.0);
    c.set_shadow_color(rgba(0, 0, 0, 128));
    assert!(c.set_font("bold 14px sans-serif"));
    c.set_text_align(TextAlign::Center);
    c.set_text_baseline(TextBaseline::Top);
    c.set_direction(TextDirection::Rtl);
    c.set_letter_spacing(2.0);
    c.set_image_smoothing_enabled(false);
    c.set_image_smoothing_quality(SmoothingQuality::High);
    c.translate(7.0, 8.0);

    c.save().unwrap();
    c.set_fill_style(rgba(255, 0, 0, 255));
    c.set_global_alpha(1.0);
    c.set_line_width(9.0);
    c.set_letter_spacing(0.0);
    c.reset_transform();

    c.save().unwrap();
    c.save().unwrap();
    assert_eq!(c.state_depth(), 3);
    // 4th save hits the cap atomically.
    assert_eq!(c.save().unwrap_err(), CanvasError::StateStackLimit);
    assert_eq!(c.state_depth(), 3);

    c.restore();
    c.restore();
    c.restore();
    assert_eq!(c.state_depth(), 0);
    assert_eq!(c.fill_style(), &CanvasPaint::Color(rgba(10, 20, 30, 255)));
    assert_eq!(c.global_alpha(), 0.5);
    assert_eq!(c.line_width(), 4.0);
    assert_eq!(c.line_cap(), LineCap::Round);
    assert_eq!(c.line_join(), LineJoin::Bevel);
    assert_eq!(c.miter_limit(), 5.0);
    assert_eq!(c.get_line_dash(), &[3.0, 2.0]);
    assert_eq!(c.line_dash_offset(), 1.5);
    assert_eq!(c.shadow_blur(), 4.0);
    assert_eq!(c.shadow_offset_x(), 2.0);
    assert_eq!(c.shadow_offset_y(), 3.0);
    assert_eq!(c.text_align(), TextAlign::Center);
    assert_eq!(c.text_baseline(), TextBaseline::Top);
    assert_eq!(c.direction(), TextDirection::Rtl);
    assert_eq!(c.letter_spacing(), 2.0);
    assert!(!c.image_smoothing_enabled());
    assert_eq!(c.image_smoothing_quality(), SmoothingQuality::High);
    assert_eq!(c.get_transform(), Affine2D::translate(7.0, 8.0));
}

// =============================================================================
// 3. Rectangles & Transforms (including CTM at path build vs stroke time)
// =============================================================================

#[test]
fn rects_and_affine_transforms_golden() {
    let mut c = Canvas2d::new(40, 40, CanvasLimits::default()).unwrap();
    c.set_fill_style(rgba(255, 0, 0, 255));
    c.fill_rect(4.0, 6.0, 8.0, 10.0).unwrap();
    assert_eq!(px(&c, 4, 6), [255, 0, 0, 255]);
    assert_eq!(px(&c, 11, 15), [255, 0, 0, 255]);
    assert_eq!(px(&c, 3, 6), [0, 0, 0, 0]);
    assert_eq!(px(&c, 12, 15), [0, 0, 0, 0]);

    // clearRect punches a transparent hole inside the red rect.
    c.clear_rect(6.0, 8.0, 4.0, 4.0).unwrap();
    assert_eq!(px(&c, 7, 9), [0, 0, 0, 0]);
    assert_eq!(px(&c, 5, 7), [255, 0, 0, 255]);

    // Negative width/height rect fills the same area.
    c.clear();
    c.set_fill_style(rgba(0, 255, 0, 255));
    c.fill_rect(12.0, 12.0, -4.0, -4.0).unwrap();
    assert_eq!(px(&c, 8, 8), [0, 255, 0, 255]);
    assert_eq!(px(&c, 11, 11), [0, 255, 0, 255]);
    assert_eq!(px(&c, 12, 12), [0, 0, 0, 0]);

    // Zero-width strokeRect renders a vertical segment.
    c.clear();
    c.set_stroke_style(rgba(0, 0, 255, 255));
    c.set_line_width(2.0);
    c.stroke_rect(10.0, 5.0, 0.0, 10.0).unwrap();
    assert_eq!(px(&c, 9, 10), [0, 0, 255, 255]);
    assert_eq!(px(&c, 10, 10), [0, 0, 255, 255]);

    // Translate + scale + 90-degree clockwise rotate:
    // translate(20, 10) then rotate(PI/2) maps (0..4, 0..2) -> (18..20, 10..14).
    c.clear();
    c.set_fill_style(rgba(255, 255, 0, 255));
    c.translate(20.0, 10.0);
    c.rotate(FRAC_PI_2);
    c.fill_rect(0.0, 0.0, 4.0, 2.0).unwrap();
    assert_px_approx(&c, 18, 10, [255, 255, 0, 255], 1);
    assert_px_approx(&c, 19, 13, [255, 255, 0, 255], 1);
    assert_eq!(px(&c, 20, 10), [0, 0, 0, 0]);
    assert_eq!(px(&c, 17, 10), [0, 0, 0, 0]);

    // Current path captures CTM at construction time, not fill() time.
    c.reset();
    c.set_fill_style(rgba(0, 200, 200, 255));
    c.translate(10.0, 10.0);
    c.scale(2.0, 2.0);
    c.begin_path();
    c.rect(0.0, 0.0, 5.0, 5.0); // device (10..20, 10..20)
    c.reset_transform();
    c.fill(FillRule::NonZero).unwrap();
    assert_eq!(px(&c, 15, 15), [0, 200, 200, 255]);
    assert_eq!(px(&c, 2, 2), [0, 0, 0, 0]);

    // Non-finite transforms and rects are ignored per spec.
    let before = c.get_transform();
    c.translate(f64::NAN, 5.0);
    c.scale(f64::INFINITY, 2.0);
    c.rotate(f64::NEG_INFINITY);
    c.transform(1.0, 0.0, 0.0, f64::NAN, 0.0, 0.0);
    c.set_transform(1.0, 0.0, 0.0, 1.0, f64::INFINITY, 0.0);
    assert_eq!(c.get_transform(), before);
    c.fill_rect(f64::NAN, 0.0, 10.0, 10.0).unwrap();
    c.stroke_rect(0.0, f64::INFINITY, 10.0, 10.0).unwrap();
    c.clear_rect(0.0, 0.0, f64::NAN, 10.0).unwrap();
    assert_eq!(px(&c, 15, 15), [0, 200, 200, 255]);
}

// =============================================================================
// 4. Paths, Path2D, curves, arcs, roundRect, SVG d & fill rules
// =============================================================================

#[test]
fn fill_rules_nonzero_vs_evenodd() {
    // Two concentric clockwise rectangles: outer [2..18], inner [6..14].
    let mut path = CanvasPath::new();
    path.rect(2.0, 2.0, 16.0, 16.0);
    path.rect(6.0, 6.0, 8.0, 8.0);

    let mut c_nz = Canvas2d::new(20, 20, CanvasLimits::default()).unwrap();
    c_nz.set_fill_style(rgba(255, 0, 0, 255));
    c_nz.fill_path(&path, FillRule::NonZero).unwrap();
    assert_eq!(px(&c_nz, 4, 10), [255, 0, 0, 255]);
    assert_eq!(px(&c_nz, 10, 10), [255, 0, 0, 255]); // winding = 2 -> filled

    let mut c_eo = Canvas2d::new(20, 20, CanvasLimits::default()).unwrap();
    c_eo.set_fill_style(rgba(255, 0, 0, 255));
    c_eo.fill_path(&path, FillRule::EvenOdd).unwrap();
    assert_eq!(px(&c_eo, 4, 10), [255, 0, 0, 255]);
    assert_eq!(px(&c_eo, 10, 10), [0, 0, 0, 0]); // parity = even -> hole!
}

#[test]
fn path_primitives_curves_arcs_round_rect_and_add_path() {
    let mut c = Canvas2d::new(60, 60, CanvasLimits::default()).unwrap();
    c.set_fill_style(rgba(0, 128, 255, 255));

    // Circle via arc(): center (30, 30), radius 10.
    c.begin_path();
    c.arc(30.0, 30.0, 10.0, 0.0, TAU, false).unwrap();
    c.fill(FillRule::NonZero).unwrap();
    assert_eq!(px(&c, 30, 30), [0, 128, 255, 255]);
    assert_eq!(px(&c, 38, 30), [0, 128, 255, 255]);
    assert!(px(&c, 22, 22)[3] < 10); // corner (23, 23) is at dist sqrt(98) ≈ 9.90 < 10 (AA edge)
    assert_eq!(px(&c, 21, 21), [0, 0, 0, 0]); // strictly outside circle (min dist sqrt(128) > 10)

    // Rounded rectangle cuts off the sharp corners while filling center.
    c.clear();
    c.begin_path();
    c.round_rect(10.0, 10.0, 40.0, 40.0, &[CornerRadii::uniform(12.0)])
        .unwrap();
    c.fill(FillRule::NonZero).unwrap();
    assert_eq!(px(&c, 30, 30), [0, 128, 255, 255]);
    assert_eq!(px(&c, 10, 10), [0, 0, 0, 0]); // corner is rounded away
    assert_eq!(px(&c, 49, 49), [0, 0, 0, 0]);

    // Quadratic & cubic Bézier + arcTo + ellipse + Path2D::add_path + SVG path.
    let mut p1 = CanvasPath::new();
    p1.move_to(0.0, 0.0);
    p1.quadratic_curve_to(10.0, 0.0, 10.0, 10.0);
    p1.bezier_curve_to(10.0, 20.0, 0.0, 20.0, 0.0, 10.0);
    p1.close_path();

    let mut p2 = CanvasPath::new();
    p2.add_path(&p1, Affine2D::translate(20.0, 20.0));
    c.clear();
    c.fill_path(&p2, FillRule::NonZero).unwrap();
    assert_eq!(px(&c, 25, 30), [0, 128, 255, 255]);

    // arcTo rounds a 90-degree corner at (40, 10) with radius 8.
    c.clear();
    c.begin_path();
    c.move_to(10.0, 10.0);
    c.arc_to(40.0, 10.0, 40.0, 40.0, 8.0).unwrap();
    c.line_to(40.0, 40.0);
    c.line_to(10.0, 40.0);
    c.close_path();
    c.fill(FillRule::NonZero).unwrap();
    assert_eq!(px(&c, 25, 25), [0, 128, 255, 255]);
    assert_eq!(px(&c, 39, 10), [0, 0, 0, 0]); // rounded off

    // Rotated ellipse & SVG path data.
    let svg = CanvasPath::from_svg_d("M 5 5 H 25 V 25 H 5 Z");
    c.clear();
    c.fill_path(&svg, FillRule::NonZero).unwrap();
    assert_eq!(px(&c, 15, 15), [0, 128, 255, 255]);
    assert_eq!(px(&c, 30, 30), [0, 0, 0, 0]);

    // Negative tests for invalid path inputs and point budget.
    assert_eq!(
        c.arc(10.0, 10.0, -1.0, 0.0, PI, false).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        c.ellipse(10.0, 10.0, -1.0, 5.0, 0.0, 0.0, PI, false)
            .unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        c.arc_to(10.0, 10.0, 20.0, 20.0, -2.0).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        c.round_rect(0.0, 0.0, 10.0, 10.0, &[]).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        c.round_rect(0.0, 0.0, 10.0, 10.0, &[CornerRadii::ZERO; 5])
            .unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        c.round_rect(0.0, 0.0, 10.0, 10.0, &[CornerRadii::uniform(-1.0)])
            .unwrap_err(),
        CanvasError::InvalidArgument
    );

    // Point budget failure.
    let tiny = CanvasLimits {
        max_path_points: 4,
        ..CanvasLimits::default()
    };
    let mut c_tiny = Canvas2d::new(32, 32, tiny).unwrap();
    c_tiny.begin_path();
    c_tiny.arc(16.0, 16.0, 12.0, 0.0, TAU, false).unwrap();
    assert_eq!(
        c_tiny.fill(FillRule::NonZero).unwrap_err(),
        CanvasError::PointLimit
    );
}

// =============================================================================
// 5. Strokes: caps, joins, miterLimit, dashes, dashOffset
// =============================================================================

#[test]
fn strokes_caps_joins_miter_and_dashes() {
    // Line caps: Butt vs Square vs Round on a horizontal segment (10, 15) -> (30, 15), width 8.
    let render_cap = |cap: LineCap| {
        let mut c = Canvas2d::new(40, 30, CanvasLimits::default()).unwrap();
        c.set_stroke_style(rgba(255, 0, 0, 255));
        c.set_line_width(8.0);
        c.set_line_cap(cap);
        c.begin_path();
        c.move_to(10.0, 15.0);
        c.line_to(30.0, 15.0);
        c.stroke().unwrap();
        c
    };
    let butt = render_cap(LineCap::Butt);
    let square = render_cap(LineCap::Square);
    let round = render_cap(LineCap::Round);

    // At x=7 (3px left of start x=10, inside half-width 4):
    assert_eq!(px(&butt, 7, 15), [0, 0, 0, 0]);
    assert_eq!(px(&square, 7, 15), [255, 0, 0, 255]);
    assert_eq!(px(&round, 7, 15), [255, 0, 0, 255]);
    // At corner of square cap (6, 11): dist from (10, 15) is sqrt(32) > 4, so square fills it, round does not!
    assert_eq!(px(&square, 6, 11), [255, 0, 0, 255]);
    assert_eq!(px(&round, 6, 11), [0, 0, 0, 0]);

    // Line joins: 90-degree corner at (20, 20), width 10 (half=5).
    let render_join = |join: LineJoin, miter_limit: f64| {
        let mut c = Canvas2d::new(40, 40, CanvasLimits::default()).unwrap();
        c.set_stroke_style(rgba(0, 200, 0, 255));
        c.set_line_width(10.0);
        c.set_line_join(join);
        c.set_miter_limit(miter_limit);
        c.begin_path();
        c.move_to(5.0, 20.0);
        c.line_to(20.0, 20.0);
        c.line_to(20.0, 35.0);
        c.stroke().unwrap();
        c
    };
    let miter = render_join(LineJoin::Miter, 10.0);
    let bevel = render_join(LineJoin::Bevel, 10.0);
    let miter_clipped = render_join(LineJoin::Miter, 1.2); // sqrt(2) > 1.2 -> falls back to bevel!
    let round_join = render_join(LineJoin::Round, 10.0);

    // Outer corner tip (24, 15) is inside the miter square (20..25, 15..20), outside bevel & round.
    assert_eq!(px(&miter, 24, 15), [0, 200, 0, 255]);
    assert_eq!(px(&bevel, 24, 15), [0, 0, 0, 0]);
    assert_eq!(px(&miter_clipped, 24, 15), [0, 0, 0, 0]);
    // Pixel (22, 16) lies outside the bevel chord (x - y = 5) and inside the radius-5 round join
    // (top-right corner (23, 16) is tangent at distance 5.0, so AA coverage is ~251/255).
    assert!(px(&round_join, 22, 16)[3] >= 245);
    assert_eq!(px(&bevel, 22, 16), [0, 0, 0, 0]);

    // Dashed stroke & dash offset + odd-length duplication.
    let mut c = Canvas2d::new(40, 20, CanvasLimits::default()).unwrap();
    c.set_stroke_style(rgba(0, 0, 255, 255));
    c.set_line_width(4.0);
    c.set_line_dash(&[6.0]).unwrap(); // odd length -> [6.0, 6.0]
    assert_eq!(c.get_line_dash(), &[6.0, 6.0]);
    c.begin_path();
    c.move_to(0.0, 10.0);
    c.line_to(36.0, 10.0);
    c.stroke().unwrap();
    assert_eq!(px(&c, 2, 10), [0, 0, 255, 255]); // on [0..6]
    assert_eq!(px(&c, 8, 10), [0, 0, 0, 0]); // off [6..12]
    assert_eq!(px(&c, 14, 10), [0, 0, 255, 255]); // on [12..18]

    // Shifting dash offset by 6 swaps on/off.
    c.clear();
    c.set_line_dash_offset(6.0);
    c.stroke().unwrap();
    assert_eq!(px(&c, 2, 10), [0, 0, 0, 0]);
    assert_eq!(px(&c, 8, 10), [0, 0, 255, 255]);

    // Negative tests for stroke setters.
    c.set_line_width(0.0);
    c.set_line_width(-5.0);
    c.set_line_width(f64::NAN);
    assert_eq!(c.line_width(), 4.0);
    c.set_miter_limit(0.0);
    c.set_miter_limit(-1.0);
    assert_eq!(c.miter_limit(), 10.0);
    c.set_line_dash(&[2.0, -1.0]).unwrap(); // ignored
    assert_eq!(c.get_line_dash(), &[6.0, 6.0]);
}

// =============================================================================
// 6. Clipping (nested intersection + save/restore + evenodd)
// =============================================================================

#[test]
fn clipping_intersection_save_restore_and_evenodd() {
    let mut c = Canvas2d::new(30, 30, CanvasLimits::default()).unwrap();
    c.save().unwrap();
    // Clip 1: [4..20, 4..20]
    c.begin_path();
    c.rect(4.0, 4.0, 16.0, 16.0);
    c.clip(FillRule::NonZero).unwrap();
    // Clip 2: [10..26, 10..26] -> intersection is [10..20, 10..20]
    c.begin_path();
    c.rect(10.0, 10.0, 16.0, 16.0);
    c.clip(FillRule::NonZero).unwrap();

    c.set_fill_style(rgba(255, 0, 0, 255));
    c.fill_rect(0.0, 0.0, 30.0, 30.0).unwrap();
    assert_eq!(px(&c, 15, 15), [255, 0, 0, 255]);
    assert_eq!(px(&c, 6, 6), [0, 0, 0, 0]);
    assert_eq!(px(&c, 24, 24), [0, 0, 0, 0]);

    // Restore removes clips completely.
    c.restore();
    c.set_fill_style(rgba(0, 255, 0, 255));
    c.fill_rect(0.0, 0.0, 5.0, 5.0).unwrap();
    assert_eq!(px(&c, 2, 2), [0, 255, 0, 255]);

    // EvenOdd clip punches an unpaintable hole in the center.
    c.clear();
    let mut donut = CanvasPath::new();
    donut.rect(2.0, 2.0, 26.0, 26.0);
    donut.rect(10.0, 10.0, 10.0, 10.0);
    c.clip_path(&donut, FillRule::EvenOdd).unwrap();
    c.fill_rect(0.0, 0.0, 30.0, 30.0).unwrap();
    assert_eq!(px(&c, 5, 5), [0, 255, 0, 255]);
    assert_eq!(px(&c, 15, 15), [0, 0, 0, 0]);
}

// =============================================================================
// 7. CSS Colors, Linear/Radial/Conic Gradients & Patterns
// =============================================================================

#[test]
fn css_colors_gradients_and_patterns() {
    // CSS color parsing & invalid rejection.
    assert_eq!(parse_css_color("#ff0000"), Some(rgba(255, 0, 0, 255)));
    assert_eq!(
        parse_css_color("rgb(10, 20, 30)"),
        Some(rgba(10, 20, 30, 255))
    );
    assert_eq!(
        parse_css_color("rgba(0, 255, 0, 0.5)"),
        Some(rgba(0, 255, 0, 128))
    );
    assert_eq!(parse_css_color("transparent"), Some(rgba(0, 0, 0, 0)));
    assert_eq!(parse_css_color("not-a-color"), None);
    assert_eq!(parse_css_color(""), None);

    let mut c = Canvas2d::new(40, 40, CanvasLimits::default()).unwrap();
    assert!(c.set_fill_style_css("#00ff00"));
    assert!(!c.set_fill_style_css("bogus-color"));
    assert_eq!(c.fill_style(), &CanvasPaint::Color(rgba(0, 255, 0, 255)));

    // LinearGradient: (0,0)->(20,0) red to blue; midpoint x=10 is ~[128, 0, 128, 255].
    let mut lg = Canvas2d::create_linear_gradient(0.0, 0.0, 20.0, 0.0).unwrap();
    lg.add_color_stop(0.0, rgba(255, 0, 0, 255)).unwrap();
    lg.add_color_stop(1.0, rgba(0, 0, 255, 255)).unwrap();
    c.set_fill_style(lg);
    c.fill_rect(0.0, 0.0, 20.0, 10.0).unwrap();
    assert_px_approx(&c, 0, 5, [249, 0, 6, 255], 4);
    assert_px_approx(&c, 10, 5, [121, 0, 134, 255], 8);
    assert_px_approx(&c, 19, 5, [6, 0, 249, 255], 4);

    // RadialGradient: concentric (20, 20, 0) -> (20, 20, 10) white to black.
    c.clear();
    let mut rg = Canvas2d::create_radial_gradient(20.0, 20.0, 0.0, 20.0, 20.0, 10.0).unwrap();
    rg.add_color_stop(0.0, rgba(255, 255, 255, 255)).unwrap();
    rg.add_color_stop(1.0, rgba(0, 0, 0, 255)).unwrap();
    c.set_fill_style(rg);
    c.fill_rect(0.0, 0.0, 40.0, 40.0).unwrap();
    assert!(px(&c, 20, 20)[0] > 230); // near center -> white
    assert_px_approx(&c, 25, 20, [115, 115, 115, 255], 20); // midway -> gray
    assert_eq!(px(&c, 35, 20), [0, 0, 0, 255]); // outside r1 -> clamped black

    // ConicGradient: center (20, 20), start 0 rad (+x), hard stops per quadrant.
    c.clear();
    let mut cg = Canvas2d::create_conic_gradient(0.0, 20.0, 20.0).unwrap();
    cg.add_color_stop(0.0, rgba(255, 0, 0, 255)).unwrap();
    cg.add_color_stop(0.5, rgba(255, 0, 0, 255)).unwrap();
    cg.add_color_stop(0.5, rgba(0, 0, 255, 255)).unwrap();
    cg.add_color_stop(1.0, rgba(0, 0, 255, 255)).unwrap();
    c.set_fill_style(cg);
    c.fill_rect(0.0, 0.0, 40.0, 40.0).unwrap();
    assert_eq!(px(&c, 20, 30), [255, 0, 0, 255]); // angle +PI/2 -> t=0.25 -> red
    assert_eq!(px(&c, 20, 10), [0, 0, 255, 255]); // angle -PI/2 -> t=0.75 -> blue

    // Patterns: Repeat, RepeatX, RepeatY, NoRepeat + pattern transform.
    let img = make_2x2_image();
    c.clear();
    c.set_image_smoothing_enabled(false);
    let pat_rep = Canvas2d::create_pattern(Arc::clone(&img), "repeat").unwrap();
    c.set_fill_style(pat_rep);
    c.fill_rect(0.0, 0.0, 6.0, 6.0).unwrap();
    assert_eq!(px(&c, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&c, 2, 0), [255, 0, 0, 255]); // tiled horizontally
    assert_eq!(px(&c, 3, 2), [0, 255, 0, 255]); // tiled both ways
    assert_eq!(px(&c, 2, 3), [0, 0, 255, 255]);

    c.clear();
    let mut pat_no = Canvas2d::create_pattern(Arc::clone(&img), "no-repeat").unwrap();
    pat_no.set_transform(Affine2D::scale(2.0, 2.0));
    c.set_fill_style(pat_no);
    c.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();
    assert_eq!(px(&c, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&c, 1, 1), [255, 0, 0, 255]); // 2x scaled red texel
    assert_eq!(px(&c, 2, 0), [0, 255, 0, 255]);
    assert_eq!(px(&c, 5, 5), [0, 0, 0, 0]); // outside no-repeat pattern

    // Negative tests for gradients & patterns.
    assert_eq!(
        LinearGradient::new(f64::NAN, 0.0, 1.0, 1.0).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        RadialGradient::new(0.0, 0.0, -1.0, 0.0, 0.0, 5.0).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        ConicGradient::new(f64::INFINITY, 0.0, 0.0).unwrap_err(),
        CanvasError::InvalidArgument
    );
    let mut g = LinearGradient::new(0.0, 0.0, 10.0, 0.0).unwrap();
    assert_eq!(
        g.add_color_stop(-0.1, rgba(0, 0, 0, 255)).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        g.add_color_stop(1.1, rgba(0, 0, 0, 255)).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        g.add_color_stop(f32::NAN, rgba(0, 0, 0, 255)).unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        Canvas2d::create_pattern(img, "invalid-repeat").unwrap_err(),
        CanvasError::InvalidArgument
    );
    assert_eq!(
        CanvasPattern::new(make_2x2_image(), PatternRepeat::RepeatX).repeat,
        PatternRepeat::RepeatX
    );
}

// =============================================================================
// 8. Compositing (all 26 modes + globalAlpha) & Shadows
// =============================================================================

#[test]
fn compositing_all_26_modes_and_global_alpha() {
    // Verify name parsing round-trip for every single one of the 26 modes.
    assert_eq!(CompositeOp::ALL.len(), 26);
    for op in CompositeOp::ALL {
        assert_eq!(CompositeOp::from_name(op.as_str()), Some(op));
    }

    // Helper: draw opaque dst on [0..10, 0..10], then src on [5..15, 0..10] with `op`.
    let run_op = |op: CompositeOp, dst_col: Srgba, src_col: Srgba| -> Canvas2d {
        let mut c = Canvas2d::new(16, 10, CanvasLimits::default()).unwrap();
        c.set_fill_style(dst_col);
        c.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();
        c.set_global_composite_operation(op);
        c.set_fill_style(src_col);
        c.fill_rect(5.0, 0.0, 10.0, 10.0).unwrap();
        c
    };

    let red = rgba(255, 0, 0, 255);
    let blue = rgba(0, 0, 255, 255);

    // Porter-Duff checks across 3 regions: dst-only (2,5), overlap (7,5), src-only (12,5).
    let so = run_op(CompositeOp::SourceOver, red, blue);
    assert_eq!(px(&so, 2, 5), [255, 0, 0, 255]);
    assert_eq!(px(&so, 7, 5), [0, 0, 255, 255]);
    assert_eq!(px(&so, 12, 5), [0, 0, 255, 255]);

    let si = run_op(CompositeOp::SourceIn, red, blue);
    assert_eq!(px(&si, 2, 5), [0, 0, 0, 0]); // unbounded clears dst-only
    assert_eq!(px(&si, 7, 5), [0, 0, 255, 255]);
    assert_eq!(px(&si, 12, 5), [0, 0, 0, 0]);

    let sout = run_op(CompositeOp::SourceOut, red, blue);
    assert_eq!(px(&sout, 2, 5), [0, 0, 0, 0]);
    assert_eq!(px(&sout, 7, 5), [0, 0, 0, 0]);
    assert_eq!(px(&sout, 12, 5), [0, 0, 255, 255]);

    let satop = run_op(CompositeOp::SourceAtop, red, blue);
    assert_eq!(px(&satop, 2, 5), [255, 0, 0, 255]);
    assert_eq!(px(&satop, 7, 5), [0, 0, 255, 255]);
    assert_eq!(px(&satop, 12, 5), [0, 0, 0, 0]);

    let do_ = run_op(CompositeOp::DestinationOver, red, blue);
    assert_eq!(px(&do_, 2, 5), [255, 0, 0, 255]);
    assert_eq!(px(&do_, 7, 5), [255, 0, 0, 255]);
    assert_eq!(px(&do_, 12, 5), [0, 0, 255, 255]);

    let din = run_op(CompositeOp::DestinationIn, red, blue);
    assert_eq!(px(&din, 2, 5), [0, 0, 0, 0]);
    assert_eq!(px(&din, 7, 5), [255, 0, 0, 255]);
    assert_eq!(px(&din, 12, 5), [0, 0, 0, 0]);

    let dout = run_op(CompositeOp::DestinationOut, red, blue);
    assert_eq!(px(&dout, 2, 5), [255, 0, 0, 255]);
    assert_eq!(px(&dout, 7, 5), [0, 0, 0, 0]);
    assert_eq!(px(&dout, 12, 5), [0, 0, 0, 0]);

    let datop = run_op(CompositeOp::DestinationAtop, red, blue);
    assert_eq!(px(&datop, 2, 5), [0, 0, 0, 0]);
    assert_eq!(px(&datop, 7, 5), [255, 0, 0, 255]);
    assert_eq!(px(&datop, 12, 5), [0, 0, 255, 255]);

    let lighter = run_op(CompositeOp::Lighter, red, blue);
    assert_eq!(px(&lighter, 7, 5), [255, 0, 255, 255]);

    let copy = run_op(CompositeOp::Copy, red, blue);
    assert_eq!(px(&copy, 2, 5), [0, 0, 0, 0]);
    assert_eq!(px(&copy, 7, 5), [0, 0, 255, 255]);
    assert_eq!(px(&copy, 12, 5), [0, 0, 255, 255]);

    let xor = run_op(CompositeOp::Xor, red, blue);
    assert_eq!(px(&xor, 2, 5), [255, 0, 0, 255]);
    assert_eq!(px(&xor, 7, 5), [0, 0, 0, 0]);
    assert_eq!(px(&xor, 12, 5), [0, 0, 255, 255]);

    // Blend mode analytical checks with mid-tone colors dst=(204, 102, 51), src=(128, 204, 153).
    let d = rgba(204, 102, 51, 255); // (0.8, 0.4, 0.2)
    let s = rgba(128, 204, 153, 255); // (0.5, 0.8, 0.6)
    let mult = run_op(CompositeOp::Multiply, d, s);
    assert_px_approx(&mult, 7, 5, [102, 82, 31, 255], 2);
    let scr = run_op(CompositeOp::Screen, d, s);
    assert_px_approx(&scr, 7, 5, [230, 224, 173, 255], 2);
    let diff = run_op(CompositeOp::Difference, d, s);
    assert_px_approx(&diff, 7, 5, [76, 102, 102, 255], 2);
    let dark = run_op(CompositeOp::Darken, d, s);
    assert_eq!(px(&dark, 7, 5), [128, 102, 51, 255]);
    let light = run_op(CompositeOp::Lighten, d, s);
    assert_eq!(px(&light, 7, 5), [204, 204, 153, 255]);

    // Exercise every remaining blend mode and verify finite opaque output.
    for op in [
        CompositeOp::Overlay,
        CompositeOp::ColorDodge,
        CompositeOp::ColorBurn,
        CompositeOp::HardLight,
        CompositeOp::SoftLight,
        CompositeOp::Exclusion,
        CompositeOp::Hue,
        CompositeOp::Saturation,
        CompositeOp::Color,
        CompositeOp::Luminosity,
    ] {
        let out = run_op(op, d, s);
        assert_eq!(px(&out, 7, 5)[3], 255);
    }

    // globalAlpha blending & negative invalid alpha ignored.
    let mut c = Canvas2d::new(10, 10, CanvasLimits::default()).unwrap();
    c.set_fill_style(rgba(255, 0, 0, 255));
    c.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();
    c.set_global_alpha(0.5);
    c.set_global_alpha(-0.5);
    c.set_global_alpha(1.5);
    c.set_global_alpha(f32::NAN);
    assert_eq!(c.global_alpha(), 0.5);
    c.set_fill_style(rgba(0, 0, 255, 255));
    c.fill_rect(0.0, 0.0, 10.0, 10.0).unwrap();
    assert_px_approx(&c, 5, 5, [128, 0, 128, 255], 2);
}

#[test]
fn shadows_offset_blur_and_negative_inputs() {
    let mut c = Canvas2d::new(40, 40, CanvasLimits::default()).unwrap();
    c.set_shadow_color(rgba(0, 0, 0, 255));
    c.set_shadow_offset_x(10.0);
    c.set_shadow_offset_y(5.0);
    c.set_shadow_blur(0.0);
    c.set_fill_style(rgba(255, 0, 0, 255));
    c.fill_rect(5.0, 5.0, 8.0, 8.0).unwrap();

    // Original shape at (5..13, 5..13) is red; sharp shadow at (15..23, 10..18) is black.
    assert_eq!(px(&c, 7, 7), [255, 0, 0, 255]);
    assert_eq!(px(&c, 18, 13), [0, 0, 0, 255]);
    assert_eq!(px(&c, 35, 35), [0, 0, 0, 0]);

    // Blurred shadow spreads alpha smoothly beyond the rect edge.
    c.clear();
    c.set_shadow_offset_x(0.0);
    c.set_shadow_offset_y(0.0);
    c.set_shadow_blur(6.0);
    c.set_shadow_color(rgba(0, 0, 255, 255));
    c.fill_rect(16.0, 16.0, 8.0, 8.0).unwrap();
    let near_alpha = px(&c, 15, 20)[3];
    let mid_alpha = px(&c, 13, 20)[3];
    let far_alpha = px(&c, 10, 20)[3];
    assert!(near_alpha > mid_alpha && mid_alpha > far_alpha && near_alpha > 40);
    assert_eq!(px(&c, 15, 20)[2], 255); // blue shadow tint

    // Negative / NaN shadowBlur ignored.
    c.set_shadow_blur(-3.0);
    c.set_shadow_blur(f64::NAN);
    assert_eq!(c.shadow_blur(), 6.0);
}

// =============================================================================
// 9. drawImage, ImageBitmapData, get/putImageData, PNG export
// =============================================================================

#[test]
fn draw_image_smoothing_subrect_and_image_bitmap() {
    let img = make_2x2_image();
    let mut c = Canvas2d::new(20, 20, CanvasLimits::default()).unwrap();

    // 3-arg drawImage.
    c.draw_image(&img, 2.0, 3.0).unwrap();
    assert_eq!(px(&c, 2, 3), [255, 0, 0, 255]);
    assert_eq!(px(&c, 3, 3), [0, 255, 0, 255]);
    assert_eq!(px(&c, 2, 4), [0, 0, 255, 255]);
    assert_eq!(px(&c, 3, 4), [255, 255, 255, 255]);

    // 5-arg drawImage scaled with smoothing disabled (nearest) vs enabled (bilinear).
    c.clear();
    c.set_image_smoothing_enabled(false);
    c.draw_image_scaled(&img, 0.0, 0.0, 8.0, 8.0).unwrap();
    assert_eq!(px(&c, 3, 3), [255, 0, 0, 255]);
    assert_eq!(px(&c, 4, 3), [0, 255, 0, 255]);

    c.clear();
    c.set_image_smoothing_enabled(true);
    c.draw_image_scaled(&img, 0.0, 0.0, 8.0, 8.0).unwrap();
    let blended = px(&c, 3, 1);
    assert!(blended[0] > 0 && blended[1] > 0); // bilinear blend between red and green

    // 9-arg subrect drawing only the bottom-right white texel (1,1,1,1) into (10,10,4,4).
    c.clear();
    c.set_image_smoothing_enabled(false);
    c.draw_image_subrect(&img, (1.0, 1.0, 1.0, 1.0), (10.0, 10.0, 4.0, 4.0))
        .unwrap();
    assert_eq!(px(&c, 10, 10), [255, 255, 255, 255]);
    assert_eq!(px(&c, 13, 13), [255, 255, 255, 255]);
    assert_eq!(px(&c, 9, 10), [0, 0, 0, 0]);

    // Canvas self-draw copies (10..14, 10..14) to (0..4, 0..4).
    c.draw_canvas_self((10.0, 10.0, 4.0, 4.0), (0.0, 0.0, 4.0, 4.0))
        .unwrap();
    assert_eq!(px(&c, 1, 1), [255, 255, 255, 255]);

    // ImageBitmapData flipY + resize + premultiply.
    let opts = ImageBitmapOptions {
        crop: None,
        orientation: ImageOrientation::FlipY,
        premultiply_alpha: PremultiplyAlpha::None,
        resize_width: Some(4),
        resize_height: Some(4),
        resize_quality: ResizeQuality::Pixelated,
    };
    let bm = ImageBitmapData::from_image(&img, opts, RasterLimits::default()).unwrap();
    assert_eq!((bm.width(), bm.height()), (4, 4));
    c.clear();
    c.draw_bitmap(&bm, (0.0, 0.0, 4.0, 4.0), (0.0, 0.0, 4.0, 4.0))
        .unwrap();
    // FlipY moves bottom-left Blue (0,1) to top-left (0,0).
    assert_eq!(px(&c, 0, 0), [0, 0, 255, 255]);
}

#[test]
fn image_data_round_trip_dirty_rect_and_png_export() {
    let mut c = Canvas2d::new(10, 10, CanvasLimits::default()).unwrap();
    let mut id = c.create_image_data(4, 4).unwrap();
    assert_eq!(id.data().len(), 64);

    // Fill with a known semi-transparent color (200, 100, 50, 128) and opaque pixel.
    for p in id.data_mut().chunks_exact_mut(4) {
        p.copy_from_slice(&[200, 100, 50, 128]);
    }
    id.data_mut()[0..4].copy_from_slice(&[10, 20, 30, 255]);

    // putImageData bypasses CTM, clip and globalAlpha!
    c.translate(50.0, 50.0);
    c.set_global_alpha(0.1);
    c.begin_path();
    c.rect(0.0, 0.0, 1.0, 1.0);
    c.clip(FillRule::NonZero).unwrap();
    c.put_image_data(&id, 2, 2, None).unwrap();

    let read = c.get_image_data(2, 2, 4, 4).unwrap();
    assert_eq!(&read.data()[0..4], &[10, 20, 30, 255]);
    // Premul round-trip of semi-transparent color within ±2 quantization error.
    let p1 = &read.data()[4..8];
    assert!(approx_eq(p1[0], 200, 2));
    assert!(approx_eq(p1[1], 100, 2));
    assert!(approx_eq(p1[2], 50, 2));
    assert_eq!(p1[3], 128);

    // Out-of-bounds readback returns transparent black.
    let oob = c.get_image_data(-2, -2, 3, 3).unwrap();
    assert_eq!(&oob.data()[0..4], &[0, 0, 0, 0]);

    // Dirty rect restricts written pixels.
    c.clear();
    c.put_image_data(&id, 1, 1, Some((1, 1, 2, 2))).unwrap();
    assert_eq!(px(&c, 1, 1), [0, 0, 0, 0]); // outside dirty rect
    assert_eq!(px(&c, 2, 2)[3], 128); // inside dirty rect (dx+1, dy+1)
    assert_eq!(px(&c, 4, 4), [0, 0, 0, 0]); // outside dirty rect

    // Straight <-> premultiplied byte conversion helpers & PNG export.
    let straight = vec![200, 100, 50, 255, 255, 0, 0, 0];
    let premul = premultiply_rgba_bytes(&straight).unwrap();
    assert_eq!(premul, vec![200, 100, 50, 255, 0, 0, 0, 0]);
    let back = unpremultiply_rgba_bytes(&premul).unwrap();
    assert_eq!(back, vec![200, 100, 50, 255, 0, 0, 0, 0]);
    assert_eq!(
        premultiply_rgba_bytes(&[1, 2, 3]).unwrap_err(),
        CanvasError::InvalidImageData
    );
    assert_eq!(
        unpremultiply_rgba_bytes(&[1, 2, 3]).unwrap_err(),
        CanvasError::InvalidImageData
    );

    let png = c.encode_png(1024 * 1024).unwrap().unwrap();
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");

    // Negative tests for ImageData.
    assert_eq!(
        c.get_image_data(0, 0, 0, 4).unwrap_err(),
        CanvasError::InvalidImageData
    );
    assert_eq!(
        ImageData::new(0, 4, RasterLimits::default()).unwrap_err(),
        CanvasError::InvalidImageData
    );
    assert_eq!(
        ImageData::from_rgba(2, 2, vec![0; 12], RasterLimits::default()).unwrap_err(),
        CanvasError::InvalidImageData
    );
    assert_eq!(
        c.put_image_data_bytes(&[0; 12], 2, 2, 0, 0, None)
            .unwrap_err(),
        CanvasError::InvalidImageData
    );
}

// =============================================================================
// 10. Hit testing: isPointInPath & isPointInStroke
// =============================================================================

#[test]
fn hit_testing_path_and_stroke() {
    let mut c = Canvas2d::new(50, 50, CanvasLimits::default()).unwrap();
    c.begin_path();
    c.rect(5.0, 5.0, 20.0, 20.0);
    c.rect(10.0, 10.0, 10.0, 10.0);

    assert!(c.is_point_in_path(7.0, 7.0, FillRule::NonZero));
    assert!(c.is_point_in_path(15.0, 15.0, FillRule::NonZero));
    assert!(!c.is_point_in_path(15.0, 15.0, FillRule::EvenOdd));
    assert!(!c.is_point_in_path(40.0, 40.0, FillRule::NonZero));
    assert!(!c.is_point_in_path(f64::NAN, 7.0, FillRule::NonZero));

    // Path2D hit test uses active CTM.
    let mut box_path = CanvasPath::new();
    box_path.rect(0.0, 0.0, 10.0, 10.0);
    c.translate(20.0, 20.0);
    assert!(c.is_point_in_path_with(&box_path, 25.0, 25.0, FillRule::NonZero));
    assert!(!c.is_point_in_path_with(&box_path, 5.0, 5.0, FillRule::NonZero));

    // isPointInStroke with lineWidth and dashes.
    c.reset();
    c.set_line_width(4.0);
    c.set_line_dash(&[10.0, 10.0]).unwrap();
    c.begin_path();
    c.move_to(0.0, 20.0);
    c.line_to(40.0, 20.0);
    assert!(c.is_point_in_stroke(5.0, 21.0)); // inside first dash [0..10]
    assert!(!c.is_point_in_stroke(15.0, 20.0)); // inside gap [10..20]
    assert!(c.is_point_in_stroke(25.0, 19.0)); // inside second dash [20..30]
    assert!(!c.is_point_in_stroke(5.0, 25.0)); // outside half-width 2
    assert!(!c.is_point_in_stroke(f64::INFINITY, 20.0));

    // Standalone CanvasPath::is_point_in_stroke.
    let mut seg = CanvasPath::new();
    seg.move_to(0.0, 0.0);
    seg.line_to(20.0, 0.0);
    let style = StrokeStyle {
        line_width: 6.0,
        ..StrokeStyle::default()
    };
    assert!(seg.is_point_in_stroke(10.0, 2.5, &style));
    assert!(!seg.is_point_in_stroke(10.0, 4.0, &style));
}

// =============================================================================
// 11. Text: font/letterSpacing parsing, measureText, fillText, strokeText
// =============================================================================

#[test]
fn text_font_parsing_metrics_fill_stroke_and_max_width() {
    // CSS font shorthand parser.
    let f = parse_canvas_font("italic bold 20px sans-serif").expect("valid font");
    assert!(f.italic);
    assert_eq!(f.weight, 700.0);
    assert_eq!(f.size_px, 20.0);
    assert_eq!(f.families, vec!["sans-serif".to_owned()]);

    let f_pt = parse_canvas_font("12pt \"Rustic Test\", serif").expect("pt font");
    assert!((f_pt.size_px - 16.0).abs() < 1e-6);
    assert_eq!(
        f_pt.families,
        vec!["Rustic Test".to_owned(), "serif".to_owned()]
    );

    // Invalid font strings are rejected.
    assert!(parse_canvas_font("inherit").is_none());
    assert!(parse_canvas_font("initial").is_none());
    assert!(parse_canvas_font("20px").is_none());
    assert!(parse_canvas_font("bold sans-serif").is_none());
    assert!(parse_canvas_font("16px sans-serif !important").is_none());
    assert!(parse_canvas_font("").is_none());

    // CSS letterSpacing parser.
    assert_eq!(parse_letter_spacing("4px", 16.0), Some(4.0));
    assert_eq!(parse_letter_spacing("-1.5px", 16.0), Some(-1.5));
    assert_eq!(parse_letter_spacing("0.5em", 20.0), Some(10.0));
    assert_eq!(parse_letter_spacing("normal", 16.0), None);
    assert_eq!(parse_letter_spacing("50%", 16.0), None);
    assert_eq!(parse_letter_spacing("bogus", 16.0), None);

    // measureText metrics & baseline invariants.
    let mut c = Canvas2d::new(200, 80, CanvasLimits::default()).unwrap();
    assert!(c.set_font("24px sans-serif"));
    let m_hello = c.measure_text("Hello");
    let m_longer = c.measure_text("Hello World");
    assert!(m_hello.width > 0.0);
    assert!(m_longer.width > m_hello.width);
    assert!(m_hello.font_bounding_box_ascent > 0.0);
    assert!(m_hello.actual_bounding_box_ascent > 0.0);
    assert!(m_hello.actual_bounding_box_right > 0.0);
    assert_eq!(m_hello.alphabetic_baseline, 0.0);

    // Total font box height is invariant across all 6 textBaseline values.
    let expected_height = m_hello.font_bounding_box_ascent + m_hello.font_bounding_box_descent;
    for bl in [
        TextBaseline::Top,
        TextBaseline::Hanging,
        TextBaseline::Middle,
        TextBaseline::Alphabetic,
        TextBaseline::Ideographic,
        TextBaseline::Bottom,
    ] {
        c.set_text_baseline(bl);
        let m = c.measure_text("Hello");
        let h = m.font_bounding_box_ascent + m.font_bounding_box_descent;
        assert!(
            (h - expected_height).abs() < 1e-6,
            "baseline {bl:?}: height {h} != {expected_height}"
        );
    }
    c.set_text_baseline(TextBaseline::Alphabetic);

    // textAlign & direction shift actual_bounding_box_left/right.
    c.set_text_align(TextAlign::Center);
    let m_center = c.measure_text("Hello");
    assert!(m_center.actual_bounding_box_left > 0.0);
    assert!(m_center.actual_bounding_box_right > 0.0);
    assert!(
        ((m_center.actual_bounding_box_left + m_center.actual_bounding_box_right)
            - (m_hello.actual_bounding_box_left + m_hello.actual_bounding_box_right))
            .abs()
            < 1e-6
    );

    // letterSpacing widens the measured advance.
    c.set_text_align(TextAlign::Left);
    assert!(c.set_letter_spacing_css("5px"));
    let m_spaced = c.measure_text("Hello");
    assert!(m_spaced.width > m_hello.width + 15.0);
    c.set_letter_spacing(0.0);

    // fillText renders ink; maxWidth compresses horizontal ink span.
    c.set_fill_style(rgba(255, 0, 0, 255));
    c.fill_text("HELLO", 10.0, 50.0, None).unwrap();
    let natural_bounds = ink_x_bounds(&c).expect("fillText must render visible glyphs");
    let natural_span = natural_bounds.1 - natural_bounds.0;
    assert!(natural_span > 20);

    c.clear();
    c.fill_text("HELLO", 10.0, 50.0, Some(25.0)).unwrap();
    let compressed_bounds = ink_x_bounds(&c).expect("compressed fillText must render glyphs");
    let compressed_span = compressed_bounds.1 - compressed_bounds.0;
    assert!(
        compressed_span < natural_span && compressed_span <= 27,
        "expected compressed span <= 27 and < {natural_span}, got {compressed_span}"
    );

    // strokeText renders visible outline pixels.
    c.clear();
    c.set_stroke_style(rgba(0, 0, 255, 255));
    c.set_line_width(2.0);
    c.stroke_text("HELLO", 10.0, 50.0, None).unwrap();
    assert!(count_opaque_pixels(&c) > 20);

    // Non-finite coords and non-positive maxWidth draw nothing.
    c.clear();
    c.fill_text("HELLO", f64::NAN, 50.0, None).unwrap();
    c.fill_text("HELLO", 10.0, 50.0, Some(0.0)).unwrap();
    c.fill_text("HELLO", 10.0, 50.0, Some(-10.0)).unwrap();
    c.fill_text("HELLO", 10.0, 50.0, Some(f64::NAN)).unwrap();
    assert_eq!(count_opaque_pixels(&c), 0);

    // RTL direction flips Start/End text alignment.
    c.set_direction(TextDirection::Rtl);
    c.set_text_align(TextAlign::Start);
    let m_rtl_start = c.measure_text("Hello");
    c.set_text_align(TextAlign::End);
    let m_rtl_end = c.measure_text("Hello");
    assert!(m_rtl_start.actual_bounding_box_left > m_rtl_end.actual_bounding_box_left);

    // Empty FontDatabase fallback returns finite positive advance metrics without panicking.
    let empty_fonts = Arc::new(rustic_text::FontDatabase::new());
    let mut c_empty = Canvas2d::with_fonts(40, 40, CanvasLimits::default(), empty_fonts).unwrap();
    assert!(c_empty.set_font("oblique small-caps 800 16px serif"));
    let m_fb = c_empty.measure_text("ABCD");
    assert!(m_fb.width > 0.0 && m_fb.width.is_finite());
    assert!(m_fb.font_bounding_box_ascent > 0.0);
}

#[test]
fn extra_edge_cases_stroke_ctm_dash_limit_negative_spans_and_draw_canvas() {
    // Stroke applies active CTM to lineWidth at stroke() time even if path was built earlier.
    let mut c = Canvas2d::new(40, 40, CanvasLimits::default()).unwrap();
    c.set_stroke_style(rgba(255, 0, 0, 255));
    c.set_line_width(2.0);
    c.begin_path();
    c.move_to(5.0, 20.0);
    c.line_to(35.0, 20.0);
    c.scale(1.0, 4.0); // scales vertical lineWidth from 2 -> 8 (half-width 4 around y=20)
    c.stroke().unwrap();
    assert_eq!(px(&c, 20, 17), [255, 0, 0, 255]);
    assert_eq!(px(&c, 20, 22), [255, 0, 0, 255]);
    assert_eq!(px(&c, 20, 14), [0, 0, 0, 0]);

    // Dash segment budget limit is enforced atomically.
    let small_dash = CanvasLimits {
        max_dash_segments: 4,
        ..CanvasLimits::default()
    };
    let mut c_dash = Canvas2d::new(10, 10, small_dash).unwrap();
    c_dash.set_line_dash(&[1.0, 2.0]).unwrap();
    assert_eq!(
        c_dash.set_line_dash(&[1.0, 2.0, 3.0]).unwrap_err(), // odd length 3 -> doubled to 6 > 4
        CanvasError::MemoryLimit
    );
    assert_eq!(c_dash.get_line_dash(), &[1.0, 2.0]);

    // Negative getImageData span & negative putImageData dirty rect normalize per spec.
    let mut src = Canvas2d::new(10, 10, CanvasLimits::default()).unwrap();
    src.set_fill_style(rgba(0, 255, 0, 255));
    src.fill_rect(2.0, 2.0, 4.0, 4.0).unwrap();
    let neg_read = src.get_image_data(6, 6, -4, -4).unwrap();
    assert_eq!((neg_read.width(), neg_read.height()), (4, 4));
    assert_eq!(&neg_read.data()[0..4], &[0, 255, 0, 255]);

    let mut dst = Canvas2d::new(10, 10, CanvasLimits::default()).unwrap();
    // Negative dirty rect (4, 4, -2, -2) covers [2..4, 2..4] of ImageData -> canvas (2..4, 2..4).
    dst.put_image_data(&neg_read, 0, 0, Some((4, 4, -2, -2)))
        .unwrap();
    assert_eq!(px(&dst, 1, 1), [0, 0, 0, 0]);
    assert_eq!(px(&dst, 2, 2), [0, 255, 0, 255]);
    assert_eq!(px(&dst, 3, 3), [0, 255, 0, 255]);
    assert_eq!(px(&dst, 4, 4), [0, 0, 0, 0]);

    // draw_canvas copies one canvas onto another and ignores zero-sized source cleanly.
    let mut dst2 = Canvas2d::new(10, 10, CanvasLimits::default()).unwrap();
    dst2.draw_canvas(&src, (2.0, 2.0, 4.0, 4.0), (0.0, 0.0, 4.0, 4.0))
        .unwrap();
    assert_eq!(px(&dst2, 1, 1), [0, 255, 0, 255]);
    let empty_src = Canvas2d::new(0, 0, CanvasLimits::default()).unwrap();
    dst2.draw_canvas(&empty_src, (0.0, 0.0, 1.0, 1.0), (0.0, 0.0, 4.0, 4.0))
        .unwrap();
    assert_eq!(px(&dst2, 1, 1), [0, 255, 0, 255]);
}
