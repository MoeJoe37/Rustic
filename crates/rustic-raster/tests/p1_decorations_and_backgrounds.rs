//! Integration tests for P1 `render.decorations` (dashed, dotted, double,
//! groove, ridge borders & outlines; wavy, dotted, dashed, double text
//! decorations) and `render.background_images` (CSS Backgrounds Level 3
//! `url()` images with size, position, repeat, origin, clip, attachment,
//! multi-layer stacking, and missing-URL fallback).

use rustic_base::CancellationToken;
use rustic_layout::{BlockLayout, BoxTree, CssSize, DeviceScale, LayoutLimits};
use rustic_paint::{DisplayList, Image, PaintLimits, PaintResources, Srgba};
use rustic_raster::{RasterLimits, Surface, rasterize};
use std::sync::Arc;

mod common;

const RESET: &str = "html, body { margin: 0 } ";

fn rgb(r: u8, g: u8, b: u8) -> Srgba {
    Srgba { r, g, b, a: 255 }
}

fn solid_image(width: u32, height: u32, color: Srgba) -> Arc<Image> {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        pixels.extend_from_slice(&[color.r, color.g, color.b, color.a]);
    }
    Arc::new(Image::new(width, height, pixels).expect("valid solid image"))
}

/// 40×40 four-quadrant image:
/// top-left = red, top-right = green, bottom-left = blue, bottom-right = yellow.
fn quadrant_image() -> Arc<Image> {
    let size = 40u32;
    let half = size / 2;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let c = match (x < half, y < half) {
                (true, true) => [255, 0, 0, 255],
                (false, true) => [0, 255, 0, 255],
                (true, false) => [0, 0, 255, 255],
                (false, false) => [255, 255, 0, 255],
            };
            pixels.extend_from_slice(&c);
        }
    }
    Arc::new(Image::new(size, size, pixels).expect("valid 40x40 quadrant image"))
}

fn render_with(
    html: &str,
    css: &str,
    width: f64,
    height: f64,
    resources: &PaintResources<'_>,
) -> Surface {
    let (doc, styles) = common::page(html, css);
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let viewport = CssSize::new(width, height).unwrap();
    let layout = match resources.fonts {
        Some(fonts) => BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default(),
            fonts,
            &CancellationToken::default(),
        )
        .unwrap(),
        None => BlockLayout::compute(
            &tree,
            viewport,
            LayoutLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap(),
    };
    let list = DisplayList::build_with_resources(
        &doc,
        &tree,
        &layout,
        viewport,
        resources,
        PaintLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    rasterize(
        &list,
        DeviceScale::new(1.0).unwrap(),
        RasterLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap()
}

fn render_plain(html: &str, css: &str, width: f64, height: f64) -> Surface {
    render_with(html, css, width, height, &PaintResources::default())
}

fn is_red(p: Srgba) -> bool {
    p.r > 180 && p.g < 100 && p.b < 100
}

fn is_blue(p: Srgba) -> bool {
    p.b > 180 && p.r < 100 && p.g < 100
}

fn is_white(p: Srgba) -> bool {
    p == Srgba::WHITE
}

// ---------------------------------------------------------------------------
// render.decorations: Borders
// ---------------------------------------------------------------------------

#[test]
fn dashed_border_paints_alternating_dashes_and_gaps() {
    let surface = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 40px; height: 40px; border: 4px dashed red }}"),
        60.0,
        60.0,
    );
    // Border box is (0, 0)..(48, 48); top edge is y = 0..4, left edge is x = 0..4.
    let top_row: Vec<Srgba> = (0..48).map(|x| surface.pixel(x, 2).unwrap()).collect();
    let top_red = top_row.iter().filter(|&&p| is_red(p)).count();
    let top_white = top_row.iter().filter(|&&p| is_white(p)).count();
    assert!(
        top_red > 10,
        "expected red dashes on top edge, got {top_red}"
    );
    assert!(
        top_white > 5,
        "expected unpainted gaps on top dashed edge, got {top_white}"
    );
    // Right and left vertical edges must also have both dashes and gaps.
    let left_col: Vec<Srgba> = (4..44).map(|y| surface.pixel(2, y).unwrap()).collect();
    assert!(
        left_col.iter().any(|&p| is_red(p)),
        "left edge needs dashes"
    );
    assert!(
        left_col.iter().any(|&p| is_white(p)),
        "left edge needs gaps"
    );
    // Center interior remains untouched white.
    assert_eq!(surface.pixel(24, 24), Some(Srgba::WHITE));
}

