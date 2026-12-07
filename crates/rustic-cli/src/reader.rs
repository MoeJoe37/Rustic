//! Page tools (HAR-10): reader mode and view source, drawn by the broker
//! as trusted documents in the harness theme, from the page's source text.
//!
//! **Reader mode** parses the page (scripting off) and keeps the main text:
//! every paragraph of 40 or more characters scores its parent (and half
//! for its grandparent); the best-scoring element is the article. Its
//! headings, paragraphs, list items, quotes and code blocks are shown in a
//! readable column. Navigation, headers, footers, asides, forms, scripts
//! and styles are left out. Images are not shown (the trusted document
//! loads nothing).
//!
//! **Source text** comes from the file itself, or for a network page from
//! the hidden `rustic page-source` command in its own process with the
//! window's grants, so the broker does no network input itself.

#![cfg_attr(
    not(feature = "window"),
    allow(
        dead_code,
        reason = "the window shows these pages; the CLI only decodes source"
    )
)]

use std::fmt::Write as _;

use rustic_dom::{Document, NodeId, NodeKind};
use rustic_harness::tokens::{Role, Theme};
use rustic_html::HtmlDocumentParser;

/// Largest source shown or read, in bytes.
pub const MAX_SOURCE: usize = 8 * 1024 * 1024;

/// Most source lines shown.
pub const MAX_LINES: usize = 20_000;

/// A block of reader text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Block {
    /// A heading and its level (1 to 6).
    Heading(u8, String),
    /// A paragraph.
    Paragraph(String),
    /// A list item.
    Item(String),
    /// A quotation.
    Quote(String),
    /// Preformatted text.
    Code(String),
}

/// What reader mode shows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Article {
    /// The page's title.
    pub title: String,
    /// The article's blocks, in order.
    pub blocks: Vec<Block>,
}

/// Subtrees reader mode never takes text from.
const SKIPPED: &[&str] = &[
    "script", "style", "noscript", "template", "nav", "header", "footer", "aside", "form",
    "button", "select", "svg", "math", "iframe", "object", "dialog",
];

fn element_name(document: &Document, id: NodeId) -> Option<&str> {
    match document.node(id).ok()?.kind() {
        NodeKind::Element(e) => Some(e.name().local()),
        _ => None,
    }
}

fn children(document: &Document, id: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut next = document.node(id).ok().and_then(|n| n.first_child());
    while let Some(child) = next {
        out.push(child);
        next = document.node(child).ok().and_then(|n| n.next_sibling());
    }
    out
}

