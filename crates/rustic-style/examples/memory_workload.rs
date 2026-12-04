//! The PERF-10 memory workload (`perf.memory`): ten "tabs", each a parsed
//! and styled document kept alive together, and what they cost.
//!
//! ```sh
//! cargo run --release -p rustic-style --example memory_workload
//! ```
//!
//! Tabs 1-5 are the page-pipeline fixtures of `page_bench` (tiny, article,
//! large DOM, selectors, deep nesting), generated the same way; tabs 6-10
//! are site-corpus pages (`tests/corpus`) with the corpus stylesheet. Each
//! tab is parsed by the HTML parser and styled with the user-agent sheet,
//! the document's own sheets and its author sheet, and every tab stays
//! alive until the end, as tabs in one window do.
//!
//! It prints the inline sizes of the DOM node and style records, the
//! element and node counts, the computed-style storage the styles hold
//! (shared value groups counted once) and the process's resident memory
//! (`VmRSS`, Linux only) before and after loading the tabs. Resident
//! memory includes allocator slack and is a whole-process number; the
//! node and style figures are exact.

use std::fmt::Write as _;
use std::path::Path;

use rustic_css::CssParser;
use rustic_html::HtmlDocumentParser;
use rustic_style::{
    ComputeContext, ElementStyle, MatchContext, Origin, StyleSheet, document_cascade, style_tree,
};

/// Resident set size in KiB, from `/proc/self/status` (Linux).
fn resident_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn generated() -> Vec<(String, String, String)> {
    let base = "body { margin: 8px; font: 16px 'Rustic Test' }".to_owned();
    let tiny = "<!doctype html><title>t</title><h1>Hello</h1><p>One short paragraph.</p>";
    let mut article = String::from("<!doctype html><article>");
    for section in 0..40 {
        let _ = write!(article, "<h2>Section {section}</h2>");
        for paragraph in 0..5 {
            let _ = write!(
                article,
                "<p>Paragraph {paragraph} of section {section} has <em>emphasis</em>, \
                 <a href=#s{section}>a link</a> and enough ordinary words to wrap onto \
                 several lines at the viewport width.</p>"
            );
        }
    }
    article.push_str("</article>");
    let article_css = format!(
        "{base} h2 {{ font-size: 24px; margin: 16px 0 8px }} p {{ line-height: 1.4 }} \
         em {{ font-style: italic }} a {{ color: blue }}"
    );
    let mut large = String::from("<!doctype html><div>");
    for item in 0..5_000 {
        let _ = write!(large, "<p class=i{}>item {item}</p>", item % 10);
    }
    large.push_str("</div>");
    let large_css = format!("{base} p {{ margin: 0; padding: 1px }} .i3 {{ color: green }}");
    let mut selectors = String::from("<!doctype html><main>");
    for block in 0..400 {
        let _ = write!(
            selectors,
            "<section class=s{} data-k={}><div><span class=a>a</span><span class=b>b</span></div></section>",
            block % 16,
            block % 7
        );
    }
    selectors.push_str("</main>");
    let mut selectors_css = base.clone();
    for rule in 0..300 {
        let _ = write!(
            selectors_css,
            " main .s{} > div span.{}:nth-child({}) {{ margin-left: {}px }} \
             section[data-k=\"{}\"] div {{ padding-top: {}px }}",
            rule % 16,
            if rule % 2 == 0 { "a" } else { "b" },
            1 + rule % 2,
            rule % 5,
            rule % 7,
            rule % 3
        );
    }
    let mut deep = String::from("<!doctype html>");
    for _ in 0..400 {
        deep.push_str("<div>");
    }
    deep.push_str("leaf");
    for _ in 0..400 {
        deep.push_str("</div>");
    }
    let deep_css = format!("{base} div {{ padding-left: 1px }}");
    vec![
        ("page_tiny".into(), tiny.to_owned(), base),
        ("page_article".into(), article, article_css),
        ("page_large_dom".into(), large, large_css),
        ("page_selectors".into(), selectors, selectors_css),
        ("page_deep".into(), deep, deep_css),
    ]
}

fn corpus() -> Vec<(String, String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus");
    let css = std::fs::read_to_string(dir.join("corpus.css")).unwrap_or_default();
    [
        "article_reader",
        "ecommerce_form",
        "spa_dashboard",
        "blog",
        "world",
    ]
    .iter()
    .filter_map(|name| {
        let html = std::fs::read_to_string(dir.join(format!("{name}.html"))).ok()?;
        Some(((*name).to_owned(), html, css.clone()))
    })
    .collect()
}

struct Tab {
    name: String,
    document: rustic_dom::Document,
    styles: Vec<ElementStyle>,
}

fn load(name: String, html: &str, css: &str) -> Tab {
    let mut parser = HtmlDocumentParser::default();
    parser.feed(html.as_bytes()).expect("parse");
    let document = parser.finish().expect("parse").into_document();
    let css_parser = CssParser::default();
    let (mut cascade, _) = document_cascade(&document, &css_parser).expect("cascade");
    let (sheet, _) = StyleSheet::parse(&css_parser, css, Origin::Author).expect("sheet");
    cascade.push(sheet);
    let styles = style_tree(
        &document,
        document.root(),
        &cascade,
        &css_parser,
        &MatchContext::html(),
        &ComputeContext::default(),
    )
    .expect("style");
    Tab {
        name,
        document,
        styles,
    }
}

fn main() {
    println!("inline sizes (bytes):");
    println!(
        "  NodeId {}  Node {}  NodeKind {}  Element {}  QualifiedName {}  Attribute {}",
        size_of::<rustic_base::NodeId>(),
        size_of::<rustic_dom::Node>(),
        size_of::<rustic_dom::NodeKind>(),
        size_of::<rustic_dom::Element>(),
        size_of::<rustic_dom::QualifiedName>(),
        size_of::<rustic_dom::Attribute>(),
    );
    println!(
        "  PropertyValue {}  longhands {}  ComputedStyle {}  ElementStyle {}",
        size_of::<rustic_css::PropertyValue>(),
        rustic_css::PropertyId::ALL.len(),
        size_of::<rustic_style::ComputedStyle>(),
        size_of::<ElementStyle>(),
    );
    let before = resident_kib();
    let mut tabs = Vec::new();
    for (name, html, css) in generated().into_iter().chain(corpus()) {
        tabs.push(load(name, &html, &css));
    }
    let after = resident_kib();
    let mut nodes = 0;
    let mut elements = 0;
    for tab in &tabs {
        println!(
            "  tab {:<16} nodes {:>6}  styled elements {:>6}",
            tab.name,
            tab.document.node_count(),
            tab.styles.len()
        );
        nodes += tab.document.node_count();
        elements += tab.styles.len();
    }
    let groups = rustic_style::style_memory(tabs.iter().flat_map(|tab| tab.styles.iter()));
    println!(
        "tabs {}  nodes {nodes}  styled elements {elements}",
        tabs.len()
    );
    println!(
        "style values: {} bytes unshared, {} bytes held ({} value groups, {} distinct)",
        groups.unshared_bytes, groups.held_bytes, groups.groups, groups.distinct_groups
    );
    match (before, after) {
        (Some(before), Some(after)) => println!(
            "VmRSS before {before} KiB, after {after} KiB, growth {} KiB",
            after.saturating_sub(before)
        ),
        _ => println!("VmRSS not available on this platform"),
    }
    drop(tabs);
}
