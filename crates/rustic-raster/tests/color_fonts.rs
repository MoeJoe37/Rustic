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