#[test]
fn dotted_border_paints_repeating_dots_distinct_from_dashed_and_solid() {
    let dotted = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 40px; height: 40px; border: 4px dotted blue }}"),
        60.0,
        60.0,
    );
    let dashed = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 40px; height: 40px; border: 4px dashed blue }}"),
        60.0,
        60.0,
    );
    let solid = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 40px; height: 40px; border: 4px solid blue }}"),
        60.0,
        60.0,
    );
    let top_row: Vec<Srgba> = (0..48).map(|x| dotted.pixel(x, 2).unwrap()).collect();
    let blue_count = top_row.iter().filter(|&&p| is_blue(p)).count();
    let white_count = top_row.iter().filter(|&&p| is_white(p)).count();
    assert!(
        blue_count >= 12,
        "expected multiple blue dots, got {blue_count}"
    );
    assert!(
        white_count >= 12,
        "expected clear gaps between dots, got {white_count}"
    );
    // Vertical side also has dots and gaps.
    let right_col: Vec<Srgba> = (4..44).map(|y| dotted.pixel(46, y).unwrap()).collect();
    assert!(right_col.iter().any(|&p| is_blue(p)));
    assert!(right_col.iter().any(|&p| is_white(p)));
    // Distinct from solid and dashed.
    assert_ne!(dotted.premultiplied(), solid.premultiplied());
    assert_ne!(dotted.premultiplied(), dashed.premultiplied());
}

#[test]
fn double_border_paints_two_strokes_with_gap_and_collapses_below_3px() {
    let double = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 20px; height: 20px; border: 6px double red }}"),
        40.0,
        40.0,
    );
    // Top border is y = 0..6: outer stroke y = 0..2, gap y = 2..4, inner stroke y = 4..6.
    assert_eq!(double.pixel(16, 0), Some(rgb(255, 0, 0)));
    assert_eq!(double.pixel(16, 1), Some(rgb(255, 0, 0)));
    assert_eq!(double.pixel(16, 2), Some(Srgba::WHITE));
    assert_eq!(double.pixel(16, 3), Some(Srgba::WHITE));
    assert_eq!(double.pixel(16, 4), Some(rgb(255, 0, 0)));
    assert_eq!(double.pixel(16, 5), Some(rgb(255, 0, 0)));
    // Left border is x = 0..6: outer stroke x = 0..2, gap x = 2..4, inner stroke x = 4..6.
    assert_eq!(double.pixel(0, 16), Some(rgb(255, 0, 0)));
    assert_eq!(double.pixel(2, 16), Some(Srgba::WHITE));
    assert_eq!(double.pixel(4, 16), Some(rgb(255, 0, 0)));

    // Below 3px thickness, `double` collapses to a single solid stroke.
    let thin_double = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 20px; height: 20px; border: 2px double red }}"),
        30.0,
        30.0,
    );
    let thin_solid = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 20px; height: 20px; border: 2px solid red }}"),
        30.0,
        30.0,
    );
    assert_eq!(thin_double.premultiplied(), thin_solid.premultiplied());
}

#[test]
fn groove_and_ridge_borders_paint_split_3d_shaded_halves() {
    let dark = rgb(0, 0, 170);
    let light = rgb(0, 0, 255);

    // Groove: top/left outer dark -> inner light; bottom/right outer light -> inner dark.
    // Border box is (0, 0)..(32, 32) with 6px borders.
    let groove = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 20px; height: 20px; border: 6px groove blue }}"),
        40.0,
        40.0,
    );
    assert_eq!(groove.pixel(16, 1), Some(dark), "groove top outer");
    assert_eq!(groove.pixel(16, 4), Some(light), "groove top inner");
    assert_eq!(groove.pixel(1, 16), Some(dark), "groove left outer");
    assert_eq!(groove.pixel(4, 16), Some(light), "groove left inner");
    assert_eq!(groove.pixel(16, 30), Some(light), "groove bottom outer");
    assert_eq!(groove.pixel(16, 27), Some(dark), "groove bottom inner");
    assert_eq!(groove.pixel(30, 16), Some(light), "groove right outer");
    assert_eq!(groove.pixel(27, 16), Some(dark), "groove right inner");

    // Ridge: exact opposite of groove.
    let ridge = render_plain(
        "<div></div>",
        &format!("{RESET} div {{ width: 20px; height: 20px; border: 6px ridge blue }}"),
        40.0,
        40.0,
    );
    assert_eq!(ridge.pixel(16, 1), Some(light), "ridge top outer");
    assert_eq!(ridge.pixel(16, 4), Some(dark), "ridge top inner");
    assert_eq!(ridge.pixel(1, 16), Some(light), "ridge left outer");
    assert_eq!(ridge.pixel(4, 16), Some(dark), "ridge left inner");
    assert_eq!(ridge.pixel(16, 30), Some(dark), "ridge bottom outer");
    assert_eq!(ridge.pixel(16, 27), Some(light), "ridge bottom inner");
    assert_eq!(ridge.pixel(30, 16), Some(dark), "ridge right outer");
    assert_eq!(ridge.pixel(27, 16), Some(light), "ridge right inner");
}