/// The text under `id`, whitespace collapsed, skipped subtrees left out.
fn text(document: &Document, id: NodeId, keep_space: bool) -> String {
    fn collect(document: &Document, id: NodeId, out: &mut String, depth: usize) {
        if depth > 256 {
            return;
        }
        let Ok(node) = document.node(id) else { return };
        match node.kind() {
            NodeKind::Text(data) => out.push_str(&String::from_utf16_lossy(data.as_units())),
            NodeKind::Element(e) => {
                let name = e.name().local();
                if SKIPPED.contains(&name) {
                    return;
                }
                if name == "br" {
                    out.push('\n');
                }
                for child in children(document, id) {
                    collect(document, child, out, depth + 1);
                }
            }
            _ => {}
        }
    }
    let mut raw = String::new();
    collect(document, id, &mut raw, 0);
    if keep_space {
        return raw.trim_matches('\n').to_owned();
    }
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse `html` (scripting off).
fn parse(html: &[u8]) -> Option<Document> {
    let mut parser = HtmlDocumentParser::default();
    parser.feed(&html[..html.len().min(MAX_SOURCE)]).ok()?;
    Some(parser.finish().ok()?.into_document())
}

/// The readable article of a page, if it has one.
pub fn extract(html: &[u8]) -> Option<Article> {
    let document = parse(html)?;
    let all: Vec<NodeId> = document
        .walk(document.root())
        .ok()?
        .map(|(n, _)| n)
        .collect();
    let parent_of = |id: NodeId| document.node(id).ok().and_then(|n| n.parent());
    let mut scores: std::collections::HashMap<NodeId, usize> = std::collections::HashMap::new();
    let mut title = String::new();
    let mut first_h1 = String::new();
    for &id in &all {
        match element_name(&document, id) {
            Some("title") if title.is_empty() => title = text(&document, id, false),
            Some("h1") if first_h1.is_empty() => first_h1 = text(&document, id, false),
            Some("p" | "pre" | "blockquote") => {
                let length = text(&document, id, false).chars().count();
                if length < 40 {
                    continue;
                }
                if let Some(parent) = parent_of(id) {
                    *scores.entry(parent).or_default() += length;
                    if let Some(grandparent) = parent_of(parent) {
                        *scores.entry(grandparent).or_default() += length / 2;
                    }
                }
            }
            _ => {}
        }
    }
    // Ties go to the first element in document order.
    let best = all
        .iter()
        .filter_map(|id| scores.get(id).map(|&s| (s, *id)))
        .fold(None::<(usize, NodeId)>, |best, (s, id)| match best {
            Some((b, _)) if b >= s => best,
            _ => Some((s, id)),
        })?
        .1;
    let mut blocks = Vec::new();
    collect_blocks(&document, best, &mut blocks, 0);
    if blocks.is_empty() {
        return None;
    }
    // The article's own first-level heading is its title; the document
    // title (often "Article | Site") is the fallback.
    if let Some(Block::Heading(1, first)) = blocks.first() {
        title = first.clone();
        blocks.remove(0);
    } else if title.is_empty() {
        title = first_h1;
    }
    Some(Article { title, blocks })
}

fn collect_blocks(document: &Document, id: NodeId, out: &mut Vec<Block>, depth: usize) {
    if depth > 256 || out.len() > 5_000 {
        return;
    }
    for child in children(document, id) {
        let Some(name) = element_name(document, child) else {
            continue;
        };
        if SKIPPED.contains(&name) {
            continue;
        }
        let block = match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some(Block::Heading(
                name.as_bytes()[1] - b'0',
                text(document, child, false),
            )),
            "p" => Some(Block::Paragraph(text(document, child, false))),
            "li" => Some(Block::Item(text(document, child, false))),
            "blockquote" => Some(Block::Quote(text(document, child, false))),
            "pre" => Some(Block::Code(text(document, child, true))),
            _ => None,
        };
        match block {
            Some(block) => {
                let empty = match &block {
                    Block::Heading(_, t)
                    | Block::Paragraph(t)
                    | Block::Item(t)
                    | Block::Quote(t)
                    | Block::Code(t) => t.trim().is_empty(),
                };
                if !empty {
                    out.push(block);
                }
            }
            None => collect_blocks(document, child, out, depth + 1),
        }
    }
}

/// Escape for the trusted document; Unicode stays (the document is UTF-8).
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() && c != '\n' => {}
            c => out.push(c),
        }
    }
    out
}

/// The article as a reader-mode document `width` CSS pixels wide, in
/// `theme`, scrolled down by `scroll`.
pub fn reader_document(article: &Article, width: f64, scroll: f64, theme: &Theme) -> String {
    let surface = theme.color(Role::Raised);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let accent = theme.color(Role::Accent);
    let sunken = theme.color(Role::Sunken);
    let column = (width - 64.0).clamp(240.0, 680.0);
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         main{{width:{column}px;margin:{}px auto 96px;font:19px/1.65 serif;}}\
         h1{{font:600 30px/1.25 system-ui,sans-serif;margin:0 0 28px;}}\
         h2,h3,h4,h5,h6{{font:600 21px/1.35 system-ui,sans-serif;margin:32px 0 10px;}}\
         p{{margin:0 0 18px;}} li{{margin:0 0 8px;}}\
         blockquote{{margin:0 0 18px;padding-left:18px;border-left:3px solid {accent};color:{muted};}}\
         pre{{font:14px/1.5 monospace;background:{sunken};padding:12px;white-space:pre-wrap;margin:0 0 18px;}}\
         </style></head><body><main aria-label=\"Reader view\" tabindex=\"0\">",
        48.0 - scroll.max(0.0)
    );
    let _ = write!(html, "<h1>{}</h1>", escape(&article.title));
    let mut in_list = false;
    for block in &article.blocks {
        let item = matches!(block, Block::Item(_));
        if item && !in_list {
            html.push_str("<ul>");
        } else if !item && in_list {
            html.push_str("</ul>");
        }
        in_list = item;
        let _ = match block {
            Block::Heading(level, t) => {
                let level = (*level).clamp(2, 6);
                write!(html, "<h{level}>{}</h{level}>", escape(t))
            }
            Block::Paragraph(t) => write!(html, "<p>{}</p>", escape(t)),
            Block::Item(t) => write!(html, "<li>{}</li>", escape(t)),
            Block::Quote(t) => write!(html, "<blockquote>{}</blockquote>", escape(t)),
            Block::Code(t) => write!(html, "<pre>{}</pre>", escape(t)),
        };
    }
    if in_list {
        html.push_str("</ul>");
    }
    html.push_str("</main></body></html>");
    html
}

