//! `layout.incremental`: [`IncrementalLayout`] updates equal full layouts
//! of the same box tree exactly, and relay out only a layout boundary's
//! subtree when every change is inside one.

use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_css::CssParser;
use rustic_dom::{Document, DomString, NodeId, NodeKind, QualifiedName};
use rustic_html::HtmlDocumentParser;
use rustic_layout::{BlockLayout, BoxTree, CssSize, IncrementalLayout, LayoutLimits, Relayout};
use rustic_style::{
    ComputeContext, MatchContext, Origin, StyleSheet, document_cascade, style_tree,
};
use rustic_text::FontDatabase;
use rustic_text::bundled::test_database;

const RESET: &str = "* { margin:0; font-size:10px; } ";

struct Page {
    doc: Document,
    css: String,
    fonts: FontDatabase,
    viewport: CssSize,
}

impl Page {
    fn new(html: &str, css: &str) -> Self {
        let mut parser = HtmlDocumentParser::default();
        parser.feed(html.as_bytes()).unwrap();
        Self {
            doc: parser.finish().unwrap().into_document(),
            css: format!("{RESET}{css}"),
            fonts: test_database(),
            viewport: CssSize::new(400.0, 300.0).unwrap(),
        }
    }

    fn tree(&self) -> BoxTree {
        let parser = CssParser::default();
        let (mut cascade, _) = document_cascade(&self.doc, &parser).unwrap();
        let (sheet, diagnostics) = StyleSheet::parse(&parser, &self.css, Origin::Author).unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        cascade.push(sheet);
        let context = ComputeContext::with_fonts(Arc::new(test_database()));
        let styles = style_tree(
            &self.doc,
            self.doc.root(),
            &cascade,
            &parser,
            &MatchContext::html(),
            &context,
        )
        .unwrap();
        BoxTree::build(
            &self.doc,
            self.doc.root(),
            &styles,
            LayoutLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap()
    }

    fn full(&self, tree: &BoxTree) -> BlockLayout {
        BlockLayout::compute_with_fonts(
            tree,
            self.viewport,
            LayoutLimits::default(),
            &self.fonts,
            &CancellationToken::default(),
        )
        .unwrap()
    }

    fn start(&self) -> IncrementalLayout {
        IncrementalLayout::new(
            self.tree(),
            self.viewport,
            LayoutLimits::default(),
            Some(&self.fonts),
            &CancellationToken::default(),
        )
        .unwrap()
    }

    /// Update `layout` to the current DOM and check it against a full
    /// layout of the same tree.
    fn update(&self, layout: &mut IncrementalLayout) -> Relayout {
        let tree = self.tree();
        let full = self.full(&tree);
        let how = layout
            .update(
                tree,
                self.viewport,
                LayoutLimits::default(),
                Some(&self.fonts),
                &CancellationToken::default(),
            )
            .unwrap();
        assert_eq!(layout.layout(), &full, "{how:?}");
        assert_eq!(
            layout.layout().fragment_tree(),
            full.fragment_tree(),
            "{how:?}"
        );
        how
    }

    fn by_id(&self, id: &str) -> NodeId {
        let doc = &self.doc;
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

    fn set_text(&mut self, id: &str, text: &str) {
        let node = self.by_id(id);
        self.doc
            .replace_children_with_text(node, DomString::from(text))
            .unwrap();
    }

    fn append(&mut self, id: &str, tag: &str, text: &str) -> NodeId {
        let parent = self.by_id(id);
        let element = self
            .doc
            .create_element(QualifiedName::html(tag).unwrap())
            .unwrap();
        let t = self.doc.create_text(DomString::from(text)).unwrap();
        self.doc.append_child(element, t).unwrap();
        self.doc.append_child(parent, element).unwrap();
        element
    }

    fn set_attribute(&mut self, id: &str, name: &str, value: &str) {
        let node = self.by_id(id);
        self.doc
            .set_attribute(
                node,
                QualifiedName::from_parsed(None, None, name).unwrap(),
                DomString::from(value),
            )
            .unwrap();
    }
}

const PAGE: &str = "<body><p id=before>Some text before the box that wraps over lines</p>\
    <div id=wrap><span>inline</span><div id=box><p id=inner>Inside text</p>\
    <div id=list><p>one</p></div><span id=abs>abs</span></div>\
    <p id=after>Text after the box</p><div class=float>float</div>\
    <div id=later>later block</div></div></body>";

const CSS: &str = "body { padding: 1.7px 3.3px; } #wrap { margin: 2.15px 7.1px; }\
    #box { width: 150.5px; height: 80.25px; overflow: hidden; margin: 3.3px auto 1.1px;\
    padding: 2.2px; border: 1.5px solid; position: relative; }\
    #abs { position: absolute; top: 4.4px; left: 5.5px; }\
    .float { float: right; width: 40.3px; height: 30px; }\
    p { margin: 1.3px 0; }";

#[test]
fn an_unchanged_tree_reuses_its_layout() {
    let page = Page::new(PAGE, CSS);
    let mut layout = page.start();
    assert_eq!(page.update(&mut layout), Relayout::Reused);
}

#[test]
fn a_text_change_inside_a_boundary_relays_out_only_its_subtree() {
    let mut page = Page::new(PAGE, CSS);
    let mut layout = page.start();
    page.set_text(
        "inner",
        "Much longer replacement text that now wraps over several lines in the box",
    );
    let how = page.update(&mut layout);
    assert!(matches!(how, Relayout::Subtree { .. }), "{how:?}");
}

#[test]
fn insertions_and_removals_inside_a_boundary_shift_later_indexes() {
    let mut page = Page::new(PAGE, CSS);
    let mut layout = page.start();
    for k in 0..4 {
        page.append("list", "p", &format!("item {k} with words"));
        let how = page.update(&mut layout);
        assert!(matches!(how, Relayout::Subtree { .. }), "{k}: {how:?}");
    }
    let list = page.by_id("list");
    let first = page.doc.children(list).unwrap().next().unwrap();
    page.doc.detach(first).unwrap();
    let how = page.update(&mut layout);
    assert!(matches!(how, Relayout::Subtree { .. }), "{how:?}");
}

#[test]
fn style_changes_inside_a_boundary_relay_out_its_subtree() {
    let mut page = Page::new(
        PAGE,
        &format!("{CSS} .wide {{ padding-left: 12.7px; float: left; }}"),
    );
    let mut layout = page.start();
    page.set_attribute("inner", "class", "wide");
    let how = page.update(&mut layout);
    assert!(matches!(how, Relayout::Subtree { .. }), "{how:?}");
}

#[test]
fn changes_outside_any_boundary_relay_out_everything() {
    let mut page = Page::new(PAGE, CSS);
    let mut layout = page.start();
    page.set_text(
        "after",
        "Different text after the box, now long enough to wrap",
    );
    assert_eq!(page.update(&mut layout), Relayout::Full);
    // A change to the boundary's own size is outside it too.
    page.set_attribute("box", "style", "height: 120px");
    assert_eq!(page.update(&mut layout), Relayout::Full);
}

#[test]
fn boxes_that_could_affect_the_outside_disqualify_a_boundary() {
    // An absolutely positioned box whose containing block is outside.
    let css = format!("{CSS} #box {{ position: static; }}");
    let mut page = Page::new(PAGE, &css);
    let mut layout = page.start();
    page.set_text("inner", "changed");
    assert_eq!(page.update(&mut layout), Relayout::Full);
    // Auto height: the content sizes the box.
    let css = format!("{CSS} #box {{ height: auto; }}");
    let mut page = Page::new(PAGE, &css);
    let mut layout = page.start();
    page.set_text("inner", "changed");
    assert_eq!(page.update(&mut layout), Relayout::Full);
    // Visible overflow.
    let css = format!("{CSS} #box {{ overflow: visible; }}");
    let mut page = Page::new(PAGE, &css);
    let mut layout = page.start();
    page.set_text("inner", "changed");
    assert_eq!(page.update(&mut layout), Relayout::Full);
    // A flex ancestor.
    let css = format!("{CSS} #wrap {{ display: flex; flex-wrap: wrap; }}");
    let mut page = Page::new(PAGE, &css);
    let mut layout = page.start();
    page.set_text("inner", "changed");
    assert_eq!(page.update(&mut layout), Relayout::Full);
}

#[test]
fn nested_boundaries_relay_out_the_innermost() {
    let html = "<body><div id=outer><div id=a><p id=t>text</p></div><div id=b>b</div></div></body>";
    let css = "#outer, #a, #b { overflow: auto; width: 200px; height: 100px; }\
        #a { width: 100.5px; height: 50.5px; margin-left: 9.9px; }";
    let mut page = Page::new(html, css);
    let mut layout = page.start();
    page.set_text("t", "new text in the inner box that wraps");
    match page.update(&mut layout) {
        Relayout::Subtree { boundary, boxes } => {
            let tree = layout.tree();
            assert_eq!(tree.boxes()[boundary].node(), page.by_id("a"));
            assert_eq!(boxes, 3);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_viewport_change_relays_out_everything() {
    let mut page = Page::new(PAGE, CSS);
    let mut layout = page.start();
    page.viewport = CssSize::new(300.0, 200.0).unwrap();
    assert_eq!(page.update(&mut layout), Relayout::Full);
}

#[test]
fn containment_makes_auto_sized_boxes_layout_boundaries() {
    let html = "<body><p>before</p><div id=card><p id=t>card text</p><div id=pin>pin</div></div>\
        <p>after</p></body>";
    let css = "#card { contain: strict; contain-intrinsic-height: 40.5px; margin: 3.3px 11.7px; }\
        #pin { position: fixed; top: 2px; left: 3px; }";
    let mut page = Page::new(html, css);
    let mut layout = page.start();
    page.set_text(
        "t",
        "card text that is now long enough to wrap onto more lines",
    );
    let how = page.update(&mut layout);
    assert!(matches!(how, Relayout::Subtree { .. }), "{how:?}");
    // Without paint containment the content may overflow the box.
    let mut page = Page::new(html, &css.replace("strict", "size layout"));
    let mut layout = page.start();
    page.set_text("t", "changed");
    assert_eq!(page.update(&mut layout), Relayout::Full);
}
