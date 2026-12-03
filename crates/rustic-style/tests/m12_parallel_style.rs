use std::collections::HashMap;

use rustic_css::{CssParser, NamespaceMap};
use rustic_html::HtmlDocumentParser;
use rustic_style::parallel::{
    AncestorBloomFilter, ParallelStyleConfig, StyleCacheLimits, StyleMatchCache, StyleShareKey,
    hash_computed_style, resolve_style_parallel, resolve_style_parallel_with_sizes,
};
use rustic_style::{
    Cascade, ComputeContext, ComputedStyle, ContainerSize, DomElement, ElementStyle, MatchContext,
    Origin, StyleSheet, dump_computed_styles, html_user_agent_sheet, matches_complex, style_tree,
    style_tree_with_sizes,
};

fn parse_html(html: &str) -> rustic_dom::Document {
    let mut parser = HtmlDocumentParser::default();
    parser.feed(html.as_bytes()).expect("feed html");
    parser.finish().expect("finish html").into_document()
}

fn make_cascade(css: &str, include_ua: bool) -> (Cascade, CssParser) {
    let parser = CssParser::default();
    let mut cascade = Cascade::new();
    if include_ua {
        cascade.push(html_user_agent_sheet(&parser));
    }
    let (sheet, _) = StyleSheet::parse(&parser, css, Origin::Author).expect("parse css");
    cascade.push(sheet);
    (cascade, parser)
}

#[test]
fn bloom_filter_zero_false_negatives_and_fast_rejection() {
    let html = r#"
        <!doctype html>
        <html>
          <body id="AppRoot" class="theme-dark layout-wide">
            <main id="content" class="primary">
              <section class="card featured">
                <article id="post-1" class="entry">
                  <header class="hdr"><h1>Title</h1></header>
                  <p class="lead"><span>Text</span></p>
                </article>
              </section>
            </main>
          </body>
        </html>
    "#;
    let doc = parse_html(html);
    let parser = CssParser::default();
    let ns = NamespaceMap::new();
    let cx = MatchContext::html();
    let cx_quirks = MatchContext {
        quirks: true,
        ..MatchContext::html()
    };

    let selectors = [
        "body span",
        "BODY span",
        "#AppRoot span",
        "#approot span",
        ".theme-dark span",
        ".THEME-DARK span",
        ".layout-wide .card span",
        "main#content > section.featured article#post-1 p.lead > span",
        "header + p > span",
        "header ~ p span",
        "section > article header + p span",
        "aside span",
        "#missing-id span",
        ".missing-class span",
        "footer > nav > ul > li span",
        "article.entry > .missing p span",
        "div.nope + p > span",
    ];

    let mut rejected_count = 0usize;
    for (id, _) in doc.walk(doc.root()).expect("walk") {
        let Some(el) = DomElement::new(&doc, id) else {
            continue;
        };
        let bloom = AncestorBloomFilter::from_ancestors(el);
        for sel_src in selectors {
            let list = parser
                .selector_list(sel_src, &ns)
                .expect("selector list")
                .value
                .expect("valid selector");
            for complex in list.selectors() {
                let matched_std = matches_complex(complex, el, &cx);
                let matched_quirks = matches_complex(complex, el, &cx_quirks);
                let might_match = bloom.might_match_ancestors(complex);
                if matched_std || matched_quirks {
                    assert!(
                        might_match,
                        "Bloom filter had false negative for selector `{sel_src}` on element `{}`",
                        rustic_style::ElementView::local_name(&el)
                    );
                }
                if !might_match {
                    rejected_count += 1;
                }
            }
        }
    }
    assert!(
        rejected_count > 0,
        "Bloom filter should fast-reject impossible ancestor selectors"
    );
}

