//! PERF-06 (`perf.style`): the production style walk (ancestor Bloom
//! filter, style sharing and the parallel pre-pass, all behind
//! `style_tree`, `style_tree_animated` and `StyledDocument`) gives exactly
//! the styles of the plain sequential cascade (`StyleOptions::reference`),
//! on the repository's WPT and corpus pages and after invalidation
//! sequences.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rustic_css::CssParser;
use rustic_dom::{Document, NodeId, NodeKind, QualifiedName};
use rustic_html::HtmlDocumentParser;
use rustic_style::{
    Cascade, ComputeContext, ElementStyle, FetchError, MatchContext, Mutation, Origin,
    StyleLoadLimits, StyleLoader, StyleOptions, StyleSheet, StyleStats, StyledDocument,
    StylesheetFetcher, document_cascade_with, dump_computed_styles, style_tree,
    style_tree_with_options,
};
use rustic_url::Url;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn parse(html: &[u8]) -> Document {
    let mut parser = HtmlDocumentParser::default();
    parser.feed(html).expect("feed");
    parser.finish().expect("finish").into_document()
}

/// Linked stylesheets from the page's directory tree.
struct Files;

impl StylesheetFetcher for Files {
    fn fetch(&mut self, url: &Url, max_bytes: usize) -> Result<String, FetchError> {
        let href = url.serialize();
        let path = href.strip_prefix("file://").ok_or(FetchError::Blocked)?;
        let text = std::fs::read_to_string(path).map_err(|_| FetchError::Blocked)?;
        if text.len() > max_bytes {
            return Err(FetchError::Blocked);
        }
        Ok(text)
    }
}

fn cascade_for(document: &Document, path: Option<&Path>, parser: &CssParser) -> Cascade {
    let url = path.and_then(|p| Url::parse(&format!("file://{}", p.display()), None).ok());
    let mut files = Files;
    let mut loader = StyleLoader::new(&mut files, StyleLoadLimits::default());
    document_cascade_with(document, parser, url.as_ref(), &mut loader)
        .expect("cascade")
        .0
}

fn styles(
    document: &Document,
    cascade: &Cascade,
    parser: &CssParser,
    quirks: bool,
    options: &StyleOptions,
) -> (Vec<ElementStyle>, StyleStats) {
    let cx = MatchContext {
        quirks,
        ..MatchContext::html()
    };
    style_tree_with_options(
        document,
        document.root(),
        cascade,
        parser,
        &cx,
        &ComputeContext::default(),
        &HashMap::new(),
        options,
    )
    .expect("style")
}

/// Parallel on every page, however small.
fn forced() -> StyleOptions {
    StyleOptions {
        threads: 4,
        parallel_min_elements: 2,
        ..StyleOptions::default()
    }
}

/// Compare `options` against the reference on one page: equal styles and
/// byte-identical computed-style dumps.
fn check_page(name: &str, html: &[u8], path: Option<&Path>, options: &StyleOptions) -> StyleStats {
    let document = parse(html);
    let parser = CssParser::default();
    let cascade = cascade_for(&document, path, &parser);
    for quirks in [false, true] {
        let (reference, _) = styles(
            &document,
            &cascade,
            &parser,
            quirks,
            &StyleOptions::reference(),
        );
        let (fast, stats) = styles(&document, &cascade, &parser, quirks, options);
        let dump = |s: &[ElementStyle]| dump_computed_styles(&document, s, usize::MAX);
        assert_eq!(dump(&fast), dump(&reference), "{name}: dumps differ");
        assert!(fast == reference, "{name}: styles differ");
        if !quirks {
            return stats;
        }
    }
    unreachable!()
}

fn html_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            html_files(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("html" | "htm" | "xht" | "xhtml")
        ) {
            out.push(path);
        }
    }
}

/// The corpora: every `wpt-web` and site-corpus page, and every eighth
/// `wpt-text` page (2,700 pages would make a debug test run minutes).
fn corpus() -> Vec<PathBuf> {
    let root = repo();
    let mut pages = Vec::new();
    html_files(&root.join("tests/corpus"), &mut pages);
    html_files(
        &root.join("crates/rustic-cli/tests/fixtures/wpt-web"),
        &mut pages,
    );
    let mut text = Vec::new();
    html_files(
        &root.join("crates/rustic-cli/tests/fixtures/wpt-text"),
        &mut text,
    );
    pages.extend(text.into_iter().step_by(8));
    pages
}

