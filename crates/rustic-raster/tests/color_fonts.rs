//! `text.color` (M9): glyphs of variable instances paint with their varied
//! outlines.
//!
//! Fixtures: crates/rustic-text/tests/fonts/color (tools/generate_color_fonts.py).

use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_dom::Document;
use rustic_layout::{BlockLayout, BoxTree, CssSize, LayoutLimits};
use rustic_paint::{DisplayList, ItemRole, PaintLimits, Shape};
use rustic_style::ComputeContext;
use rustic_text::bundled::test_database;
use rustic_text::{FontDatabase, FontLimits};

#[allow(dead_code, reason = "shared helpers")]
mod common;

const VARIABLE: &[u8] =
    include_bytes!("../../rustic-text/tests/fonts/color/RusticVariableTest.ttf");

fn fonts() -> FontDatabase {
    let mut db = test_database();
    db.load(VARIABLE.to_vec(), &FontLimits::default()).unwrap();
    db
}

struct Page {
    doc: Document,
    tree: BoxTree,
    layout: BlockLayout,
    fonts: FontDatabase,
}

fn page(html: &str, css: &str) -> Page {
    let context = ComputeContext::with_fonts(Arc::new(fonts()));
    let (doc, styles) = common::page_with_context(html, css, context);
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let fonts = fonts();
    let layout = BlockLayout::compute_with_fonts(
        &tree,
        CssSize::new(800.0, 600.0).unwrap(),
        LayoutLimits::default(),
        &fonts,
        &CancellationToken::default(),
    )
    .unwrap();
    Page {
        doc,
        tree,
        layout,
        fonts,
    }
}

