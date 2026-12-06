//! Graceful layout degradation for unsupported CSS/HTML layout features
//! (`resilience.layout_fallback`) while preserving hard safety limits.

use rustic_base::CancellationToken;
use rustic_css::Direction;
use rustic_dom::{Document, NodeId, NodeKind};
use rustic_layout::{
    BlockLayout, BoxTree, CssPx, CssSize, FlowError, LayoutLimits, MeasureError,
    measure_block_width,
};
use rustic_style::{ComputeContext, ComputedStyle};
use rustic_text::FontDatabase;
use std::sync::Arc;

mod common;

const RESET: &str = "* { margin:0; padding:0; border:0; font-size:10px; }";

fn build_page(html: &str, css: &str) -> (Document, BoxTree) {
    let context = ComputeContext::with_fonts(Arc::new(rustic_text::bundled::test_database()));
    let (doc, styles) = common::page_with_context(html, &format!("{RESET} {css}"), context);
    let tree = BoxTree::build(
        &doc,
        doc.root(),
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    (doc, tree)
}

fn id_of(doc: &Document, wanted: &str) -> NodeId {
    doc.walk(doc.root())
        .unwrap()
        .map(|(id, _)| id)
        .find(|&id| match doc.node(id).unwrap().kind() {
            NodeKind::Element(e) => e.attributes().iter().any(|a| {
                a.name().namespace().is_none()
                    && a.name().local() == "id"
                    && String::from_utf16_lossy(a.value().as_units()) == wanted
            }),
            _ => false,
        })
        .unwrap_or_else(|| panic!("missing element #{wanted}"))
}

fn style_for(css: &str) -> ComputedStyle {
    let (doc, styles) = common::page("<div id=t></div>", &format!("#t {{ {css} }}"));
    let target = id_of(&doc, "t");
    styles
        .into_iter()
        .find(|s| s.node == target)
        .unwrap()
        .computed
}

#[test]
fn special_elements_and_unusual_displays_degrade_and_preserve_sibling_geometry() {
    let html = "\
        <div id=before></div>\
        <p id=inline-special>hi \
            <audio controls>fallback</audio>\
            <audio controls style='display:inline-block;width:40px;height:14px'></audio>\
            <iframe id=frame></iframe>\
            <video id=vid></video>\
            <embed id=emb>\
            <object id=obj>fallback</object>\
            <canvas id=cvs></canvas>\
        </p>\
        <audio id=block-audio style='display:block;height:12px'></audio>\
        <br id=block-br style='display:block'>\
        <wbr id=block-wbr style='display:block'>\
        <iframe id=flex-iframe style='display:flex'></iframe>\
        <video id=grid-video style='display:grid'></video>\
        <object id=cell-object style='display:table-cell'></object>\
        <div id=after></div>";
    let css = "#before { height: 20px; } #after { height: 25px; }";
    let (doc, tree) = build_page(html, css);
    let fonts = rustic_text::bundled::test_database();
    let layout = BlockLayout::compute_with_fonts(
        &tree,
        CssSize::new(400.0, 600.0).unwrap(),
        LayoutLimits::default(),
        &fonts,
        &CancellationToken::default(),
    )
    .expect("page with special elements degrades cleanly instead of failing");

    let frag = |id: &str| {
        let node = id_of(&doc, id);
        layout
            .fragments()
            .iter()
            .find(|f| f.node() == node)
            .unwrap_or_else(|| panic!("missing fragment for #{id}"))
    };

    // Surrounding siblings keep exact geometry.
    let before = frag("before").border();
    assert_eq!(before.origin().x.get(), 0.0);
    assert_eq!(before.origin().y.get(), 0.0);
    assert_eq!(before.size().width().get(), 400.0);
    assert_eq!(before.size().height().get(), 20.0);

    // Replaced special elements get the default 300x150 object size even with
    // flex/grid/table-cell display modes.
    for id in [
        "frame",
        "vid",
        "emb",
        "obj",
        "cvs",
        "flex-iframe",
        "grid-video",
        "cell-object",
    ] {
        let size = frag(id).content().size();
        assert_eq!(size.width().get(), 300.0, "#{id} width");
        assert_eq!(size.height().get(), 150.0, "#{id} height");
    }

    // Block-level <audio> honors its explicit height; block-level <br>/<wbr> lay out cleanly.
    assert_eq!(frag("block-audio").content().size().height().get(), 12.0);
    assert_eq!(frag("block-br").content().size().height().get(), 0.0);
    assert_eq!(frag("block-wbr").content().size().height().get(), 0.0);

    // Following sibling sits below all preceding content with its exact dimensions.
    let after = frag("after").border();
    assert_eq!(after.size().width().get(), 400.0);
    assert_eq!(after.size().height().get(), 25.0);
    assert!(
        after.origin().y.get() > before.size().height().get() + 450.0,
        "after y = {}",
        after.origin().y.get()
    );
}

#[test]
fn unsupported_text_and_formatting_edge_cases_degrade_gracefully() {
    let fonts = rustic_text::bundled::test_database();

    // `word-break: auto-phrase` degrades to standard line breaking.
    let (_, phrase_tree) = build_page(
        "<div id=a></div><p>hello world again</p><div id=b></div>",
        "#a { height: 10px } p { word-break: auto-phrase; width: 40px } #b { height: 15px }",
    );
    let phrase_layout = BlockLayout::compute_with_fonts(
        &phrase_tree,
        CssSize::new(200.0, 200.0).unwrap(),
        LayoutLimits::default(),
        &fonts,
        &CancellationToken::default(),
    )
    .expect("word-break: auto-phrase degrades cleanly");
    assert!(phrase_layout.lines().len() >= 2);

    // Root misparented table parts degrade to normal blocks instead of failing.
    for (html, css) in [
        ("<div id=x>hi</div>", "html { display: table-cell }"),
        ("<td>cell</td>", "html { display: table-row }"),
    ] {
        let (_, tree) = build_page(html, css);
        let layout = BlockLayout::compute_with_fonts(
            &tree,
            CssSize::new(200.0, 200.0).unwrap(),
            LayoutLimits::default(),
            &fonts,
            &CancellationToken::default(),
        )
        .expect("root table part degrades cleanly");
        assert!(!layout.fragments().is_empty(), "{css}");
    }

    // Shaping without any loaded fonts (including vertical text-combine-upright
    // and auto hyphenation) degrades with fallback advances instead of failing.
    let empty_fonts = FontDatabase::new();
    let (doc, tree) = build_page(
        "<div id=top></div>\
         <p lang=en style='hyphens:auto;width:30px'>hyphenation text</p>\
         <p style='writing-mode:vertical-rl;text-combine-upright:all'>12</p>\
         <div id=bot></div>",
        "#top { height: 10px } #bot { height: 14px }",
    );
    let no_font_layout = BlockLayout::compute_with_fonts(
        &tree,
        CssSize::new(200.0, 200.0).unwrap(),
        LayoutLimits::default(),
        &empty_fonts,
        &CancellationToken::default(),
    )
    .expect("missing fonts degrade cleanly to fallback clusters");
    let bot = no_font_layout
        .fragments()
        .iter()
        .find(|f| f.node() == id_of(&doc, "bot"))
        .unwrap();
    assert_eq!(bot.border().size().height().get(), 14.0);
    assert!(bot.border().origin().y.get() >= 10.0);

    // Bare text node as the BoxTree root degrades cleanly in both compute paths.
    let (doc, styles) = common::page("<p>bare text</p>", RESET);
    let text_node = doc
        .walk(doc.root())
        .unwrap()
        .map(|(id, _)| id)
        .find(|&id| matches!(doc.node(id).unwrap().kind(), NodeKind::Text(_)))
        .expect("document contains a text node");
    let text_tree = BoxTree::build(
        &doc,
        text_node,
        &styles,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(
        BlockLayout::compute_with_fonts(
            &text_tree,
            CssSize::new(100.0, 100.0).unwrap(),
            LayoutLimits::default(),
            &fonts,
            &CancellationToken::default(),
        )
        .is_ok()
    );
    assert!(
        BlockLayout::compute(
            &text_tree,
            CssSize::new(100.0, 100.0).unwrap(),
            LayoutLimits::default(),
            &CancellationToken::default(),
        )
        .is_ok()
    );
}

#[test]
fn measure_block_width_degrades_on_unsupported_formatting_and_keeps_geometry_guards() {
    let containing = CssPx::new(240.0).unwrap();
    for css in [
        "display:inline",
        "display:flex",
        "display:grid",
        "display:table-cell",
        "float:left",
        "position:absolute",
        "position:fixed",
        "position:sticky",
    ] {
        let measured = measure_block_width(&style_for(css), containing, Direction::Ltr)
            .expect("unsupported formatting mode degrades to block measurement");
        assert_eq!(measured.content_width.get(), 240.0, "{css}");
    }

    // Explicit widths still resolve normally on degraded formatting styles.
    let sized = measure_block_width(
        &style_for("display:inline; width: 80px; margin: 0 auto"),
        containing,
        Direction::Ltr,
    )
    .unwrap();
    assert_eq!(sized.content_width.get(), 80.0);
    assert_eq!(sized.margin.left.get(), 80.0);
    assert_eq!(sized.margin.right.get(), 80.0);

    // Hard safety/contract errors are preserved.
    assert!(matches!(
        measure_block_width(&style_for("width: 1e100px"), containing, Direction::Ltr),
        Err(MeasureError::Geometry(_))
    ));
    assert!(matches!(
        measure_block_width(
            &style_for("display:block"),
            CssPx::new(-1.0).unwrap(),
            Direction::Ltr
        ),
        Err(MeasureError::Geometry(_))
    ));
    assert_eq!(
        measure_block_width(&style_for("width: min-content"), containing, Direction::Ltr),
        Err(MeasureError::IntrinsicSizeRequired)
    );
}

#[test]
fn hard_safety_limits_and_cancellation_still_fail_atomically() {
    let fonts = rustic_text::bundled::test_database();
    let (_, tree) = build_page(
        "<div><audio controls>fallback</audio><p style='word-break:auto-phrase'>hello world</p></div>",
        "",
    );
    let viewport = CssSize::new(200.0, 200.0).unwrap();

    // Cancellation fails atomically.
    let cancelled = CancellationToken::default();
    cancelled.cancel();
    assert_eq!(
        BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default(),
            &fonts,
            &cancelled,
        ),
        Err(FlowError::Cancelled)
    );
    assert_eq!(
        BlockLayout::compute(&tree, viewport, LayoutLimits::default(), &cancelled),
        Err(FlowError::Cancelled)
    );

    // Node, box, depth, text, and work budgets still fail atomically.
    assert_eq!(
        BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default().with_max_nodes(1),
            &fonts,
            &CancellationToken::default(),
        ),
        Err(FlowError::NodeLimit)
    );
    assert_eq!(
        BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default().with_max_boxes(1),
            &fonts,
            &CancellationToken::default(),
        ),
        Err(FlowError::BoxLimit)
    );
    assert_eq!(
        BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default().with_max_depth(1),
            &fonts,
            &CancellationToken::default(),
        ),
        Err(FlowError::DepthLimit)
    );
    assert_eq!(
        BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default().with_max_text_units(2),
            &fonts,
            &CancellationToken::default(),
        ),
        Err(FlowError::TextLimit)
    );
    assert_eq!(
        BlockLayout::compute_with_fonts(
            &tree,
            viewport,
            LayoutLimits::default().with_max_flow_work(1),
            &fonts,
            &CancellationToken::default(),
        ),
        Err(FlowError::WorkLimit)
    );
    assert_eq!(
        BlockLayout::compute(
            &tree,
            viewport,
            LayoutLimits::default().with_max_text_units(2),
            &CancellationToken::default(),
        ),
        Err(FlowError::TextLimit)
    );

    // Dump byte budget still fails atomically.
    let layout = BlockLayout::compute_with_fonts(
        &tree,
        viewport,
        LayoutLimits::default(),
        &fonts,
        &CancellationToken::default(),
    )
    .unwrap();
    assert_eq!(layout.dump(4), Err(FlowError::OutputLimit));

    // Empty document also lays out cleanly.
    let (_, empty_tree) = build_page("", "");
    assert!(
        BlockLayout::compute_with_fonts(
            &empty_tree,
            viewport,
            LayoutLimits::default(),
            &fonts,
            &CancellationToken::default(),
        )
        .is_ok()
    );
}
