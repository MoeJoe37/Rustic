//! CSS Containment 2 in layout: `contain`, `content-visibility` and
//! `contain-intrinsic-size`.

use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_dom::{Document, NodeId, NodeKind};
use rustic_layout::{BlockFragment, BlockLayout, BoxTree, CssSize, LayoutLimits, PositionScheme};
use rustic_style::ComputeContext;
use rustic_text::bundled::test_database;

mod common;

const RESET: &str = "* { margin:0; font-size:10px; } ";

fn layout(html: &str, css: &str) -> (Document, BlockLayout) {
    let fonts = test_database();
    let context = ComputeContext::with_fonts(Arc::new(test_database()));
    let (doc, styles) = common::page_with_context(html, &format!("{RESET}{css}"), context);
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    let layout = BlockLayout::compute_with_fonts(
        &tree,
        CssSize::new(400.0, 300.0).unwrap(),
        LayoutLimits::default(),
        &fonts,
        &CancellationToken::default(),
    )
    .unwrap();
    (doc, layout)
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.walk(doc.root())
        .unwrap()
        .map(|(node, _)| node)
        .find(|&node| match doc.node(node).unwrap().kind() {
            NodeKind::Element(element) => element.attributes().iter().any(|a| {
                a.name().local() == "id" && String::from_utf16_lossy(a.value().as_units()) == id
            }),
            _ => false,
        })
        .unwrap_or_else(|| panic!("no #{id}"))
}

fn fragment(doc: &Document, l: &BlockLayout, id: &str) -> BlockFragment {
    let node = by_id(doc, id);
    *l.fragments()
        .iter()
        .find(|f| f.node() == node)
        .unwrap_or_else(|| panic!("no fragment for #{id}"))
}

fn rect(f: BlockFragment) -> (f64, f64, f64, f64) {
    let b = f.border();
    (
        b.origin().x.get(),
        b.origin().y.get(),
        b.size().width().get(),
        b.size().height().get(),
    )
}

#[test]
fn size_containment_sizes_a_box_as_if_empty() {
    let html = "<div id=a>some text<div style='height:50px'></div></div>\
        <div id=b>text</div><span id=c>inline text</span>";
    let css = "#a { contain: size; } #b { contain: size; contain-intrinsic-size: 30px 40px; }\
        #c { display: inline-block; contain: size; contain-intrinsic-width: 25px; }";
    let (doc, l) = layout(html, css);
    assert_eq!(rect(fragment(&doc, &l, "a")), (0.0, 0.0, 400.0, 0.0));
    // A block still fills its containing block's width.
    assert_eq!(rect(fragment(&doc, &l, "b")), (0.0, 0.0, 400.0, 40.0));
    // Shrink-to-fit uses the intrinsic width, not the text.
    let c = rect(fragment(&doc, &l, "c"));
    assert_eq!((c.2, c.3), (25.0, 0.0));
}

#[test]
fn layout_containment_contains_positioned_boxes_and_margins() {
    let html =
        "<div id=outer><div id=a><p id=p>x</p><div id=abs></div><div id=fixed></div></div></div>";
    let css = "#outer { padding-top: 0; } #a { contain: layout; margin-left: 20px; }\
        #p { margin-top: 15px; } #abs { position: absolute; top: 5px; left: 6px; width: 1px; height: 1px; }\
        #fixed { position: fixed; top: 7px; left: 8px; width: 1px; height: 1px; }";
    let (doc, l) = layout(html, css);
    // An independent formatting context: the child's margin stays inside.
    let a = rect(fragment(&doc, &l, "a"));
    assert_eq!((a.0, a.1), (20.0, 0.0));
    assert_eq!(rect(fragment(&doc, &l, "p")).1, 15.0);
    // The contained box is the containing block of absolute and fixed boxes.
    let abs = fragment(&doc, &l, "abs");
    assert_eq!((rect(abs).0, rect(abs).1), (26.0, 5.0));
    let fixed = fragment(&doc, &l, "fixed");
    assert_eq!((rect(fixed).0, rect(fixed).1), (28.0, 7.0));
    assert_eq!(fixed.scheme(), PositionScheme::Absolute);
}

#[test]
fn paint_containment_clips_to_the_padding_box() {
    let html = "<div id=a><div id=child></div></div>";
    let css = "#a { contain: paint; width: 50px; height: 20px; padding: 2px; }\
        #child { width: 200px; height: 200px; }";
    let (doc, l) = layout(html, css);
    let clip = fragment(&doc, &l, "child").clip();
    let x = clip.x.unwrap();
    let y = clip.y.unwrap();
    assert_eq!((x.start.get(), x.end.get()), (0.0, 54.0));
    assert_eq!((y.start.get(), y.end.get()), (0.0, 24.0));
}

#[test]
fn content_visibility_hidden_skips_the_contents() {
    let html = "<div id=a><p id=p>hidden text</p></div><div id=b><p>shown</p></div>";
    let css = "#a { content-visibility: hidden; contain-intrinsic-height: 12px; }\
        #b { content-visibility: auto; }";
    let (doc, l) = layout(html, css);
    let p = by_id(&doc, "p");
    assert!(l.fragments().iter().all(|f| f.node() != p));
    assert_eq!(rect(fragment(&doc, &l, "a")), (0.0, 0.0, 400.0, 12.0));
    // `auto` adds layout, style and paint containment but keeps the content.
    assert_eq!(rect(fragment(&doc, &l, "b")).3, 10.0);
}

#[test]
fn boxes_without_containment_keep_their_usual_layout() {
    let (doc, styles) = common::page("<div><p style='margin-top:15px'>x</p></div>", "");
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    for b in tree.boxes() {
        if let Some(style) = b.style() {
            assert!(rustic_layout::containment(style).is_none());
        }
    }
}