#[test]
fn production_walk_equals_reference_on_wpt_and_corpus_pages() {
    let pages = corpus();
    assert!(pages.len() > 400, "corpus not found: {} pages", pages.len());
    let mut totals = StyleStats::default();
    for path in &pages {
        let html = std::fs::read(path).expect("read page");
        let name = path.display().to_string();
        for options in [StyleOptions::default(), forced()] {
            let stats = check_page(&name, &html, Some(path), &options);
            totals.elements += stats.elements;
            totals.shared += stats.shared;
            totals.precomputed += stats.precomputed;
            totals.bloom_rejections += stats.bloom_rejections;
            totals.threads = totals.threads.max(stats.threads);
        }
    }
    // The accelerators did run on the corpus.
    assert!(totals.shared > 0, "{totals:?}");
    assert!(totals.bloom_rejections > 0, "{totals:?}");
    assert!(totals.precomputed > 0, "{totals:?}");
    assert!(totals.threads > 1, "{totals:?}");
}

/// A generated page above the default parallel threshold, with selectors
/// that look at siblings, positions, children and form state.
fn big_page(rows: usize) -> String {
    let mut html = String::from(
        "<!doctype html><html lang=en><head><style>
        body { font: 14px sans-serif }
        nav a { color: blue } nav li:first-child a { color: red }
        .grid > .card { margin: 4px; padding: 2px }
        .card.hot { background: orange } .card .title { font-weight: bold }
        .card:nth-child(3n) .title { color: green }
        h2 + p { margin-top: 0 } h2 ~ ul li { list-style: square }
        p:empty { display: none } .card:has(> .badge) { border: 1px solid }
        input:checked + label { color: purple } :lang(fr) q { quotes: '«' '»' }
        #main section article p span { text-decoration: underline }
        [data-kind=x] em::before { content: 'x' } .card:hover { outline: 1px dotted }
        ul ul li { font-size: 90% } .deep .deep .deep span { letter-spacing: 1px }
        </style></head><body><nav><ul>",
    );
    for i in 0..20 {
        html.push_str(&format!("<li><a href=/p{i}>Link {i}</a></li>"));
    }
    html.push_str("</ul></nav><main id=main><div class=grid>");
    for i in 0..rows {
        let hot = if i % 5 == 0 { " hot" } else { "" };
        let badge = if i % 7 == 0 {
            "<b class=badge>new</b>"
        } else {
            ""
        };
        let kind = if i % 3 == 0 { " data-kind=x" } else { "" };
        html.push_str(&format!(
            "<section class='card{hot}'{kind}>{badge}<h2 class=title>Card {i}</h2>\
             <p>Some <em>text</em> <span>here</span></p><p></p>\
             <ul><li>one</li><li>two <ul><li>nested</li></ul></li></ul>\
             <div class=deep><div class=deep><div class=deep><span>deep</span></div></div></div>\
             <input type=checkbox{}><label>check</label><article><p><span>s</span></p></article>\
             <div lang=fr><q>quote</q></div></section>",
            if i % 2 == 0 { " checked" } else { "" }
        ));
    }
    html.push_str("</div></main></body></html>");
    html
}

#[test]
fn large_page_runs_in_parallel_shares_and_rejects_and_equals_reference() {
    let html = big_page(120);
    let stats = check_page("big", html.as_bytes(), None, &StyleOptions::default());
    assert!(stats.elements > 2500, "{stats:?}");
    assert!(stats.precomputed > stats.elements / 2, "{stats:?}");
    assert!(stats.shared > 0, "{stats:?}");
    assert!(stats.bloom_rejections > 0, "{stats:?}");
    if std::thread::available_parallelism().map_or(1, |n| n.get()) > 1 {
        assert!(stats.threads > 1, "{stats:?}");
    }
    // Each accelerator alone, and thread counts, give the same styles.
    for options in [
        StyleOptions {
            sharing: false,
            ..forced()
        },
        StyleOptions {
            bloom: false,
            ..forced()
        },
        StyleOptions {
            threads: 1,
            ..StyleOptions::default()
        },
        StyleOptions {
            threads: 16,
            ..forced()
        },
        StyleOptions {
            max_shared_styles: 1,
            ..forced()
        },
    ] {
        check_page("big", html.as_bytes(), None, &options);
    }
}

#[test]
fn sibling_dependent_selectors_never_share_wrongly() {
    // Equal siblings that differ only by position, under equal parents.
    let html = "<!doctype html><style>
        li:first-child { color: red } li:last-child span { color: blue }
        p + p { margin: 3px } .x ~ .y { padding: 1px } div:empty { width: 5px }
        </style><ul><li><span>a</span></li><li><span>a</span></li><li><span>a</span></li></ul>
        <ul><li><span>a</span></li><li><span>a</span></li></ul>
        <p>a</p><p>a</p><p>a</p><i class=y></i><i class=x></i><i class=y></i>
        <div></div><div> </div><div></div>";
    for options in [StyleOptions::default(), forced()] {
        check_page("siblings", html.as_bytes(), None, &options);
    }
    // A universal position-dependent subject turns sharing off.
    let html = "<!doctype html><style>:nth-child(2) { color: red }</style>\
                <p>a</p><p>a</p><p>a</p>";
    let stats = check_page("universal", html.as_bytes(), None, &forced());
    assert_eq!(stats.shared, 0);
}

