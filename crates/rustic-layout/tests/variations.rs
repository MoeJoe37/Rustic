//! `text.color` (M9): `font-weight`, `font-optical-sizing`,
//! `font-variation-settings` and `font-feature-settings` reach shaping,
//! and text fragments carry the face instance their glyphs come from.
//!
//! "Rustic Variable Test" (crates/rustic-text/tests/fonts/color): `x` is
//! 500 units wide at wght 400, 400 at 100 and 700 at 900 (450 at opsz 72);
//! `ss01` turns `x` into `A` (600 units).

use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_layout::{BlockLayout, BoxTree, CssSize, LayoutLimits};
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

fn layout(css: &str) -> BlockLayout {
    let context = ComputeContext::with_fonts(Arc::new(fonts()));
    let (doc, styles) = common::page_with_context(
        "<p>xx</p>",
        &format!(
            "* {{ margin: 0 }} p {{ font: 100px 'Rustic Variable Test'; \
             font-optical-sizing: none; {css} }}"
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
    BlockLayout::compute_with_fonts(
        &tree,
        CssSize::new(800.0, 600.0).unwrap(),
        LayoutLimits::default(),
        &fonts(),
        &CancellationToken::default(),
    )
    .unwrap()
}

fn width(css: &str) -> f64 {
    let l = layout(css);
    l.texts()
        .iter()
        .map(|t| t.rect().size().width().get())
        .sum()
}

#[test]
fn font_weight_selects_the_wght_instance() {
    assert_eq!(width(""), 100.0);
    assert_eq!(width("font-weight: 100"), 80.0);
    // 700 is three fifths of the way from 400 to 900: 620 units.
    assert_eq!(width("font-weight: bold"), 124.0);
    assert_eq!(width("font-weight: 900"), 140.0);
    let l = layout("font-weight: 900");
    assert!(!l.texts()[0].coords().is_default());
    assert!(layout("").texts()[0].coords().is_default());
}

#[test]
fn variation_settings_win_over_font_weight() {
    assert_eq!(
        width("font-weight: 900; font-variation-settings: 'wght' 100"),
        80.0
    );
    assert_eq!(
        width("font-variation-settings: 'wght' 900, 'wght' 400"),
        100.0
    );
}

#[test]
fn optical_sizing_follows_the_font_size() {
    // At 100px, opsz clamps to the axis maximum of 72.
    assert_eq!(width("font-optical-sizing: auto"), 90.0);
    assert_eq!(width("font-optical-sizing: none"), 100.0);
}

#[test]
fn feature_settings_reach_shaping() {
    assert_eq!(width("font-feature-settings: 'ss01'"), 120.0);
    assert_eq!(width("font-feature-settings: 'ss01' off"), 100.0);
}
