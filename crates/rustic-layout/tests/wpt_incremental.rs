//! `layout.incremental` conformance: incremental relayout equals a full
//! layout on every page of the pinned css-flexbox, css-grid and css-tables
//! WPT corpora (the same pages as `wpt_flexbox.rs`, `wpt_grid.rs` and
//! `wpt_tables.rs`).
//!
//! Each page is laid out twice: as written, and with its top-level `div`s
//! made layout boundaries (`contain: content` with a fixed size). Then its
//! text nodes are rewritten and its elements gain a class that changes
//! their padding, one at a time; after each change [`IncrementalLayout`]
//! must equal a full layout of the same tree exactly. Pages (or steps)
//! whose full layout fails with a typed error are skipped, since there is
//! nothing to compare.

use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_css::CssParser;
use rustic_dom::{Document, NodeId, NodeKind, QualifiedName};
use rustic_html::HtmlDocumentParser;
use rustic_layout::{BlockLayout, BoxTree, CssSize, IncrementalLayout, LayoutLimits, Relayout};
use rustic_style::{
    Cascade, ComputeContext, MatchContext, Origin, StyleSheet, document_cascade, style_tree,
};
use rustic_text::FontDatabase;
use rustic_text::bundled::test_database;

const CORPORA: [&str; 3] = [
    include_str!("fixtures/wpt-flexbox/cases.txt"),
    include_str!("fixtures/wpt-grid/cases.txt"),
    include_str!("fixtures/wpt-tables/cases.txt"),
];

/// Steps per page and kind of change.
const MAX_STEPS: usize = 4;

const BOUNDARIES: &str = "body > div { contain: content; width: 700px; height: 500px; }";
const CHANGED: &str = ".rustic-incremental { padding: 3px 1.5px; }";

fn pages() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for corpus in CORPORA {
        let mut current: Option<(String, String)> = None;
        for line in corpus.lines() {
            if let Some(path) = line.strip_prefix("#test ") {
                current = Some((path.to_owned(), String::new()));
            } else if line.starts_with("#selector ") {
            } else if line == "#end" {
                out.extend(current.take());
            } else if let Some((_, html)) = current.as_mut() {
                html.push_str(line);
                html.push('\n');
            }
        }
    }
    out
}

struct Page {
    doc: Document,
    css: CssParser,
    cascade: Cascade,
    context: ComputeContext,
    fonts: FontDatabase,
    viewport: CssSize,
}

impl Page {
    fn new(html: &str, extra: &str) -> Option<Self> {
        let mut parser = HtmlDocumentParser::default();
        parser.feed(html.as_bytes()).ok()?;
        let doc = parser.finish().ok()?.into_document();
        let css = CssParser::default();
        let (mut cascade, _) = document_cascade(&doc, &css).ok()?;
        let (sheet, _) =
            StyleSheet::parse(&css, &format!("{CHANGED}{extra}"), Origin::Author).ok()?;
        cascade.push(sheet);
        Some(Self {
            doc,
            css,
            cascade,
            context: ComputeContext {
                viewport_width: 800.0,
                viewport_height: 600.0,
                ..ComputeContext::with_fonts(Arc::new(test_database()))
            },
            fonts: test_database(),
            viewport: CssSize::new(800.0, 600.0).unwrap(),
        })
    }

    fn tree(&self) -> Option<BoxTree> {
        let styles = style_tree(
            &self.doc,
            self.doc.root(),
            &self.cascade,
            &self.css,
            &MatchContext::html(),
            &self.context,
        )
        .ok()?;
        BoxTree::build(
            &self.doc,
            self.doc.root(),
            &styles,
            LayoutLimits::default(),
            &CancellationToken::default(),
        )
        .ok()
    }

    fn full(&self, tree: &BoxTree) -> Option<BlockLayout> {
        BlockLayout::compute_with_fonts(
            tree,
            self.viewport,
            LayoutLimits::default(),
            &self.fonts,
            &CancellationToken::default(),
        )
        .ok()
    }

    fn nodes(&self, text: bool) -> Vec<NodeId> {
        self.doc
            .walk(self.doc.root())
            .unwrap()
            .map(|(id, _)| id)
            .filter(|&id| match self.doc.node(id).unwrap().kind() {
                NodeKind::Text(t) => text && !t.as_units().iter().all(|&u| u <= 0x20),
                NodeKind::Element(e) => !text && e.name().local() != "html",
                _ => false,
            })
            .collect()
    }
}

#[derive(Default)]
struct Tally {
    pages: usize,
    updates: usize,
    subtree: usize,
}

/// Run the changes on one page variant; `Err` describes a parity failure.
fn run(path: &str, html: &str, extra: &str, tally: &mut Tally) -> Result<(), String> {
    let Some(mut page) = Page::new(html, extra) else {
        return Ok(());
    };
    let Some(tree) = page.tree() else {
        return Ok(());
    };
    if page.full(&tree).is_none() {
        return Ok(());
    }
    let start = |page: &Page, tree| {
        IncrementalLayout::new(
            tree,
            page.viewport,
            LayoutLimits::default(),
            Some(&page.fonts),
            &CancellationToken::default(),
        )
        .ok()
    };
    let mut layout = start(&page, tree);
    tally.pages += 1;
    let texts = page.nodes(true);
    let elements = page.nodes(false);
    let changes = texts
        .iter()
        .take(MAX_STEPS)
        .map(|&t| (t, true))
        .chain(elements.iter().rev().take(MAX_STEPS).map(|&e| (e, false)));
    for (step, (node, text)) in changes.enumerate() {
        if text {
            let _ = page
                .doc
                .set_character_data(node, "rewritten text, long enough to wrap twice");
        } else {
            let _ = page.doc.set_attribute(
                node,
                QualifiedName::from_parsed(None, None, "class").unwrap(),
                "rustic-incremental",
            );
        }
        let Some(tree) = page.tree() else {
            return Ok(());
        };
        let Some(full) = page.full(&tree) else {
            layout = None;
            continue;
        };
        let Some(current) = layout.as_mut() else {
            layout = start(&page, tree);
            continue;
        };
        let how = current
            .update(
                tree,
                page.viewport,
                LayoutLimits::default(),
                Some(&page.fonts),
                &CancellationToken::default(),
            )
            .map_err(|e| format!("{path} step {step}: {e}"))?;
        tally.updates += 1;
        if matches!(how, Relayout::Subtree { .. }) {
            tally.subtree += 1;
        }
        if current.layout() != &full {
            return Err(format!(
                "{path} step {step} ({extra:?}): {how:?} differs from a full layout"
            ));
        }
    }
    Ok(())
}

#[test]
fn incremental_layout_equals_full_layout_on_the_pinned_wpt_layout_pages() {
    let mut tally = Tally::default();
    let mut failures = Vec::new();
    for (path, html) in pages() {
        for extra in ["", BOUNDARIES] {
            if let Err(why) = run(&path, &html, extra, &mut tally) {
                failures.push(why);
            }
        }
    }
    println!(
        "{} page layouts, {} updates, {} subtree relayouts",
        tally.pages, tally.updates, tally.subtree
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Every page of the three corpora takes part, and the boundary
    // variant exercises subtree relayout.
    assert!(tally.pages >= 500, "{} page layouts", tally.pages);
    assert!(tally.subtree >= 100, "{} subtree relayouts", tally.subtree);
}