impl Page {
    fn list(&self) -> DisplayList {
        DisplayList::build_with_fonts(
            &self.doc,
            &self.tree,
            &self.layout,
            CssSize::new(800.0, 600.0).unwrap(),
            Some(&self.fonts),
            PaintLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap()
    }
}

/// Horizontal extent of the text items' path points.
fn text_extent(list: &DisplayList) -> (f64, f64) {
    let mut lo = f64::MAX;
    let mut hi = f64::MIN;
    for item in list.items().iter().filter(|i| i.role == ItemRole::Text) {
        let Shape::Path(p) = item.shape else {
            panic!("text paints as a path");
        };
        for point in list.paths()[p].contours().iter().flatten() {
            lo = lo.min(point.x);
            hi = hi.max(point.x);
        }
    }
    (lo, hi)
}

#[test]
fn variable_glyphs_paint_at_their_instance() {
    let css = |weight: u32| {
        format!(
            "* {{ margin: 0 }} p {{ font: 100px 'Rustic Variable Test'; \
             font-optical-sizing: none; font-weight: {weight} }}"
        )
    };
    // One `x`: ink from 5px to 5px + (advance - 100 units) at 100px.
    let regular = text_extent(&page("<p>x</p>", &css(400)).list());
    assert_eq!(regular, (5.0, 45.0));
    let black = text_extent(&page("<p>x</p>", &css(900)).list());
    assert_eq!(black, (5.0, 65.0));
    let light = text_extent(&page("<p>x</p>", &css(100)).list());
    assert_eq!(light, (5.0, 35.0));
}

const COLOR: &[u8] = include_bytes!("../../rustic-text/tests/fonts/color/RusticColorTest.ttf");

/// Render one character of "Rustic Color Test" at 100px on white: the
/// `sq` box covers x 5..85, y 0..80 and `dot` x 30..70, y 20..60.
fn color_glyph(c: char, css: &str) -> rustic_raster::Surface {
    color_glyph_with(c, css, Vec::new())
}

fn color_glyph_with(
    c: char,
    css: &str,
    palettes: Vec<rustic_text::PaletteValues>,
) -> rustic_raster::Surface {
    let mut db = test_database();
    db.load(COLOR.to_vec(), &FontLimits::default()).unwrap();
    db.set_palette_values(palettes);
    let context = ComputeContext::with_fonts(Arc::new(db.clone()));
    let (doc, styles) = common::page_with_context(
        &format!("<p>{c}</p>"),
        &format!(
            "* {{ margin: 0 }} html {{ background: white }} \
             p {{ font: 100px/1 'Rustic Color Test'; color: rgb(10 120 30); {css} }}"
        ),
        context,
    );
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let viewport = CssSize::new(100.0, 100.0).unwrap();
    let layout = BlockLayout::compute_with_fonts(
        &tree,
        viewport,
        LayoutLimits::default(),
        &db,
        &CancellationToken::default(),
    )
    .unwrap();
    let list = DisplayList::build_with_fonts(
        &doc,
        &tree,
        &layout,
        viewport,
        Some(&db),
        PaintLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    rustic_raster::rasterize(
        &list,
        rustic_layout::DeviceScale::new(1.0).unwrap(),
        rustic_raster::RasterLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap()
}

fn px(s: &rustic_raster::Surface, x: u32, y: u32) -> (u8, u8, u8) {
    let p = s.pixel(x, y).unwrap();
    (p.r, p.g, p.b)
}

#[test]
fn colr_v0_layers_paint_in_palette_colors() {
    let s = color_glyph('A', "");
    assert_eq!(px(&s, 10, 10), (255, 0, 0));
    assert_eq!(px(&s, 50, 40), (0, 0, 255));
    assert_eq!(px(&s, 95, 40), (255, 255, 255));
}

#[test]
fn font_palette_selects_light_and_dark_palettes() {
    assert_eq!(
        px(&color_glyph('A', "font-palette: dark"), 10, 10),
        (255, 255, 0)
    );
    assert_eq!(
        px(&color_glyph('A', "font-palette: light"), 10, 10),
        (0, 0, 0)
    );
    assert_eq!(
        px(&color_glyph('A', "font-palette: normal"), 10, 10),
        (255, 0, 0)
    );
}

#[test]
fn colr_v1_linear_gradients_run_from_red_to_blue() {
    let s = color_glyph('B', "");
    let (r, _, b) = px(&s, 11, 40);
    assert!(r > 230 && b < 30, "{:?}", px(&s, 11, 40));
    let (r, _, b) = px(&s, 50, 40);
    assert!(
        (100..160).contains(&r) && (100..160).contains(&b),
        "{:?}",
        px(&s, 50, 40)
    );
    let (r, _, b) = px(&s, 84, 40);
    assert!(r < 40 && b > 215, "{:?}", px(&s, 84, 40));
    // The gradient stays inside the glyph.
    assert_eq!(px(&s, 95, 40), (255, 255, 255));
}

#[test]
fn colr_v1_radial_gradients_grow_from_the_center() {
    let s = color_glyph('C', "");
    let (r, _, b) = px(&s, 50, 40);
    assert!(r > 230 && b < 30, "{:?}", px(&s, 50, 40));
    let (r, _, b) = px(&s, 70, 40);
    assert!(
        (100..160).contains(&r) && (100..160).contains(&b),
        "{:?}",
        px(&s, 70, 40)
    );
    // Beyond the end circle the last color pads out.
    assert_eq!(px(&s, 7, 2), (0, 0, 255));
}

#[test]
fn colr_v1_sweep_gradients_turn_counterclockwise_from_east() {
    let s = color_glyph('D', "");
    // A quarter turn counterclockwise (north, up on screen) is mostly red,
    // three quarters (south) mostly blue.
    let (r, _, b) = px(&s, 50, 10);
    assert!(r > b + 80, "north {:?}", px(&s, 50, 10));
    let (r, _, b) = px(&s, 50, 70);
    assert!(b > r + 80, "south {:?}", px(&s, 50, 70));
}

#[test]
fn colr_v1_composites_foreground_and_transforms() {
    // Blue multiplied over green is black.
    let e = color_glyph('E', "");
    assert_eq!(px(&e, 50, 40), (0, 0, 0));
    assert_eq!(px(&e, 10, 10), (0, 255, 0));
    // Entry 0xFFFF is the text color.
    assert_eq!(px(&color_glyph('F', ""), 10, 10), (10, 120, 30));
    // The dot moved 20px right.
    let g = color_glyph('G', "");
    assert_eq!(px(&g, 80, 40), (255, 0, 0));
    assert_eq!(px(&g, 35, 40), (255, 255, 255));
}

fn named(
    name: &str,
    family: &str,
    base: Option<rustic_text::BasePalette>,
) -> rustic_text::PaletteValues {
    rustic_text::PaletteValues {
        name: name.into(),
        families: vec![family.into()],
        base,
        overrides: vec![(1, [255, 0, 255, 255])],
    }
}

#[test]
fn named_palettes_start_from_their_base_and_override_entries() {
    let rules = || {
        vec![
            named("--brand", "Other", None),
            named(
                "--brand",
                "rustic color test",
                Some(rustic_text::BasePalette::Dark),
            ),
        ]
    };
    let s = color_glyph_with('A', "font-palette: --brand", rules());
    // Entry 0 from the dark palette, entry 1 overridden.
    assert_eq!(px(&s, 10, 10), (255, 255, 0));
    assert_eq!(px(&s, 50, 40), (255, 0, 255));
    // An unknown name, or one for other families, keeps the default.
    let s = color_glyph_with('A', "font-palette: --missing", rules());
    assert_eq!(px(&s, 10, 10), (255, 0, 0));
    let s = color_glyph_with(
        'A',
        "font-palette: --brand",
        vec![named("--brand", "Other", None)],
    );
    assert_eq!(px(&s, 10, 10), (255, 0, 0));
}

#[test]
fn palette_mix_blends_the_palettes_entry_by_entry() {
    // Red (normal) and yellow (dark), half each.
    let s = color_glyph('A', "font-palette: palette-mix(in srgb, normal, dark)");
    let (r, g, b) = px(&s, 10, 10);
    assert!(
        r == 255 && (120..=135).contains(&g) && b == 0,
        "{:?}",
        (r, g, b)
    );
    // 75% normal: a quarter of the way to yellow.
    let s = color_glyph('A', "font-palette: palette-mix(in srgb, normal 75%, dark)");
    let (_, g, _) = px(&s, 10, 10);
    assert!((58..=70).contains(&g), "{g}");
}

#[test]
fn svg_glyphs_paint_their_documents_with_context_fill() {
    let s = color_glyph('H', "");
    assert_eq!(px(&s, 10, 10), (255, 0, 0));
    // `context-fill` is the text color.
    assert_eq!(px(&s, 50, 40), (10, 120, 30));
    assert_eq!(px(&s, 95, 40), (255, 255, 255));
    // Below the baseline nothing is drawn.
    assert_eq!(px(&s, 50, 90), (255, 255, 255));
}

#[test]
fn compressed_svg_glyphs_inherit_group_fills_and_fill_rules() {
    let s = color_glyph('I', "");
    assert_eq!(px(&s, 10, 10), (0, 255, 0));
    // The even-odd hole shows the page.
    assert_eq!(px(&s, 50, 40), (255, 255, 255));
}