#[test]
fn rounded_styled_borders_render_non_solid_patterns() {
    let solid = render_plain(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 32px; height: 32px; border-radius: 8px; border: 6px solid blue }}"
        ),
        50.0,
        50.0,
    );
    for style in ["dashed", "dotted", "double", "groove", "ridge"] {
        let surface = render_plain(
            "<div></div>",
            &format!(
                "{RESET} div {{ width: 32px; height: 32px; border-radius: 8px; border: 6px {style} blue }}"
            ),
            50.0,
            50.0,
        );
        assert_ne!(
            surface.premultiplied(),
            solid.premultiplied(),
            "rounded {style} border should differ from solid"
        );
    }
}

// ---------------------------------------------------------------------------
// render.decorations: Outlines
// ---------------------------------------------------------------------------

#[test]
fn dashed_dotted_double_groove_and_ridge_outlines_render_distinct_patterns() {
    let render_outline = |style: &str| {
        render_plain(
            "<div></div>",
            &format!(
                "{RESET} div {{ margin: 10px; width: 40px; height: 40px; outline: 6px {style} blue }}"
            ),
            70.0,
            70.0,
        )
    };
    let solid = render_outline("solid");
    let double = render_outline("double");
    let dashed = render_outline("dashed");
    let dotted = render_outline("dotted");
    let groove = render_outline("groove");
    let ridge = render_outline("ridge");

    // Outline sits outside border box (10, 10)..(50, 50), so outer edge is (4, 4)..(56, 56).
    // Double: outer stroke y = 4..6, gap y = 6..8, inner stroke y = 8..10.
    assert_eq!(double.pixel(30, 4), Some(rgb(0, 0, 255)));
    assert_eq!(double.pixel(30, 6), Some(Srgba::WHITE));
    assert_eq!(double.pixel(30, 7), Some(Srgba::WHITE));
    assert_eq!(double.pixel(30, 8), Some(rgb(0, 0, 255)));

    // Dashed: both blue dashes and white gaps along top outline strip (y = 7).
    let dashed_top: Vec<Srgba> = (4..56).map(|x| dashed.pixel(x, 7).unwrap()).collect();
    assert!(dashed_top.iter().any(|&p| is_blue(p)));
    assert!(dashed_top.iter().any(|&p| is_white(p)));

    // Dotted: both blue dots and white gaps along top outline strip, distinct from dashed.
    let dotted_top: Vec<Srgba> = (4..56).map(|x| dotted.pixel(x, 7).unwrap()).collect();
    assert!(dotted_top.iter().any(|&p| is_blue(p)));
    assert!(dotted_top.iter().any(|&p| is_white(p)));
    assert_ne!(dotted.premultiplied(), dashed.premultiplied());

    // Groove & ridge: two distinct shades on outer vs inner halves, reversed between top and bottom.
    let dark = rgb(0, 0, 170);
    let light = rgb(0, 0, 255);
    assert_eq!(groove.pixel(30, 5), Some(dark), "groove outline top outer");
    assert_eq!(groove.pixel(30, 8), Some(light), "groove outline top inner");
    assert_eq!(
        groove.pixel(30, 54),
        Some(light),
        "groove outline bottom outer"
    );
    assert_eq!(
        groove.pixel(30, 51),
        Some(dark),
        "groove outline bottom inner"
    );

    assert_eq!(ridge.pixel(30, 5), Some(light), "ridge outline top outer");
    assert_eq!(ridge.pixel(30, 8), Some(dark), "ridge outline top inner");
    assert_eq!(
        ridge.pixel(30, 54),
        Some(dark),
        "ridge outline bottom outer"
    );
    assert_eq!(
        ridge.pixel(30, 51),
        Some(light),
        "ridge outline bottom inner"
    );

    // Every non-solid outline style is distinct from solid.
    for (name, surface) in [
        ("double", &double),
        ("dashed", &dashed),
        ("dotted", &dotted),
        ("groove", &groove),
        ("ridge", &ridge),
    ] {
        assert_ne!(
            surface.premultiplied(),
            solid.premultiplied(),
            "outline {name} should differ from solid"
        );
    }
}

