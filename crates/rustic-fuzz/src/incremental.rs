//! `layout-incremental`: incremental relayout equals a full layout.
//!
//! The input is an author style sheet, a NUL byte, then a script of DOM
//! mutations. A fixed document with several layout-boundary candidates is
//! styled and laid out with the bundled test fonts; after every mutation
//! the box tree is rebuilt, [`IncrementalLayout::update`] runs and its
//! layout must equal [`BlockLayout::compute_with_fonts`] of the same tree
//! exactly (fragments, lines, glyph runs, inline boxes, clips and fragment
//! tree). When the full layout fails, the incremental state is rebuilt;
//! when only the incremental update fails, that is a finding.

use std::sync::Arc;

use rustic_base::CancellationToken;
use rustic_css::CssParser;
use rustic_dom::{Document, NodeId, NodeKind, QualifiedName};
use rustic_html::HtmlDocumentParser;
use rustic_layout::{BlockLayout, BoxTree, CssSize, IncrementalLayout, LayoutLimits};
use rustic_style::{
    ComputeContext, MatchContext, Origin, StyleSheet, document_cascade, style_tree,
};
use rustic_text::FontDatabase;
use rustic_text::bundled::test_database;

use crate::Target;

const DOCUMENT: &[u8] = b"<!doctype html><html><body>\
<div id=a class=box><p id=b>one two three four</p><div class=box id=c><span>x y</span>\
<p>deep text that wraps</p></div><span id=d>abs</span><div class=f></div></div>\
<p id=e>after the first box</p><div class=f></div>\
<div id=g class=box><ul><li>one<li>two</ul><b>bold</b></div><p>tail text</p></body>";

const BASE_SHEET: &str = "* { margin: 0; font-size: 10px; }\
.box { width: 120.5px; height: 60.25px; overflow: hidden; margin: 3.3px 1.1px;\
 padding: 1.5px; border: 1px solid; }\
#a { position: relative; } #d { position: absolute; top: 2.5px; left: 1.25px; }\
.f { float: right; width: 21.5px; height: 13.75px; }\n";

const ATTRIBUTES: &[&str] = &["class", "style", "id", "hidden", "dir"];
const VALUES: &[&str] = &[
    "",
    "box",
    "f",
    "box f",
    "rtl",
    "width: 37.5px; height: 20.25px; overflow: hidden",
    "overflow: auto",
    "overflow: visible",
    "height: auto",
    "position: absolute",
    "position: relative; top: 1.5px",
    "position: fixed",
    "position: sticky; top: 0",
    "float: left; width: 10px",
    "display: flex",
    "display: inline-block",
    "display: grid",
    "display: none",
    "display: table-cell",
    "anchor-name: --a",
    "margin: -4.5px 2px",
    "padding: 10%",
    "columns: 2",
    "writing-mode: vertical-rl",
    "width: 50%",
    "contain: strict",
    "contain: paint",
    "contain: size layout",
    "contain: layout; position: static",
    "content-visibility: hidden",
    "content-visibility: auto",
    "contain-intrinsic-size: 15.5px 9.25px",
];
const TAGS: &[&str] = &["div", "p", "span", "b", "li", "img", "br"];
const TEXTS: &[&str] = &[
    "",
    "x",
    "longer words that wrap a line",
    "\u{5d0}\u{5d1} mixed",
];

pub(crate) struct IncrementalTarget;

pub(crate) fn seeds() -> Vec<Vec<u8>> {
    (0..=127u8)
        .map(|value| {
            let mut seed = vec![0];
            for k in 0..12u8 {
                seed.push(
                    value
                        .wrapping_mul(k.wrapping_add(7))
                        .rotate_left(u32::from(k)),
                );
            }
            seed
        })
        .collect()
}

fn elements(document: &Document) -> Vec<NodeId> {
    nodes(document, |kind| matches!(kind, NodeKind::Element(_)))
}

fn nodes(document: &Document, keep: impl Fn(&NodeKind) -> bool) -> Vec<NodeId> {
    document
        .walk(document.root())
        .map(|walk| {
            walk.filter(|&(id, _)| document.node(id).is_ok_and(|n| keep(n.kind())))
                .map(|(id, _)| id)
                .collect()
        })
        .unwrap_or_default()
}

