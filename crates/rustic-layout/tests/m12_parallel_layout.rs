use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_css::{CssParser, WritingMode};
use rustic_dom::{Document, DomString, NodeId, NodeKind, QualifiedName};
use rustic_html::HtmlDocumentParser;
use rustic_layout::parallel::{
    CachedSubtreeLayout, LayoutCache, LayoutCacheKey, LayoutCacheLimits, ParallelLayoutConfig,
    layout_subtrees_parallel, layout_subtrees_parallel_checked,
};
use rustic_layout::{BlockLayout, BoxTree, CssPoint, CssPx, CssSize, LayoutLimits};
use rustic_style::{
    ComputeContext, MatchContext, Origin, StyleSheet, document_cascade, style_tree,
};
use rustic_text::FontDatabase;
use rustic_text::bundled::test_database;

const RESET: &str = "* { margin: 0; padding: 0; box-sizing: border-box; font-size: 12px; } ";

struct Page {
    doc: Document,
    css: String,
    fonts: FontDatabase,
    viewport: CssSize,
}

impl Page {
    fn new(html: &str, css: &str) -> Self {
        let mut parser = HtmlDocumentParser::default();
        parser.feed(html.as_bytes()).expect("feed html");
        Self {
            doc: parser.finish().expect("finish html").into_document(),
            css: format!("{RESET}{css}"),
            fonts: test_database(),
            viewport: CssSize::new(800.0, 600.0).expect("viewport"),
        }
    }

    fn build_tree(&self) -> BoxTree {
        let parser = CssParser::default();
        let (mut cascade, _) = document_cascade(&self.doc, &parser).expect("document_cascade");
        let (sheet, diagnostics) =
            StyleSheet::parse(&parser, &self.css, Origin::Author).expect("parse css");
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
        .expect("style_tree");
        BoxTree::build(
            &self.doc,
            self.doc.root(),
            &styles,
            LayoutLimits::default(),
            &CancellationToken::default(),
        )
        .expect("box tree")
    }

    fn find_by_id(&self, target: &str) -> NodeId {
        for (id, _) in self.doc.walk(self.doc.root()).expect("walk") {
            let Ok(node) = self.doc.node(id) else {
                continue;
            };
            if let NodeKind::Element(el) = node.kind() {
                if let Some(attr) = el.attributes().iter().find(|a| a.name().local() == "id") {
                    if String::from_utf16_lossy(attr.value().as_units()) == target {
                        return id;
                    }
                }
            }
        }
        panic!("missing element with id `{target}`");
    }
}

