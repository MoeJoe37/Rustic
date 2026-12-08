//! `rustic://downloads` (HAR-08): every download, newest first, with where
//! it was saved or why it was not, a warning on dangerous file types, a
//! remove button per row and "Clear list". Drawn and hit-tested by the
//! broker; no script runs. Files are never opened from here.

use std::fmt::Write as _;

use rustic_harness::downloads::{Danger, Downloads, Outcome};
use rustic_harness::tokens::{Role, Theme, metrics};

use crate::chrome::Rect;

const MARGIN: f64 = 48.0;
const MAX_CONTENT: f64 = 760.0;
const LIST_TOP: f64 = 96.0;
const ROW: f64 = 64.0;
const BUTTON: f64 = 28.0;
const CHARACTER_WIDTH: f64 = 6.8;

/// What a click on the page can hit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hit {
    /// Empty the list.
    ClearAll,
    /// Remove the download at this index from the list.
    Remove(usize),
}

fn column(width: f64) -> (f64, f64) {
    (MARGIN, (width - 2.0 * MARGIN).clamp(0.0, MAX_CONTENT))
}

/// Every clickable region in page coordinates, and the page's height.
pub fn layout(downloads: &Downloads, width: f64) -> (Vec<(Hit, Rect)>, f64) {
    let (left, content) = column(width);
    let mut hits = Vec::new();
    if !downloads.is_empty() {
        hits.push((Hit::ClearAll, (left + content - 120.0, 36.0, 120.0, 32.0)));
    }
    for index in 0..downloads.list().len() {
        let top = LIST_TOP + ROW * index as f64;
        hits.push((
            Hit::Remove(index),
            (
                left + content - BUTTON - 4.0,
                top + (ROW - BUTTON) / 2.0,
                BUTTON,
                BUTTON,
            ),
        ));
    }
    (
        hits,
        LIST_TOP + ROW * downloads.list().len().max(1) as f64 + 48.0,
    )
}

/// What a click at page coordinates hits.
pub fn hit(downloads: &Downloads, width: f64, x: f64, y: f64) -> Option<Hit> {
    layout(downloads, width)
        .0
        .into_iter()
        .find(|&(_, (l, t, w, h))| x >= l && x < l + w && y >= t && y < t + h)
        .map(|(hit, _)| hit)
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

/// What a row says under the file name.
pub fn detail(outcome: &Outcome, danger: Danger) -> (String, bool) {
    match (outcome, danger) {
        (Outcome::Failed(why), _) => (format!("Not saved: {why}"), true),
        (Outcome::Saved(path), Danger::Dangerous) => (
            format!(
                "This type of file can harm your computer. Open it only if you trust it. Saved to {path}"
            ),
            true,
        ),
        (Outcome::Saved(path), Danger::Safe) => (format!("Saved to {path}"), false),
    }
}

/// The page as a document `width` by `height` CSS pixels, scrolled by
/// `scroll`, in `theme`.
pub fn document(
    downloads: &Downloads,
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
    let danger = theme.color(Role::Danger);
    let radius = metrics::RADIUS_CONTROL;
    let (hits, total) = layout(downloads, width);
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
         p,h1,span{{position:absolute;margin:0;white-space:pre;overflow:hidden;\
         font:14px system-ui,sans-serif;}}\
         h1{{font:500 20px/28px system-ui,sans-serif;}}\
         span{{box-sizing:border-box;text-align:center;border-radius:{radius}px;}}\
         </style></head><body style=\"height:{height}px;overflow:hidden\">\
         <main aria-label=\"Downloads\" style=\"position:absolute;left:0;top:{}px;width:{width}px;height:{total}px\">\
         <h1 style=\"left:{left}px;top:36px;width:300px;height:28px\">Downloads</h1>",
        -scroll
    );
    if let Some((l, t, w, h)) = at(Hit::ClearAll) {
        let _ = write!(
            html,
            "<span role=\"button\" tabindex=\"0\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{h}px;\
             background:{raised};border:1px solid {sunken}\">Clear list</span>"
        );
    }
    if downloads.is_empty() {
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{LIST_TOP}px;width:{content}px;height:24px;color:{muted}\">\
             Files you download will appear here.</p>"
        );
    }
    for (index, d) in downloads.list().iter().enumerate() {
        let top = LIST_TOP + ROW * index as f64;
        let text_width = content - BUTTON - 16.0;
        let (said, warn) = detail(&d.outcome, d.danger());
        let color = if warn { danger } else { muted };
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{top}px;width:{content}px;height:{ROW}px;border-top:1px solid {sunken}\"></p>\
             <p style=\"left:{left}px;top:{}px;width:{text_width}px;height:20px;font-weight:500\">{}</p>\
             <p style=\"left:{left}px;top:{}px;width:{text_width}px;height:20px;color:{color};font-size:13px\">{}</p>\
             <p dir=\"ltr\" style=\"left:{left}px;top:{}px;width:{text_width}px;height:18px;color:{muted};font-size:12px\">{}</p>",
            top + 8.0,
            escape(&fit(&d.name, text_width)),
            top + 28.0,
            escape(&fit(&said, text_width)),
            top + 46.0,
            escape(&fit(&d.url, text_width)),
        );
        if let Some((l, t, w, h)) = at(Hit::Remove(index)) {
            let _ = write!(
                html,
                "<span role=\"button\" tabindex=\"0\" aria-label=\"Remove from list\" title=\"Remove from list\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;\
                 line-height:{h}px;color:{muted};font-size:18px\">&#215;</span>"
            );
        }
    }
    html.push_str("</main></body></html>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dangerous_and_failed_downloads_say_so() {
        let mut list = Downloads::new();
        list.add(
            "notes.txt",
            "https://a.example/n",
            Outcome::Saved("/d/notes.txt".into()),
            1,
        );
        list.add(
            "setup.exe",
            "https://a.example/s",
            Outcome::Saved("/d/setup.exe".into()),
            2,
        );
        list.add(
            "big.iso",
            "https://a.example/b",
            Outcome::Failed("larger than allowed".into()),
            3,
        );
        let theme = Theme::get(rustic_harness::tokens::ThemeName::Light);
        let html = document(&list, 1000.0, 600.0, 0.0, &theme);
        assert!(html.contains("can harm your computer"));
        assert!(html.contains("Not saved: larger than allowed"));
        assert!(html.contains("Saved to /d/notes.txt"));
        assert!(html.contains(&theme.color(Role::Danger).to_string()));
        let (hits, _) = layout(&list, 1000.0);
        let (l, t, w, h) = hits
            .iter()
            .find(|(hit, _)| *hit == Hit::Remove(2))
            .unwrap()
            .1;
        assert_eq!(
            hit(&list, 1000.0, l + w / 2.0, t + h / 2.0),
            Some(Hit::Remove(2))
        );
        assert!(html.is_ascii());
    }
}