/// Apply one mutation; `None` when the script ran out.
fn mutate(document: &mut Document, script: &mut impl Iterator<Item = u8>) -> Option<()> {
    let op = script.next()?;
    let mut pick = |len: usize| script.next().map(|b| usize::from(b) % len.max(1));
    let all = elements(document);
    // Never the html or body element: the document keeps both.
    let inner: Vec<NodeId> = all.iter().copied().skip(2).collect();
    match op % 6 {
        0 => {
            let element = *all.get(pick(all.len())?)?;
            let name = ATTRIBUTES[pick(ATTRIBUTES.len())?];
            let value = VALUES[pick(VALUES.len())?];
            let name = QualifiedName::from_parsed(None, None, name).ok()?;
            let _ = document.set_attribute(element, name, value);
        }
        1 => {
            let element = *all.get(pick(all.len())?)?;
            let name = ATTRIBUTES[pick(ATTRIBUTES.len())?];
            let _ = document.remove_attribute(element, None, name);
        }
        2 => {
            let parent = *all.get(pick(all.len())?)?;
            let tag = TAGS[pick(TAGS.len())?];
            let text = TEXTS[pick(TEXTS.len())?];
            let child = document
                .create_element(QualifiedName::html(tag).ok()?)
                .ok()?;
            if !text.is_empty() {
                let t = document.create_text(text).ok()?;
                let _ = document.append_child(child, t);
            }
            let _ = document.append_child(parent, child);
        }
        3 => {
            let element = *inner.get(pick(inner.len())?)?;
            let _ = document.detach(element);
        }
        4 => {
            let element = *inner.get(pick(inner.len())?)?;
            let target = *all.get(pick(all.len())?)?;
            let _ = document.append_child(target, element);
        }
        _ => {
            let texts = nodes(document, |kind| matches!(kind, NodeKind::Text(_)));
            let text = *texts.get(pick(texts.len())?)?;
            let value = TEXTS[pick(TEXTS.len())?];
            let _ = document.set_character_data(text, value);
        }
    }
    Some(())
}

struct Run {
    parser: CssParser,
    cascade: rustic_style::Cascade,
    context: ComputeContext,
    fonts: FontDatabase,
    viewport: CssSize,
}

impl Run {
    fn tree(&self, document: &Document) -> Option<BoxTree> {
        let styles = style_tree(
            document,
            document.root(),
            &self.cascade,
            &self.parser,
            &MatchContext::html(),
            &self.context,
        )
        .ok()?;
        BoxTree::build(
            document,
            document.root(),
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

    fn start(&self, tree: BoxTree) -> Option<IncrementalLayout> {
        IncrementalLayout::new(
            tree,
            self.viewport,
            LayoutLimits::default(),
            Some(&self.fonts),
            &CancellationToken::default(),
        )
        .ok()
    }
}

impl Target for IncrementalTarget {
    fn name(&self) -> &'static str {
        "layout-incremental"
    }

    fn max_len(&self) -> usize {
        512
    }

    fn dictionary(&self) -> &'static [&'static [u8]] {
        &[
            b"\0",
            b".box{",
            b"p{",
            b"}",
            b"width:30px;",
            b"height:auto;",
            b"overflow:visible;",
            b"position:absolute;",
            b"float:left;",
            b"display:flex;",
            b"display:inline;",
            b"margin:2.5px;",
            b"text-align:right;",
            b"white-space:pre;",
            b"\x02\x03\x04",
            b"\x05\x00\x01",
        ]
    }

    fn check(&self, input: &[u8]) -> Result<(), String> {
        let (sheet, script) = match input.iter().position(|&b| b == 0) {
            Some(nul) => (&input[..nul], &input[nul + 1..]),
            None => (&input[..0], input),
        };
        let parser = CssParser::default();
        let mut html = HtmlDocumentParser::default();
        if html.feed(DOCUMENT).is_err() {
            return Ok(());
        }
        let Ok(parsed) = html.finish() else {
            return Ok(());
        };
        let mut document = parsed.into_document();
        let Ok((mut cascade, _)) = document_cascade(&document, &parser) else {
            return Ok(());
        };
        let css = format!("{BASE_SHEET}{}", String::from_utf8_lossy(sheet));
        let Ok((sheet, _)) = StyleSheet::parse(&parser, &css, Origin::Author) else {
            return Ok(());
        };
        cascade.push(sheet);
        let fonts = test_database();
        let run = Run {
            parser,
            cascade,
            context: ComputeContext::with_fonts(Arc::new(test_database())),
            fonts,
            viewport: CssSize::new(300.0, 200.0).map_err(|e| e.to_string())?,
        };
        let Some(tree) = run.tree(&document) else {
            return Ok(());
        };
        let mut layout = run.start(tree);
        let mut script = script.iter().copied().take(64);
        let mut step = 0usize;
        while mutate(&mut document, &mut script).is_some() {
            step += 1;
            let Some(tree) = run.tree(&document) else {
                return Ok(());
            };
            let Some(full) = run.full(&tree) else {
                layout = None;
                continue;
            };
            let Some(current) = layout.as_mut() else {
                layout = run.start(tree);
                continue;
            };
            let how = current
                .update(
                    tree,
                    run.viewport,
                    LayoutLimits::default(),
                    Some(&run.fonts),
                    &CancellationToken::default(),
                )
                .map_err(|e| format!("step {step}: incremental update failed: {e}"))?;
            if current.layout() != &full {
                return Err(format!(
                    "step {step}: {how:?} differs from a full layout:\n{}\n---\n{}",
                    current.layout().dump(1 << 16).unwrap_or_default(),
                    full.dump(1 << 16).unwrap_or_default()
                ));
            }
        }
        Ok(())
    }
}