#[test]
fn layout_cache_hits_misses_dirty_invalidation_and_exact_bounds() {
    let page = Page::new(
        "<!doctype html><html><body>\
           <div id='p1'><div id='c1'></div></div>\
           <div id='p2'><div id='c2'></div></div>\
           <div id='p3'><div id='c3'></div></div>\
         </body></html>",
        "div { width: 100px; height: 40px; }",
    );
    let tree = page.build_tree();
    let sample_layout = BlockLayout::compute(
        &tree,
        page.viewport,
        LayoutLimits::default(),
        &CancellationToken::default(),
    )
    .expect("sample layout");

    let p1 = page.find_by_id("p1");
    let c1 = page.find_by_id("c1");
    let p2 = page.find_by_id("p2");
    let c2 = page.find_by_id("c2");
    let p3 = page.find_by_id("p3");
    let c3 = page.find_by_id("c3");

    let sample_entry = CachedSubtreeLayout {
        min_content: 40.0,
        max_content: 100.0,
        origin: CssPoint::default(),
        containing_width: CssPx::new(800.0).expect("px"),
        layout: sample_layout,
    };

    // Exact zero-capacity bound retains nothing.
    let mut zero_cache = LayoutCache::new(LayoutCacheLimits::default().with_max_entries(0));
    let k1 = LayoutCacheKey::new(p1, 1, 200.0, 100.0, WritingMode::HorizontalTb, 0xaaa);
    assert!(!zero_cache.insert(k1, sample_entry.clone(), [p1, c1]));
    assert!(zero_cache.is_empty());
    assert!(zero_cache.get(&k1).is_none());

    // Bounded cache of 2 entries: hits, constraint misses, eviction and dirty invalidation.
    let mut cache = LayoutCache::new(LayoutCacheLimits::default().with_max_entries(2));
    assert!(cache.get(&k1).is_none());
    assert!(cache.insert(k1, sample_entry.clone(), [p1, c1]));
    assert!(cache.get(&k1).is_some());

    // Canonical -0.0 vs +0.0 width/height keys must match identically.
    let k_neg_zero = LayoutCacheKey::new(p1, 1, -0.0, -0.0, WritingMode::HorizontalTb, 0xaaa);
    let k_pos_zero = LayoutCacheKey::new(p1, 1, 0.0, 0.0, WritingMode::HorizontalTb, 0xaaa);
    assert_eq!(k_neg_zero, k_pos_zero);

    // Changing width, height, writing mode, style hash or generation misses.
    let k1_diff_width = LayoutCacheKey::new(p1, 1, 250.0, 100.0, WritingMode::HorizontalTb, 0xaaa);
    let k1_diff_style = LayoutCacheKey::new(p1, 1, 200.0, 100.0, WritingMode::HorizontalTb, 0xbbb);
    let k1_diff_mode = LayoutCacheKey::new(p1, 1, 200.0, 100.0, WritingMode::VerticalRl, 0xaaa);
    let k1_diff_gen = LayoutCacheKey::new(p1, 2, 200.0, 100.0, WritingMode::HorizontalTb, 0xaaa);
    assert!(cache.get(&k1_diff_width).is_none());
    assert!(cache.get(&k1_diff_style).is_none());
    assert!(cache.get(&k1_diff_mode).is_none());
    assert!(cache.get(&k1_diff_gen).is_none());

    let k2 = LayoutCacheKey::new(p2, 1, 200.0, 100.0, WritingMode::HorizontalTb, 0x222);
    let k3 = LayoutCacheKey::new(p3, 1, 200.0, 100.0, WritingMode::HorizontalTb, 0x333);
    assert!(cache.insert(k2, sample_entry.clone(), [p2, c2]));
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.stats().cache_evictions, 0);

    // Inserting k3 evicts oldest entry (k1), holding exact len() == 2.
    assert!(cache.insert(k3, sample_entry.clone(), [p3, c3]));
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.capacity(), 2);
    assert_eq!(cache.stats().cache_evictions, 1);
    assert!(cache.peek(&k1).is_none());
    assert!(cache.peek(&k2).is_some());
    assert!(cache.peek(&k3).is_some());

    // Dirtying descendant `c2` invalidates ancestor boundary `p2` while keeping `p3`.
    let evicted = cache.invalidate_node(c2);
    assert_eq!(evicted, 1);
    assert!(cache.peek(&k2).is_none());
    assert!(cache.peek(&k3).is_some());
    assert_eq!(cache.stats().cache_invalidations, 1);

    // Full clear evicts remaining entry.
    cache.clear();
    assert!(cache.is_empty());
    assert_eq!(cache.stats().cache_invalidations, 2);
}

fn build_panels_html(panel_count: usize) -> String {
    let mut html = String::from("<!doctype html><html><body><div class='header'>Header</div>");
    for i in 0..panel_count {
        html.push_str(&format!(
            "<div class='panel' id='panel-{i}'>\
               <div class='title'>Panel {i}</div>\
               <div class='inner' id='inner-{i}'>\
                 <div class='row'><span class='tag'>Item {i}</span> text run for layout</div>\
                 <div class='box'></div>\
                 <div class='abs'></div>\
               </div>\
             </div>"
        ));
    }
    html.push_str("<div class='footer'>Footer</div></body></html>");
    html
}