// ---------------------------------------------------------------------------
// render.decorations: Text Decorations
// ---------------------------------------------------------------------------

#[test]
fn text_decoration_styles_solid_double_dashed_dotted_and_wavy_are_distinct() {
    let fonts = rustic_text::bundled::test_database();
    let resources = PaintResources::default().with_fonts(Some(&fonts));
    let render_deco = |line: &str, style: &str| {
        render_with(
            "<p>AAAAAAAA</p>",
            &format!(
                "{RESET} p {{ margin: 0; padding-top: 8px; font: 32px/40px 'Rustic Test'; \
                 color: rgba(0, 0, 0, 0); text-decoration: {line} {style} red }}"
            ),
            240.0,
            64.0,
            &resources,
        )
    };

    let solid = render_deco("underline", "solid");
    let double = render_deco("underline", "double");
    let dashed = render_deco("underline", "dashed");
    let dotted = render_deco("underline", "dotted");
    let wavy = render_deco("underline", "wavy");

    // Collect rows that contain any red decoration pixels.
    let red_rows = |s: &Surface| -> Vec<u32> {
        (0..s.height())
            .filter(|&y| (0..s.width()).any(|x| is_red(s.pixel(x, y).unwrap())))
            .collect()
    };

    let solid_rows = red_rows(&solid);
    let double_rows = red_rows(&double);
    let dashed_rows = red_rows(&dashed);
    let dotted_rows = red_rows(&dotted);
    let wavy_rows = red_rows(&wavy);

    assert!(!solid_rows.is_empty(), "solid underline must paint pixels");
    assert!(
        double_rows.len() > solid_rows.len(),
        "double underline should span two separate rows ({double_rows:?} vs {solid_rows:?})"
    );
    // Verify a non-red gap row exists between the two double lines.
    let double_min = *double_rows.first().unwrap();
    let double_max = *double_rows.last().unwrap();
    assert!(
        (double_min..=double_max).any(|y| !double_rows.contains(&y)),
        "double underline needs a clear gap row between lines: {double_rows:?}"
    );

    // Along the primary underline row, dashed and dotted must contain BOTH red and white pixels
    // inside the painted span, whereas solid is continuous.
    let primary_y = solid_rows[solid_rows.len() / 2];
    let solid_xs: Vec<u32> = (0..solid.width())
        .filter(|&x| is_red(solid.pixel(x, primary_y).unwrap()))
        .collect();
    let span_lo = *solid_xs.first().unwrap();
    let span_hi = *solid_xs.last().unwrap();
    assert_eq!(
        solid_xs.len() as u32,
        span_hi - span_lo + 1,
        "solid underline should be continuous across span"
    );

    let dashed_y = dashed_rows[dashed_rows.len() / 2];
    let dashed_gaps = (span_lo..=span_hi)
        .filter(|&x| is_white(dashed.pixel(x, dashed_y).unwrap()))
        .count();
    let dashed_ink = (span_lo..=span_hi)
        .filter(|&x| is_red(dashed.pixel(x, dashed_y).unwrap()))
        .count();
    assert!(
        dashed_ink > 20 && dashed_gaps > 10,
        "dashed needs ink and gaps"
    );

    let dotted_y = dotted_rows[dotted_rows.len() / 2];
    let dotted_gaps = (span_lo..=span_hi)
        .filter(|&x| is_white(dotted.pixel(x, dotted_y).unwrap()))
        .count();
    let dotted_ink = (span_lo..=span_hi)
        .filter(|&x| is_red(dotted.pixel(x, dotted_y).unwrap()))
        .count();
    assert!(
        dotted_ink > 15 && dotted_gaps > 15,
        "dotted needs dots and gaps"
    );

    // Wavy underline must oscillate vertically across multiple rows: top peak row has both
    // red crests and white troughs, and bottom peak row has both red troughs and white crests!
    assert!(
        wavy_rows.len() >= 4,
        "wavy underline must span a vertical wave band, got {wavy_rows:?}"
    );
    let top_crest_y = wavy_rows[0];
    let bot_trough_y = *wavy_rows.last().unwrap();
    let top_has_red = (span_lo..=span_hi).any(|x| is_red(wavy.pixel(x, top_crest_y).unwrap()));
    let top_has_white = (span_lo..=span_hi).any(|x| is_white(wavy.pixel(x, top_crest_y).unwrap()));
    let bot_has_red = (span_lo..=span_hi).any(|x| is_red(wavy.pixel(x, bot_trough_y).unwrap()));
    let bot_has_white = (span_lo..=span_hi).any(|x| is_white(wavy.pixel(x, bot_trough_y).unwrap()));
    assert!(
        top_has_red && top_has_white && bot_has_red && bot_has_white,
        "wavy underline must oscillate between top and bottom peaks across X"
    );

    // Every style produces a unique pixel buffer.
    let all = [&solid, &double, &dashed, &dotted, &wavy];
    for i in 0..all.len() {
        for j in (i + 1)..all.len() {
            assert_ne!(
                all[i].premultiplied(),
                all[j].premultiplied(),
                "decoration styles {i} and {j} must render differently"
            );
        }
    }

    // Overline and line-through also paint wavy/dashed properly.
    let wavy_over = render_deco("overline", "wavy");
    let dashed_through = render_deco("line-through", "dashed");
    assert!(!red_rows(&wavy_over).is_empty(), "wavy overline must paint");
    assert!(
        !red_rows(&dashed_through).is_empty(),
        "dashed line-through must paint"
    );
}