#[test]
fn bloom_filter_push_pop_and_counter_saturation_never_false_negative() {
    let mut filter = AncestorBloomFilter::new();
    filter.push_tag("section");
    filter.push_id("Hero");
    filter.push_class("Badge");
    assert!(filter.might_contain_tag("SECTION"));
    assert!(filter.might_contain_id("hero"));
    assert!(filter.might_contain_class("badge"));

    filter.pop_class("badge");
    filter.pop_id("hero");
    filter.pop_tag("section");
    assert_eq!(filter.bitmask(), [0; 4]);

    // Saturate counter past u8::MAX (255): popping must keep bit pinned so no
    // false negative is ever introduced.
    for _ in 0..300 {
        filter.push_class("deep-nest");
    }
    for _ in 0..299 {
        filter.pop_class("deep-nest");
    }
    assert!(
        filter.might_contain_class("deep-nest"),
        "saturated counter must stay set until cleared"
    );
    filter.clear();
    assert_eq!(filter.bitmask(), [0; 4]);
    assert_eq!(filter.depth(), 0);
}

#[test]
fn style_match_cache_hits_evictions_and_invalidation() {
    let doc = parse_html("<div><p class='a b'>one</p><p class='b a'>two</p></div>");
    let (cascade, parser) = make_cascade("p { color: red; }", false);
    let styles = style_tree(
        &doc,
        doc.root(),
        &cascade,
        &parser,
        &MatchContext::html(),
        &ComputeContext::default(),
    )
    .expect("style_tree");
    let sample: ElementStyle = styles.last().expect("has p style").clone();
    let parent_hash = hash_computed_style(&ComputedStyle::initial());

    // Exact zero-capacity bound retains nothing.
    let mut zero_cache = StyleMatchCache::new(StyleCacheLimits::default().with_max_entries(0));
    let k0 = StyleShareKey::new("p", None, vec!["a".into()], 1, 0, parent_hash);
    assert_eq!(zero_cache.insert(k0.clone(), sample.clone()), None);
    assert_eq!(zero_cache.len(), 0);
    assert_eq!(zero_cache.get(&k0), None);
    assert_eq!(zero_cache.stats().misses, 1);

    // Bounded cache of 2 entries: sharing hits, FIFO eviction and invalidation.
    let mut cache = StyleMatchCache::new(StyleCacheLimits::default().with_max_entries(2));
    let k1 = StyleShareKey::new("p", None, vec!["b".into(), "a".into()], 42, 0, parent_hash);
    let k1_reordered =
        StyleShareKey::new("p", None, vec!["a".into(), "b".into()], 42, 0, parent_hash);
    assert_eq!(k1, k1_reordered, "classes must be canonicalized by sorting");

    let k2 = StyleShareKey::new("div", Some("main".into()), vec![], 7, 0, parent_hash);
    let k3 = StyleShareKey::new("span", None, vec!["tag".into()], 9, 1, parent_hash);

    assert_eq!(cache.get(&k1), None);
    let idx1 = cache.insert(k1.clone(), sample.clone()).expect("insert k1");
    assert_eq!(cache.get(&k1_reordered), Some(idx1));
    assert!(cache.style_at(idx1).is_some());
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.stats().hits, 1);
    assert_eq!(cache.stats().misses, 1);
    assert_eq!(cache.stats().evictions, 0);

    let _idx2 = cache.insert(k2.clone(), sample.clone()).expect("insert k2");
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.stats().evictions, 0);

    // Inserting k3 evicts oldest entry (k1), keeping exact bound len() == 2.
    let _idx3 = cache.insert(k3.clone(), sample.clone()).expect("insert k3");
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.capacity(), 2);
    assert_eq!(cache.stats().evictions, 1);
    assert_eq!(cache.get(&k1), None, "k1 should have been evicted");
    assert!(cache.get(&k2).is_some(), "k2 should remain");
    assert!(cache.get(&k3).is_some(), "k3 should remain");

    // Stylesheet mutation triggers full invalidation and bumps generation.
    assert_eq!(cache.generation(), 0);
    cache.invalidate();
    assert_eq!(cache.generation(), 1);
    assert!(cache.is_empty());
    assert_eq!(cache.stats().invalidations, 1);
    assert_eq!(cache.get(&k2), None);
    assert_eq!(cache.get(&k3), None);
}

