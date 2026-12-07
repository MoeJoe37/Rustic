//! `rustic://bookmarks` (HAR-07): the bookmark manager. Both roots with
//! their folders indented, each bookmark opening its page, a remove
//! button per row, and import from or export to a Netscape bookmark file
//! named in the path field (the format every browser reads and writes).
//! Drawn and hit-tested by the broker; no script runs.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;

use rustic_harness::bookmarks::{BAR, Bookmarks, Id, Kind, OTHER};
use rustic_harness::session::LineEdit;
use rustic_harness::tokens::{Role, Theme, metrics};

use crate::chrome::Rect;

/// Largest bookmark file read.
pub const MAX_IMPORT_BYTES: u64 = 16 * 1024 * 1024;

const MARGIN: f64 = 48.0;
const MAX_CONTENT: f64 = 760.0;
const TOOLS_TOP: f64 = 84.0;
const LIST_TOP: f64 = 140.0;
const HEADING: f64 = 44.0;
const ROW: f64 = 48.0;
const BUTTON: f64 = 28.0;
const INDENT: f64 = 20.0;
const CHARACTER_WIDTH: f64 = 6.8;

/// What a click on the page can hit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hit {
    /// The file path field.
    Path,
    /// Import the file named in the field.
    Import,
    /// Export to the file named in the field.
    Export,
    /// Open the bookmark with this id.
    Open(Id),
    /// Remove the node with this id.
    Remove(Id),
}

/// The page's own state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PageState {
    /// The file path field.
    pub path: LineEdit,
    /// Whether the field has the keyboard.
    pub editing: bool,
    /// The last import or export's outcome, and whether it failed.
    pub message: Option<(String, bool)>,
}

fn column(width: f64) -> (f64, f64) {
    (MARGIN, (width - 2.0 * MARGIN).clamp(0.0, MAX_CONTENT))
}

/// The rows: each root's heading, then its nodes with their depth.
fn rows(tree: &Bookmarks) -> Vec<(Option<Id>, usize, Id)> {
    let mut out = Vec::new();
    for root in [BAR, OTHER] {
        out.push((None, 0, root));
        for (depth, node) in tree.walk(root) {
            out.push((Some(node.id), depth, node.id));
        }
    }
    out
}

/// Every clickable region in page coordinates, and the page's height.
pub fn layout(tree: &Bookmarks, width: f64) -> (Vec<(Hit, Rect)>, f64) {
    let (left, content) = column(width);
    let field = (content - 2.0 * 96.0 - 16.0).max(120.0);
    let mut hits = vec![
        (Hit::Path, (left, TOOLS_TOP, field, 32.0)),
        (Hit::Import, (left + field + 8.0, TOOLS_TOP, 96.0, 32.0)),
        (Hit::Export, (left + field + 112.0, TOOLS_TOP, 96.0, 32.0)),
    ];
    let mut y = LIST_TOP;
    for (node, depth, id) in rows(tree) {
        match node {
            None => y += HEADING,
            Some(_) => {
                let indent = INDENT * depth as f64;
                hits.push((
                    Hit::Remove(id),
                    (
                        left + content - BUTTON - 4.0,
                        y + (ROW - BUTTON) / 2.0,
                        BUTTON,
                        BUTTON,
                    ),
                ));
                if matches!(tree.get(id).map(|n| &n.kind), Some(Kind::Link(_))) {
                    hits.push((
                        Hit::Open(id),
                        (left + indent, y, content - indent - BUTTON - 8.0, ROW),
                    ));
                }
                y += ROW;
            }
        }
    }
    (hits, y + 48.0)
}

/// What a click at page coordinates hits.
pub fn hit(tree: &Bookmarks, width: f64, x: f64, y: f64) -> Option<Hit> {
    layout(tree, width)
        .0
        .into_iter()
        .find(|&(_, (l, t, w, h))| x >= l && x < l + w && y >= t && y < t + h)
        .map(|(hit, _)| hit)
}