/// The page's source text with line numbers, as a document scrolled by
/// `scroll`, in `theme`.
pub fn source_document(source: &str, address: &str, scroll: f64, theme: &Theme) -> String {
    let surface = theme.color(Role::Raised);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let sunken = theme.color(Role::Sunken);
    let lines: Vec<&str> = source.lines().take(MAX_LINES).collect();
    let digits = lines.len().max(1).to_string().len();
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         p{{margin:0;padding:12px 16px;font:13px system-ui,sans-serif;color:{muted};border-bottom:1px solid {sunken};}}\
         pre{{margin:{}px 0 48px;font:13px/20px monospace;white-space:pre-wrap;}}\
         i{{font-style:normal;color:{muted};}}\
         </style></head><body><p>Source of {}</p><pre>",
        8.0 - scroll.max(0.0),
        escape(address)
    );
    for (index, line) in lines.iter().enumerate() {
        let _ = writeln!(html, "<i>{:>digits$}  </i>{}", index + 1, escape(line));
    }
    if source.lines().count() > MAX_LINES {
        let _ = write!(html, "<i>... the rest is not shown</i>");
    }
    html.push_str("</pre></body></html>");
    html
}

/// The source text of a page's bytes: UTF-8, or the encoding its
/// transport or `<meta>` declares.
pub fn decode(bytes: &[u8], transport: Option<rustic_encoding::Encoding>) -> String {
    let bytes = &bytes[..bytes.len().min(MAX_SOURCE)];
    let declared = transport
        .or_else(|| {
            rustic_html::sniff_declared_encoding(
                bytes,
                rustic_html::Scripting::Disabled,
                rustic_base::CancellationToken::default(),
            )
            .ok()
            .flatten()
        })
        .unwrap_or(rustic_encoding::Encoding::Utf8);
    rustic_encoding::decode(bytes, declared).text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_mode_keeps_the_article_from_the_corpus() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/article_reader.html");
        let html = std::fs::read(path).unwrap();
        let article = extract(&html).expect("an article");
        assert_eq!(article.title, "Long-Form Typography and Structured Tables");
        assert!(
            matches!(&article.blocks[0], Block::Paragraph(p) if p.starts_with("Modern editorial layouts"))
        );
        assert!(
            article
                .blocks
                .iter()
                .any(|b| matches!(b, Block::Quote(q) if q.starts_with("Legible hierarchy")))
        );
        // Navigation, the sidebar, the footer and scripts are gone.
        let all = format!("{article:?}");
        for gone in ["Overview", "Editor Notes", "Edition 42", "corpus.check"] {
            assert!(!all.contains(gone), "{gone}: {all}");
        }
        let theme = Theme::get(rustic_harness::tokens::ThemeName::Light);
        let page = reader_document(&article, 900.0, 0.0, &theme);
        assert!(page.contains("<main>") && page.contains("<h1>"));
    }

    #[test]
    fn reader_mode_picks_the_main_text_and_skips_chrome() {
        let html = br#"<!doctype html><title>The title</title>
            <nav><p>Home About Contact and a long navigation paragraph that is not content.</p></nav>
            <div id=main><h1>The title</h1>
              <p>The first paragraph is long enough to count towards the article score.</p>
              <ul><li>One point</li><li>Another point</li></ul>
              <p>The second paragraph also counts, and carries <b>bold</b> text inline.</p>
              <script>alert(1)</script>
              <pre>  code
    stays</pre></div>
            <footer><p>Copyright and a long footer paragraph that is not the article.</p></footer>"#;
        let article = extract(html).unwrap();
        assert_eq!(article.title, "The title");
        assert_eq!(
            article.blocks,
            vec![
                Block::Paragraph(
                    "The first paragraph is long enough to count towards the article score.".into()
                ),
                Block::Item("One point".into()),
                Block::Item("Another point".into()),
                Block::Paragraph(
                    "The second paragraph also counts, and carries bold text inline.".into()
                ),
                Block::Code("  code\n    stays".into()),
            ]
        );
        assert_eq!(extract(b"<p>short</p>"), None);
    }

    #[test]
    fn source_is_numbered_escaped_and_decoded() {
        let theme = Theme::get(rustic_harness::tokens::ThemeName::Dark);
        let page = source_document("<b>x</b>\nline two\u{202e}", "file:///a.html", 0.0, &theme);
        assert!(page.contains("&lt;b&gt;x&lt;/b&gt;"));
        assert!(page.contains("<i>2  </i>line two"));
        assert!(!page.contains('\u{202e}'));
        let latin1 = b"<meta charset=windows-1252><p>caf\xe9";
        assert!(decode(latin1, None).contains("caf\u{e9}"));
    }
}