// ---------------------------------------------------------------------------
// render.background_images: CSS Backgrounds Level 3
// ---------------------------------------------------------------------------

#[test]
fn background_image_size_cover_contain_and_explicit() {
    let wide_img = solid_image(4, 2, rgb(255, 0, 0));
    let resources = PaintResources::default().with_background_image("wide.png", wide_img);

    // Explicit `20px 10px` with `no-repeat`.
    let explicit = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 40px; background-color: blue; \
             background-image: url(wide.png); background-size: 20px 10px; background-repeat: no-repeat }}"
        ),
        40.0,
        40.0,
        &resources,
    );
    assert_eq!(explicit.pixel(10, 5), Some(rgb(255, 0, 0)));
    assert_eq!(explicit.pixel(25, 5), Some(rgb(0, 0, 255)));
    assert_eq!(explicit.pixel(10, 15), Some(rgb(0, 0, 255)));

    // Single explicit width (`20px auto`) preserves 2:1 aspect ratio -> 20×10.
    let auto_h = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 40px; background-color: blue; \
             background-image: url(wide.png); background-size: 20px auto; background-repeat: no-repeat }}"
        ),
        40.0,
        40.0,
        &resources,
    );
    assert_eq!(auto_h.pixel(19, 9), Some(rgb(255, 0, 0)));
    assert_eq!(auto_h.pixel(19, 11), Some(rgb(0, 0, 255)));

    // `contain` of 4×2 (2:1) image inside 40×40 box -> 40×20.
    let contain = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 40px; background-color: blue; \
             background-image: url(wide.png); background-size: contain; background-repeat: no-repeat }}"
        ),
        40.0,
        40.0,
        &resources,
    );
    assert_eq!(contain.pixel(35, 10), Some(rgb(255, 0, 0)));
    assert_eq!(contain.pixel(35, 25), Some(rgb(0, 0, 255)));

    // `cover` of 4×2 (2:1) image inside 40×40 box -> 80×40, filling the entire box.
    let cover = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 40px; background-color: blue; \
             background-image: url(wide.png); background-size: cover; background-repeat: no-repeat }}"
        ),
        40.0,
        40.0,
        &resources,
    );
    assert_eq!(cover.pixel(0, 0), Some(rgb(255, 0, 0)));
    assert_eq!(cover.pixel(39, 39), Some(rgb(255, 0, 0)));
}