/// Import the Netscape bookmark file at `path` into "Other bookmarks"
/// (its bar folder joins the bar); returns what to tell the user.
pub fn import(tree: &mut Bookmarks, path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Cannot open the file: {e}"))?;
    let mut text = String::new();
    file.take(MAX_IMPORT_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| format!("Cannot read the file: {e}"))?;
    if !text.to_ascii_uppercase().contains("<DL") {
        return Err("This is not a bookmark file (exported as HTML).".to_owned());
    }
    let before = tree.len();
    let skipped = tree.import_into(&text, OTHER);
    let added = tree.len() - before;
    Ok(if skipped == 0 {
        format!("Imported {added} bookmarks and folders.")
    } else {
        format!("Imported {added} bookmarks and folders; skipped {skipped} that cannot be kept.")
    })
}

/// Export the tree to `path` as a Netscape bookmark file.
pub fn export(tree: &Bookmarks, path: &Path) -> Result<String, String> {
    std::fs::write(path, tree.export()).map_err(|e| format!("Cannot write the file: {e}"))?;
    Ok(format!(
        "Exported {} bookmarks and folders.",
        tree.len() - 2
    ))
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

fn fit(text: &str, width: f64) -> String {
    let room = (width / CHARACTER_WIDTH).floor().max(0.0) as usize;
    if text.chars().count() <= room {
        return text.to_owned();
    }
    let keep: String = text.chars().take(room.saturating_sub(3)).collect();
    format!("{keep}...")
}

/// The page as a document `width` by `height` CSS pixels, scrolled by
/// `scroll`, in `theme`.
pub fn document(
    tree: &Bookmarks,
    state: &PageState,
    width: f64,
    height: f64,
    scroll: f64,
    theme: &Theme,
) -> String {
    let surface = theme.color(Role::Surface);
    let raised = theme.color(Role::Raised);
    let sunken = theme.color(Role::Sunken);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let accent = theme.color(Role::Accent);
    let accent_ink = theme.color(Role::AccentInk);
    let boundary = theme.color(Role::Boundary);
    let focus = theme.color(Role::Focus);
    let danger = theme.color(Role::Danger);
    let radius = metrics::RADIUS_CONTROL;
    let (hits, total) = layout(tree, width);
    let scroll = scroll.clamp(0.0, (total - height).max(0.0));
    let (left, content) = column(width);
    let at = |wanted: Hit| {
        hits.iter()
            .find(|(hit, _)| *hit == wanted)
            .map(|&(_, rect)| rect)
    };
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         p,h1,h2,span{{position:absolute;margin:0;white-space:pre;overflow:hidden;\
         font:14px system-ui,sans-serif;}}\
         h1{{font:500 20px/28px system-ui,sans-serif;}}\
         h2{{font:500 15px/20px system-ui,sans-serif;color:{accent};}}\
         span{{box-sizing:border-box;text-align:center;border-radius:{radius}px;}}\
         </style></head><body style=\"height:{height}px;overflow:hidden\">\
         <main aria-label=\"Bookmarks\" style=\"position:absolute;left:0;top:{}px;width:{width}px;height:{total}px\">\
         <h1 style=\"left:{left}px;top:36px;width:300px;height:28px\">Bookmarks</h1>",
        -scroll
    );
    if let Some((l, t, w, h)) = at(Hit::Path) {
        let border = if state.editing {
            format!("2px solid {focus}")
        } else {
            format!("1px solid {boundary}")
        };
        let text = state.path.text();
        let shown = if text.is_empty() && !state.editing {
            format!("<i style=\"font-style:normal;color:{muted}\">Bookmark file (HTML)</i>")
        } else {
            let caret = if state.editing {
                format!("<b style=\"border-left:2px solid {focus}\">&#8203;</b>")
            } else {
                String::new()
            };
            format!("{}{caret}", escape(&fit(text, w - 24.0)))
        };
        let _ = write!(
            html,
            "<span role=\"textbox\" tabindex=\"0\" aria-label=\"Bookmark file (HTML)\" dir=\"ltr\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{}px;\
             text-align:left;padding-left:12px;background:{raised};border:{border}\">{shown}</span>",
            h - 4.0
        );
    }
    for (hit, label, style) in [
        (
            Hit::Import,
            "Import",
            format!("background:{accent};color:{accent_ink}"),
        ),
        (
            Hit::Export,
            "Export",
            format!("background:{sunken};color:{ink}"),
        ),
    ] {
        if let Some((l, t, w, h)) = at(hit) {
            let _ = write!(
                html,
                "<span role=\"button\" tabindex=\"0\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{h}px;{style}\">{label}</span>"
            );
        }
    }
    if let Some((message, failed)) = &state.message {
        let color = if *failed { danger } else { muted };
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{}px;width:{content}px;height:20px;color:{color};font-size:13px\">{}</p>",
            TOOLS_TOP + 38.0,
            escape(&fit(message, content))
        );
    }
    let mut y = LIST_TOP;
    for (node, depth, id) in rows(tree) {
        let Some(n) = tree.get(id) else { continue };
        if node.is_none() {
            let _ = write!(
                html,
                "<h2 style=\"left:{left}px;top:{}px;width:{content}px;height:20px\">{}</h2>",
                y + 16.0,
                escape(&n.title)
            );
            if tree.children(id).is_empty() {
                let _ = write!(
                    html,
                    "<p style=\"left:{}px;top:{}px;width:300px;height:20px;color:{muted};font-size:13px\">Empty</p>",
                    left + 220.0,
                    y + 16.0
                );
            }
            y += HEADING;
            continue;
        }
        let indent = left + INDENT * depth as f64;
        let text_width = content - INDENT * depth as f64 - BUTTON - 16.0;
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{y}px;width:{content}px;height:{ROW}px;border-top:1px solid {sunken}\"></p>"
        );
        match &n.kind {
            Kind::Folder(children) => {
                let _ = write!(
                    html,
                    "<p style=\"left:{indent}px;top:{}px;width:{text_width}px;height:20px;font-weight:500\">{}  \
                     <i style=\"font-style:normal;font-weight:normal;color:{muted}\">{} items</i></p>",
                    y + 14.0,
                    escape(&fit(&n.title, text_width - 80.0)),
                    children.len()
                );
            }
            Kind::Link(url) => {
                let half = (text_width / 2.0).max(80.0);
                let _ = write!(
                    html,
                    "<p style=\"left:{indent}px;top:{}px;width:{half}px;height:20px\">{}</p>\
                     <p dir=\"ltr\" style=\"left:{}px;top:{}px;width:{}px;height:20px;color:{muted};font-size:13px\">{}</p>",
                    y + 14.0,
                    escape(&fit(&n.title, half - 8.0)),
                    indent + half,
                    y + 15.0,
                    (text_width - half).max(0.0),
                    escape(&fit(url, (text_width - half).max(0.0)))
                );
            }
        }
        if let Some((l, t, w, h)) = at(Hit::Remove(id)) {
            let _ = write!(
                html,
                "<span title=\"Remove\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;\
                 line-height:{h}px;color:{muted};font-size:18px\">&#215;</span>"
            );
        }
        y += ROW;
    }
    html.push_str("</main></body></html>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manager_imports_exports_and_removes() {
        let dir =
            std::env::temp_dir().join(format!("rustic-bookmarks-page-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rustic-harness/tests/fixtures/bookmarks/firefox.html");
        let mut tree = Bookmarks::new();
        let said = import(&mut tree, &fixture).unwrap();
        assert!(said.contains("skipped 1"), "{said}");
        assert_eq!(tree.children(BAR).len(), 2);
        let out = dir.join("export.html");
        export(&tree, &out).unwrap();
        let mut again = Bookmarks::new();
        import(&mut again, &out).unwrap();
        assert_eq!(again.walk(OTHER).len(), tree.walk(OTHER).len());
        assert!(import(&mut again, &dir.join("missing.html")).is_err());
        std::fs::write(dir.join("not.txt"), "hello").unwrap();
        assert!(import(&mut again, &dir.join("not.txt")).is_err());
        // A row's remove button removes it.
        let first = tree.children(BAR)[0];
        let (hits, _) = layout(&tree, 1000.0);
        let (l, t, w, h) = hits
            .iter()
            .find(|(hit, _)| *hit == Hit::Remove(first))
            .unwrap()
            .1;
        assert_eq!(
            hit(&tree, 1000.0, l + w / 2.0, t + h / 2.0),
            Some(Hit::Remove(first))
        );
        let theme = Theme::get(rustic_harness::tokens::ThemeName::Dark);
        let html = document(&tree, &PageState::default(), 1000.0, 600.0, 0.0, &theme);
        assert!(html.contains("Bookmarks bar") && html.contains("Other bookmarks"));
        assert!(html.is_ascii());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