fn by_id(document: &Document, id: &str) -> NodeId {
    document
        .walk(document.root())
        .unwrap()
        .map(|(node, _)| node)
        .find(|&node| match document.node(node).unwrap().kind() {
            NodeKind::Element(element) => element.attributes().iter().any(|a| {
                a.name().local() == "id" && String::from_utf16_lossy(a.value().as_units()) == id
            }),
            _ => false,
        })
        .unwrap_or_else(|| panic!("no #{id}"))
}

fn attribute(local: &str) -> QualifiedName {
    QualifiedName::from_parsed(None, None, local).unwrap()
}

/// One DOM mutation and its report.
type Step = Box<dyn Fn(&mut Document) -> Mutation>;

/// `StyledDocument` (production walk, incremental restyles) against the
/// reference cascade after every step of a mutation sequence.
#[test]
fn invalidation_sequences_match_reference_after_each_restyle() {
    let mut html = big_page(80);
    html = html.replacen("<div class=grid>", "<div class=grid id=grid>", 1);
    html = html.replacen(
        "<section class='card hot'",
        "<section id=first class='card hot'",
        1,
    );
    let mut document = parse(html.as_bytes());
    let parser = CssParser::default();
    let mut cascade = cascade_for(&document, None, &parser);
    let cx = MatchContext::html();
    let compute = ComputeContext::default();
    let mut styled = StyledDocument::new(&document, &cascade, &parser, &cx, &compute).unwrap();
    let check = |styled: &StyledDocument, document: &Document, cascade: &Cascade, step: &str| {
        let (reference, _) = styles(
            document,
            cascade,
            &parser,
            false,
            &StyleOptions::reference(),
        );
        assert!(styled.styles() == reference.as_slice(), "after {step}");
    };
    check(&styled, &document, &cascade, "initial");

    let first = by_id(&document, "first");
    let grid = by_id(&document, "grid");
    let steps: Vec<(&str, Step)> = vec![
        (
            "class change",
            Box::new(move |d: &mut Document| {
                d.set_attribute(first, attribute("class"), "card").unwrap();
                Mutation::Attribute {
                    element: first,
                    local: "class".into(),
                }
            }),
        ),
        (
            "data attribute",
            Box::new(move |d: &mut Document| {
                d.set_attribute(first, attribute("data-kind"), "x").unwrap();
                Mutation::Attribute {
                    element: first,
                    local: "data-kind".into(),
                }
            }),
        ),
        (
            "prepend card",
            Box::new(move |d: &mut Document| {
                let card = d
                    .create_element(QualifiedName::html("section").unwrap())
                    .unwrap();
                d.set_attribute(card, attribute("class"), "card hot")
                    .unwrap();
                let title = d
                    .create_element(QualifiedName::html("h2").unwrap())
                    .unwrap();
                d.set_attribute(title, attribute("class"), "title").unwrap();
                d.append_child(card, title).unwrap();
                let at = d.node(grid).unwrap().first_child();
                d.insert_before(grid, card, at).unwrap();
                Mutation::Children { parent: grid }
            }),
        ),
        (
            "remove card",
            Box::new(move |d: &mut Document| {
                d.detach(first).unwrap();
                Mutation::Children { parent: grid }
            }),
        ),
        (
            "inline style",
            Box::new(move |d: &mut Document| {
                d.set_attribute(grid, attribute("style"), "color: teal; --k: 2")
                    .unwrap();
                Mutation::Attribute {
                    element: grid,
                    local: "style".into(),
                }
            }),
        ),
    ];
    for (step, mutate) in &steps {
        let mutation = mutate(&mut document);
        styled.note(&document, mutation);
        styled
            .restyle(&document, &cascade, &parser, &cx, &compute)
            .unwrap();
        check(&styled, &document, &cascade, step);
    }

    // A stylesheet change: everything restyles, with sharing and the
    // Bloom filter rebuilt from the new cascade.
    let (sheet, _) = StyleSheet::parse(
        &parser,
        ".card .title { color: maroon } section + section { margin: 0 }",
        Origin::Author,
    )
    .unwrap();
    cascade.push(sheet);
    styled.cascade_changed(&cascade);
    styled
        .restyle(&document, &cascade, &parser, &cx, &compute)
        .unwrap();
    check(&styled, &document, &cascade, "stylesheet added");

    // A fresh whole-document walk (parallel) after the mutations.
    let fresh = style_tree(&document, document.root(), &cascade, &parser, &cx, &compute).unwrap();
    assert!(styled.styles() == fresh.as_slice());
}