#[test]
fn background_image_position_edge_offsets_and_center() {
    let dot = solid_image(8, 6, rgb(0, 200, 0));
    let resources = PaintResources::default().with_background_image("dot.png", dot);

    // `right 4px bottom 2px` in 40×30 box -> x = 28..36, y = 22..28.
    let edge = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 30px; background-color: black; \
             background-image: url(dot.png); background-repeat: no-repeat; \
             background-position: right 4px bottom 2px }}"
        ),
        40.0,
        30.0,
        &resources,
    );
    assert_eq!(edge.pixel(27, 24), Some(rgb(0, 0, 0)));
    assert_eq!(edge.pixel(28, 22), Some(rgb(0, 200, 0)));
    assert_eq!(edge.pixel(35, 27), Some(rgb(0, 200, 0)));
    assert_eq!(edge.pixel(36, 27), Some(rgb(0, 0, 0)));
    assert_eq!(edge.pixel(30, 28), Some(rgb(0, 0, 0)));

    // `center` in 40×30 box -> x = 16..24, y = 12..18.
    let centered = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 30px; background-color: black; \
             background-image: url(dot.png); background-repeat: no-repeat; \
             background-position: center }}"
        ),
        40.0,
        30.0,
        &resources,
    );
    assert_eq!(centered.pixel(15, 14), Some(rgb(0, 0, 0)));
    assert_eq!(centered.pixel(16, 12), Some(rgb(0, 200, 0)));
    assert_eq!(centered.pixel(23, 17), Some(rgb(0, 200, 0)));
    assert_eq!(centered.pixel(24, 17), Some(rgb(0, 0, 0)));
}

#[test]
fn background_image_repeat_modes_no_repeat_repeat_axes_space_and_round() {
    let tile = solid_image(10, 10, rgb(255, 0, 0));
    let resources = PaintResources::default().with_background_image("tile.png", tile);

    // `repeat`: fills entire 30×30 box.
    let repeat = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 30px; height: 30px; background-color: blue; \
             background-image: url(tile.png); background-repeat: repeat }}"
        ),
        30.0,
        30.0,
        &resources,
    );
    assert_eq!(repeat.pixel(5, 5), Some(rgb(255, 0, 0)));
    assert_eq!(repeat.pixel(25, 25), Some(rgb(255, 0, 0)));

    // `repeat-x`: top 10px strip is red, lower area stays blue.
    let repeat_x = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 30px; height: 30px; background-color: blue; \
             background-image: url(tile.png); background-repeat: repeat-x }}"
        ),
        30.0,
        30.0,
        &resources,
    );
    assert_eq!(repeat_x.pixel(25, 5), Some(rgb(255, 0, 0)));
    assert_eq!(repeat_x.pixel(5, 15), Some(rgb(0, 0, 255)));

    // `repeat-y`: left 10px column is red, right area stays blue.
    let repeat_y = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 30px; height: 30px; background-color: blue; \
             background-image: url(tile.png); background-repeat: repeat-y }}"
        ),
        30.0,
        30.0,
        &resources,
    );
    assert_eq!(repeat_y.pixel(5, 25), Some(rgb(255, 0, 0)));
    assert_eq!(repeat_y.pixel(15, 5), Some(rgb(0, 0, 255)));

    // `space`: 10×10 tile in 36×10 box -> 3 whole tiles at [0..10], [13..23], [26..36]
    // with 3px blue gaps at [10..13] and [23..26].
    let space = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 36px; height: 10px; background-color: blue; \
             background-image: url(tile.png); background-repeat: space no-repeat }}"
        ),
        36.0,
        10.0,
        &resources,
    );
    assert_eq!(space.pixel(5, 5), Some(rgb(255, 0, 0)));
    assert_eq!(space.pixel(11, 5), Some(rgb(0, 0, 255)));
    assert_eq!(space.pixel(18, 5), Some(rgb(255, 0, 0)));
    assert_eq!(space.pixel(24, 5), Some(rgb(0, 0, 255)));
    assert_eq!(space.pixel(31, 5), Some(rgb(255, 0, 0)));

    // `round`: 12×10 two-half image (left red, right green) in 30×10 box ->
    // round(30 / 12) = 3 tiles scaled to 10px wide each:
    // tile 0 = [0..10], tile 1 = [10..20], tile 2 = [20..30].
    let split = Arc::new(
        Image::new(
            2,
            1,
            vec![
                255, 0, 0, 255, // left half red
                0, 255, 0, 255, // right half green
            ],
        )
        .unwrap(),
    );
    let round_res = PaintResources::default().with_background_image("split.png", split);
    let round = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 30px; height: 10px; background-color: blue; \
             background-image: url(split.png); background-size: 12px 10px; \
             background-repeat: round no-repeat }}"
        ),
        30.0,
        10.0,
        &round_res,
    );
    // Tile 0: left (x=1) is red, right (x=8) is green.
    assert_eq!(round.pixel(1, 5), Some(rgb(255, 0, 0)));
    assert_eq!(round.pixel(8, 5), Some(rgb(0, 255, 0)));
    // Tile 2: starts at x=20 (red at x=21, green at x=28) — proving scaling to 10px!
    assert_eq!(round.pixel(21, 5), Some(rgb(255, 0, 0)));
    assert_eq!(round.pixel(28, 5), Some(rgb(0, 255, 0)));
}