#[test]
fn parallel_layout_matches_sequential_identically_across_thread_counts() {
    let html = build_panels_html(12);
    let css = r#"
        body { width: 760px; }
        .header, .footer { height: 30px; padding: 4px; }
        .panel {
            contain: layout;
            width: 300px;
            height: 110px;
            overflow: hidden;
            margin-top: 8px;
            padding: 6px;
            border: 2px solid black;
            position: relative;
        }
        .title { height: 20px; margin-bottom: 4px; }
        .inner { padding: 4px; }
        .row { margin-bottom: 4px; }
        .tag { padding-left: 3px; padding-right: 3px; }
        .box { width: 80px; height: 24px; margin-top: 6px; }
        .abs { position: absolute; left: 200px; top: 10px; width: 40px; height: 20px; }
    "#;
    let page = Page::new(&html, css);
    let tree = page.build_tree();
    let limits = LayoutLimits::default();
    let cancel = CancellationToken::default();

    for threads in [1usize, 2, 4] {
        let mut cache = LayoutCache::default();
        let config = ParallelLayoutConfig::default()
            .with_max_threads(threads)
            .with_min_batch_size(2);

        // Cold pass: all 12 independent panels laid out across `threads` workers.
        let cold = layout_subtrees_parallel_checked(
            &tree,
            page.viewport,
            limits,
            Some(&page.fonts),
            &mut cache,
            &config,
            &cancel,
        )
        .expect("cold parallel layout must match sequential");

        assert_eq!(cold.boundaries_found, 12);
        assert!(!cold.stats.fell_back_to_full);
        assert_eq!(cold.stats.cache_misses, 12);
        assert_eq!(cold.stats.subtrees_reused_from_cache, 0);
        assert_eq!(cold.stats.threads_used, threads);
        if threads > 1 {
            assert_eq!(cold.stats.subtrees_laid_out_parallel, 12);
        }

        // Warm pass: every independent panel is served directly from `LayoutCache`.
        let warm = layout_subtrees_parallel_checked(
            &tree,
            page.viewport,
            limits,
            Some(&page.fonts),
            &mut cache,
            &config,
            &cancel,
        )
        .expect("warm cached layout must match sequential");

        assert_eq!(warm.boundaries_found, 12);
        assert!(!warm.stats.fell_back_to_full);
        assert_eq!(warm.stats.subtrees_reused_from_cache, 12);
        assert_eq!(warm.stats.cache_hits, 12);
        assert_eq!(warm.stats.cache_misses, 0);
        assert_eq!(warm.layout, cold.layout);
    }
}

#[test]
fn incremental_cache_reuse_after_localized_dom_edit() {
    let html = build_panels_html(8);
    let css = r#"
        body { width: 700px; }
        .header, .footer { height: 24px; }
        .panel {
            contain: layout;
            width: 280px;
            height: 100px;
            overflow: hidden;
            margin-top: 6px;
            padding: 4px;
            position: relative;
        }
        .box { width: 60px; height: 20px; }
        .abs { position: absolute; left: 180px; top: 8px; width: 30px; height: 16px; }
    "#;
    let mut page = Page::new(&html, css);
    let limits = LayoutLimits::default();
    let cancel = CancellationToken::default();
    let mut cache = LayoutCache::default();
    let config = ParallelLayoutConfig::default()
        .with_max_threads(4)
        .with_min_batch_size(2);

    let initial_tree = page.build_tree();
    let first = layout_subtrees_parallel_checked(
        &initial_tree,
        page.viewport,
        limits,
        Some(&page.fonts),
        &mut cache,
        &config,
        &cancel,
    )
    .expect("initial parallel layout");
    assert_eq!(first.boundaries_found, 8);
    assert_eq!(first.stats.cache_misses, 8);
    assert_eq!(cache.len(), 8);

    // Localized edit inside panel #3 only: append a new child box and invalidate.
    let inner_3 = page.find_by_id("inner-3");
    let extra = page
        .doc
        .create_element(QualifiedName::html("div").expect("div name"))
        .expect("create div");
    page.doc
        .set_attribute(
            extra,
            QualifiedName::from_parsed(None, None, "style").expect("style attr"),
            DomString::from("width: 120px; height: 18px; margin-top: 4px;"),
        )
        .expect("set style");
    page.doc.append_child(inner_3, extra).expect("append child");

    // Ancestor dirtying invalidates panel-3 while keeping the other 7 panels cached.
    let invalidated = cache.invalidate_node(inner_3);
    assert_eq!(invalidated, 1);
    assert_eq!(cache.len(), 7);

    let edited_tree = page.build_tree();
    let second = layout_subtrees_parallel_checked(
        &edited_tree,
        page.viewport,
        limits,
        Some(&page.fonts),
        &mut cache,
        &config,
        &cancel,
    )
    .expect("edited layout must match full sequential layout");

    assert_eq!(second.boundaries_found, 8);
    assert!(!second.stats.fell_back_to_full);
    assert_eq!(
        second.stats.subtrees_reused_from_cache, 7,
        "all 7 untouched panels should be reused from LayoutCache"
    );
    assert_eq!(
        second.stats.cache_misses, 1,
        "only the edited panel should miss and re-layout"
    );
    assert_ne!(
        second.layout, first.layout,
        "edited subtree must produce updated fragments"
    );
}