fn build_large_multi_subtree_html(sections: usize, cards_per_section: usize) -> String {
    let mut html = String::from("<!doctype html><html><head><title>Perf</title></head><body>");
    for s in 0..sections {
        html.push_str(&format!(
            "<section class=\"panel panel-{}\" data-sec=\"{}\"><h2>Section {}</h2><div class=\"grid\">",
            s % 3,
            s,
            s
        ));
        for c in 0..cards_per_section {
            let extra = if c % 5 == 0 { " featured" } else { "" };
            let inline = if c % 7 == 0 {
                " style=\"padding: 12px; color: #224466;\""
            } else {
                ""
            };
            html.push_str(&format!(
                "<article class=\"card{extra}\"{inline}>\
                   <header class=\"card-hdr\"><span class=\"badge\">New</span><h3>Card</h3></header>\
                   <p class=\"copy\">Body text with <a href=\"#item\">link</a> and <em>emphasis</em>.</p>\
                   <footer class=\"card-ftr\"><span class=\"meta\">ok</span><span class=\"meta\">ok</span></footer>\
                 </article>"
            ));
        }
        html.push_str("</div></section>");
    }
    html.push_str("</body></html>");
    html
}

#[test]
fn parallel_style_matches_sequential_identically_across_thread_counts() {
    let html = build_large_multi_subtree_html(8, 20);
    let doc = parse_html(&html);
    let css = r#"
        :root { font-size: 16px; --accent: #336699; }
        body { margin: 0; font-family: sans-serif; color: #111; }
        section.panel { padding: 1rem; margin-bottom: 12px; }
        section.panel-0 { background-color: #f8f8f8; }
        section.panel-1 { background-color: #f0f4f8; }
        section.panel-2 { background-color: #f8f4f0; }
        .grid > article.card { border: 1px solid #ccc; margin: 4px; padding: 8px; }
        section.panel article.featured { border-color: var(--accent); }
        article.card .badge { font-size: 0.75rem; font-weight: bold; }
        article.card .badge::before { content: "["; color: var(--accent); }
        article.card .badge::after { content: "]"; color: var(--accent); }
        article.card p.copy a { color: var(--accent); }
        footer.card-ftr span.meta { font-size: 12px; color: #555; }
        /* Selectors whose ancestors do not exist -> exercise Bloom rejection */
        aside.sidebar nav.menu ul li a { color: purple; }
        #nonexistent-modal .dialog-body > p { display: none; }
        table.data-grid > tbody > tr > td.cell { padding: 2px; }
    "#;
    let (cascade, parser) = make_cascade(css, true);
    let cx = MatchContext::html();
    let compute = ComputeContext::default();

    let sequential = style_tree(&doc, doc.root(), &cascade, &parser, &cx, &compute)
        .expect("sequential style_tree");
    let seq_dump = dump_computed_styles(&doc, &sequential, 4 * 1024 * 1024).expect("dump");
    assert!(sequential.len() > 1000);

    for threads in [1usize, 2, 4] {
        let config = ParallelStyleConfig::default()
            .with_max_threads(threads)
            .with_min_subtree_nodes(16)
            .with_cache_limits(StyleCacheLimits::default().with_max_entries(512));
        let parallel =
            resolve_style_parallel(&doc, doc.root(), &cascade, &parser, &cx, &compute, &config)
                .expect("parallel style resolution");

        assert_eq!(
            parallel.styles.len(),
            sequential.len(),
            "thread count {threads}: element count mismatch"
        );
        assert_eq!(
            parallel.styles, sequential,
            "thread count {threads}: ElementStyle mismatch against sequential style_tree"
        );
        assert_eq!(
            dump_computed_styles(&doc, &parallel.styles, 4 * 1024 * 1024).expect("dump"),
            seq_dump,
            "thread count {threads}: computed style dump not byte-identical"
        );
        assert_eq!(parallel.stats.elements_styled as usize, sequential.len());
        assert!(
            parallel.stats.bloom_rejections > 0,
            "thread count {threads}: expected Bloom filter rejections"
        );
        assert!(
            parallel.stats.hits > 0,
            "thread count {threads}: expected StyleMatchCache hits on repeated cards"
        );
        if threads > 1 {
            assert_eq!(
                parallel.stats.threads_used, threads,
                "expected {threads} parallel worker threads to participate"
            );
        } else {
            assert_eq!(parallel.stats.threads_used, 1);
        }
    }
}

#[test]
fn parallel_style_matches_sequential_with_structural_sibling_and_has_selectors() {
    let mut html = String::from("<!doctype html><html><body>");
    for s in 0..6 {
        html.push_str("<div class=\"group\"><ul>");
        for i in 0..12 {
            let flag = if (s + i) % 3 == 0 {
                "<em class=\"flag\">!</em>"
            } else {
                ""
            };
            html.push_str(&format!("<li><span>item {i}</span>{flag}</li>"));
        }
        html.push_str("</ul></div>");
    }
    html.push_str("</body></html>");

    let doc = parse_html(&html);
    let css = r#"
        ul > li:nth-child(odd) { color: navy; }
        ul > li:first-child { font-weight: bold; }
        ul > li + li { margin-top: 4px; }
        li:has(.flag) { background-color: yellow; }
        li:has(.flag) > span { color: red; }
    "#;
    let (cascade, parser) = make_cascade(css, true);
    let cx = MatchContext::html();
    let compute = ComputeContext::default();

    let sequential = style_tree(&doc, doc.root(), &cascade, &parser, &cx, &compute)
        .expect("sequential style_tree");

    for threads in [1usize, 2, 4] {
        let config = ParallelStyleConfig::default()
            .with_max_threads(threads)
            .with_min_subtree_nodes(8);
        let parallel =
            resolve_style_parallel(&doc, doc.root(), &cascade, &parser, &cx, &compute, &config)
                .expect("parallel style resolution");
        assert_eq!(
            parallel.styles, sequential,
            "structural/sibling/:has() styles must match sequential at {threads} threads"
        );
    }
}

#[test]
fn parallel_style_matches_sequential_with_container_queries() {
    let mut html = String::from("<!doctype html><html><body>");
    for i in 0..4 {
        html.push_str(&format!(
            "<div class=\"box\" id=\"c{i}\"><p class=\"item\"><span>{i}</span></p><p class=\"item\"><span>{i}</span></p></div>"
        ));
    }
    html.push_str("</body></html>");

    let doc = parse_html(&html);
    let css = r#"
        .box { container-type: inline-size; }
        .item { color: black; }
        @container (min-width: 300px) {
            .item { color: green; }
        }
    "#;
    let (cascade, parser) = make_cascade(css, true);
    let cx = MatchContext::html();
    let compute = ComputeContext::default();

    let mut sizes = HashMap::new();
    for (id, _) in doc.walk(doc.root()).expect("walk") {
        if let Some(el) = DomElement::new(&doc, id) {
            if let Some(attr) = rustic_style::ElementView::attributes(&el)
                .find(|a| a.namespace.is_none() && a.local == "id")
            {
                let id_str = String::from_utf16_lossy(attr.value);
                let width = if id_str == "c1" || id_str == "c3" {
                    400.0
                } else {
                    200.0
                };
                sizes.insert(
                    id,
                    ContainerSize {
                        width,
                        height: 100.0,
                    },
                );
            }
        }
    }

    let sequential =
        style_tree_with_sizes(&doc, doc.root(), &cascade, &parser, &cx, &compute, &sizes)
            .expect("sequential style_tree_with_sizes");
    let config = ParallelStyleConfig::default()
        .with_max_threads(4)
        .with_min_subtree_nodes(4);
    let parallel = resolve_style_parallel_with_sizes(
        &doc,
        doc.root(),
        &cascade,
        &parser,
        &cx,
        &compute,
        &sizes,
        &config,
    )
    .expect("parallel style_with_sizes");

    assert_eq!(parallel.styles, sequential);
}