#[test]
fn background_origin_and_background_clip_control_positioning_and_clipping() {
    let quad = quadrant_image();
    let resources = PaintResources::default().with_background_image("quad.png", quad);

    // Box has 6px transparent border, 6px padding, 20px content -> border box is 44×44,
    // padding box is (6,6)..(38,38), content box is (12,12)..(32,32).
    // With `background-origin: border-box` and `background-clip: content-box` and `size: 44px 44px`:
    // - Padding pixel (8, 8) is clipped out (stays white).
    // - Content pixel (14, 14) is in top-left quadrant (red), and (28, 28) is in bottom-right (yellow).
    let clipped = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 20px; height: 20px; padding: 6px; border: 6px solid transparent; \
             background-image: url(quad.png); background-size: 44px 44px; background-repeat: no-repeat; \
             background-origin: border-box; background-clip: content-box }}"
        ),
        50.0,
        50.0,
        &resources,
    );
    assert_eq!(clipped.pixel(8, 8), Some(Srgba::WHITE));
    assert_eq!(clipped.pixel(14, 14), Some(rgb(255, 0, 0)));
    assert_eq!(clipped.pixel(28, 28), Some(rgb(255, 255, 0)));

    // Rounded box clips background image outside border-radius corners.
    let rounded_bg = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 40px; border-radius: 16px; \
             background-image: url(quad.png); background-size: 40px 40px; background-repeat: no-repeat }}"
        ),
        40.0,
        40.0,
        &resources,
    );
    assert_eq!(
        rounded_bg.pixel(0, 0),
        Some(Srgba::WHITE),
        "corner outside border-radius must be clipped"
    );
    assert_eq!(rounded_bg.pixel(10, 10), Some(rgb(255, 0, 0)));
}

#[test]
fn background_attachment_fixed_positions_relative_to_viewport() {
    let quad = quadrant_image();
    let resources = PaintResources::default().with_background_image("quad.png", quad);

    // Viewport is 60×60. Div sits at (20, 20)..(40, 40) — straddling the viewport center (30, 30)!
    // With `background-attachment: fixed; background-size: 60px 60px`:
    // (22, 22) is in viewport's top-left quadrant (red),
    // (38, 22) is in viewport's top-right quadrant (green),
    // (22, 38) is in viewport's bottom-left quadrant (blue),
    // (38, 38) is in viewport's bottom-right quadrant (yellow).
    let surface = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ margin: 20px 0 0 20px; width: 20px; height: 20px; \
             background-image: url(quad.png); background-size: 60px 60px; \
             background-repeat: no-repeat; background-attachment: fixed }}"
        ),
        60.0,
        60.0,
        &resources,
    );
    // Outside the div stays white (clipped to div's border box).
    assert_eq!(surface.pixel(5, 5), Some(Srgba::WHITE));
    // Inside the div samples viewport-fixed quadrants.
    assert_eq!(surface.pixel(22, 22), Some(rgb(255, 0, 0)));
    assert_eq!(surface.pixel(38, 22), Some(rgb(0, 255, 0)));
    assert_eq!(surface.pixel(22, 38), Some(rgb(0, 0, 255)));
    assert_eq!(surface.pixel(38, 38), Some(rgb(255, 255, 0)));
}