#[test]
fn parallel_layout_handles_flex_grid_and_unclipped_contain_layout() {
    let html = r#"
        <!doctype html>
        <html><body>
          <div class="flex-wrap">
            <div class="card"><div class="a"></div><div class="b"></div></div>
            <div class="card"><div class="a"></div><div class="b"></div></div>
            <div class="card"><div class="a"></div><div class="b"></div></div>
            <div class="card"><div class="a"></div><div class="b"></div></div>
          </div>
          <div class="grid-wrap">
            <div class="tile"><div class="a"></div></div>
            <div class="tile"><div class="a"></div></div>
            <div class="tile"><div class="a"></div></div>
            <div class="tile"><div class="a"></div></div>
          </div>
          <div class="unclipped">
            <div class="tall"></div>
          </div>
        </body></html>
    "#;
    let css = r#"
        body { width: 800px; }
        .flex-wrap { display: flex; flex-wrap: wrap; gap: 10px; }
        .card { contain: layout size; width: 150px; height: 80px; padding: 6px; }
        .grid-wrap { display: grid; grid-template-columns: 180px 180px; gap: 8px; margin-top: 12px; }
        .tile { contain: layout size; width: 160px; height: 60px; padding: 4px; }
        .unclipped { contain: layout; width: 200px; height: 50px; margin-top: 12px; }
        .tall { width: 250px; height: 120px; }
        .a { width: 50px; height: 20px; }
        .b { width: 70px; height: 25px; margin-top: 4px; }
    "#;
    let page = Page::new(html, css);
    let tree = page.build_tree();
    let limits = LayoutLimits::default();
    let cancel = CancellationToken::default();

    for threads in [1usize, 2, 4] {
        let mut cache = LayoutCache::default();
        let config = ParallelLayoutConfig::default()
            .with_max_threads(threads)
            .with_min_batch_size(2);
        let res = layout_subtrees_parallel_checked(
            &tree,
            page.viewport,
            limits,
            None,
            &mut cache,
            &config,
            &cancel,
        )
        .expect("flex/grid/unclipped contain:layout must match sequential");

        assert_eq!(res.boundaries_found, 9);
        assert!(!res.stats.fell_back_to_full);
        // Verify standalone non-checked entrypoint returns identical layout too.
        let again = layout_subtrees_parallel(
            &tree,
            page.viewport,
            limits,
            None,
            &mut cache,
            &config,
            &cancel,
        )
        .expect("warm parallel layout");
        assert_eq!(again.layout, res.layout);
        assert_eq!(again.stats.subtrees_reused_from_cache, 9);
    }
}