#[test]
fn background_image_multi_layer_stacking_and_missing_url_fallback() {
    let top = solid_image(10, 10, rgb(255, 0, 0));
    let bottom = solid_image(24, 24, rgb(0, 255, 0));
    let resources = PaintResources::default()
        .with_background_image("top.png", top)
        .with_background_image("bottom.png", bottom);

    // First layer (`top.png`) paints above second layer (`bottom.png`), both above `blue`.
    let stacked = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 40px; background-color: blue; \
             background-image: url(top.png), url(bottom.png); \
             background-repeat: no-repeat }}"
        ),
        40.0,
        40.0,
        &resources,
    );
    assert_eq!(stacked.pixel(5, 5), Some(rgb(255, 0, 0)), "layer 0 on top");
    assert_eq!(
        stacked.pixel(18, 18),
        Some(rgb(0, 255, 0)),
        "layer 1 below layer 0"
    );
    assert_eq!(
        stacked.pixel(35, 35),
        Some(rgb(0, 0, 255)),
        "background-color underneath all image layers"
    );

    // Missing URL layer skips gracefully while keeping other layers and background-color.
    let fallback = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 40px; height: 40px; background-color: blue; \
             background-image: url(missing.png), url(bottom.png); \
             background-repeat: no-repeat }}"
        ),
        40.0,
        40.0,
        &resources,
    );
    assert_eq!(fallback.pixel(5, 5), Some(rgb(0, 255, 0)));
    assert_eq!(fallback.pixel(35, 35), Some(rgb(0, 0, 255)));

    // All missing URLs still paint `background-color`.
    let color_only = render_with(
        "<div></div>",
        &format!(
            "{RESET} div {{ width: 20px; height: 20px; background: rgb(12, 34, 56) url(nope.png) }}"
        ),
        20.0,
        20.0,
        &resources,
    );
    assert_eq!(color_only.pixel(10, 10), Some(rgb(12, 34, 56)));
}

#[test]
fn background_image_bounded_tiling_does_not_oom_on_tiny_tiles() {
    let pixel = solid_image(1, 1, rgb(255, 0, 0));
    let resources = PaintResources::default().with_background_image("px.png", pixel);

    // 1×1 image repeating across a 500×500 box (250,000 raw tiles) is safely capped.
    let (doc, styles) = common::page(
        "<div></div>",
        &format!("{RESET} div {{ width: 500px; height: 500px; background-image: url(px.png) }}"),
    );
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let viewport = CssSize::new(500.0, 500.0).unwrap();
    let layout = BlockLayout::compute(
        &tree,
        viewport,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let list = DisplayList::build_with_resources(
        &doc,
        &tree,
        &layout,
        viewport,
        &resources,
        PaintLimits::default(),
        &CancellationToken::default(),
    )
    .expect("bounded tiling must not fail or OOM");
    assert!(
        list.items().len() <= 8192,
        "tile count must stay bounded, got {}",
        list.items().len()
    );
}

#[test]
fn body_background_image_propagates_to_canvas() {
    let tile = solid_image(10, 10, rgb(255, 0, 0));
    let resources = PaintResources::default().with_background_image("tile.png", tile);

    // Body is only 10px tall, yet its repeating background image propagates across the full 30×30 canvas.
    let surface = render_with(
        "<div></div>",
        &format!("{RESET} body {{ background: blue url(tile.png) repeat; height: 10px }}"),
        30.0,
        30.0,
        &resources,
    );
    assert_eq!(surface.pixel(5, 5), Some(rgb(255, 0, 0)));
    assert_eq!(surface.pixel(25, 25), Some(rgb(255, 0, 0)));
}

#[test]
fn inset_and_outset_outlines_shade_opposite_sides() {
    let dark = rgb(0, 0, 170);
    let light = rgb(0, 0, 255);
    for (style, tl, br) in [("inset", dark, light), ("outset", light, dark)] {
        let surface = render_plain(
            "<div></div>",
            &format!(
                "{RESET} div {{ margin: 10px; width: 20px; height: 20px; outline: 4px {style} blue }}"
            ),
            44.0,
            44.0,
        );
        // Outline sits at (6, 6)..(34, 34) around (10, 10)..(30, 30).
        assert_eq!(surface.pixel(20, 7), Some(tl), "{style} outline top");
        assert_eq!(surface.pixel(7, 20), Some(tl), "{style} outline left");
        assert_eq!(surface.pixel(20, 32), Some(br), "{style} outline bottom");
        assert_eq!(surface.pixel(32, 20), Some(br), "{style} outline right");
    }
}
