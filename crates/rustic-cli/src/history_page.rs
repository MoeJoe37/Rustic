//! `rustic://history` (HAR-06): the most recent visits, newest first, each
//! opening its page, with a remove button per row and "Clear browsing
//! data" for everything. Drawn and hit-tested by the broker like the
//! settings page; no script runs.

use std::fmt::Write as _;

use rustic_harness::history::History;
use rustic_harness::tokens::{Role, Theme, metrics};

use crate::chrome::Rect;

/// Most visits the page lists.
pub const SHOWN: usize = 500;

const MARGIN: f64 = 48.0;
const MAX_CONTENT: f64 = 760.0;
const LIST_TOP: f64 = 96.0;
const ROW: f64 = 56.0;
const BUTTON: f64 = 28.0;
const CHARACTER_WIDTH: f64 = 6.8;

/// What a click on the page can hit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hit {
    /// Clear all browsing history.
    ClearAll,
    /// Open the visit at this index of the list.
    Open(usize),
    /// Remove the visit at this index of the list.
    Remove(usize),
}

fn column(width: f64) -> (f64, f64) {
    (MARGIN, (width - 2.0 * MARGIN).clamp(0.0, MAX_CONTENT))
}

/// Every clickable region in page coordinates, and the page's height.
pub fn layout(history: &History, width: f64) -> (Vec<(Hit, Rect)>, f64) {
    let (left, content) = column(width);
    let mut hits = Vec::new();
    if !history.is_empty() {
        hits.push((Hit::ClearAll, (left + content - 168.0, 36.0, 168.0, 32.0)));
    }
    let shown = history.len().min(SHOWN);
    for index in 0..shown {
        let top = LIST_TOP + ROW * index as f64;
        // The remove button wins over its row.
        hits.push((
            Hit::Remove(index),
            (
                left + content - BUTTON - 4.0,
                top + (ROW - BUTTON) / 2.0,
                BUTTON,
                BUTTON,
            ),
        ));
        hits.push((Hit::Open(index), (left, top, content - BUTTON - 8.0, ROW)));
    }
    (hits, LIST_TOP + ROW * shown.max(1) as f64 + 48.0)
}

/// What a click at page coordinates hits.
pub fn hit(history: &History, width: f64, x: f64, y: f64) -> Option<Hit> {
    layout(history, width)
        .0
        .into_iter()
        .find(|&(_, (l, t, w, h))| x >= l && x < l + w && y >= t && y < t + h)
        .map(|(hit, _)| hit)
}

/// When a visit was, in words.
pub fn when(last: u64, now: u64) -> String {
    let days = now.saturating_sub(last) / 86_400;
    match days {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        2..=30 => format!("{days} days ago"),
        _ => format!("{} months ago", (days / 30).max(1)),
    }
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
/// `scroll`, at wall-clock `now`, in `theme`.
pub fn document(
    history: &History,
    width: f64,
    height: f64,
    scroll: f64,
    now: u64,
    theme: &Theme,
) -> String {
    let surface = theme.color(Role::Surface);
    let raised = theme.color(Role::Raised);
    let sunken = theme.color(Role::Sunken);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let danger = theme.color(Role::Danger);
    let radius = metrics::RADIUS_CONTROL;
    let (hits, total) = layout(history, width);
    let scroll = scroll.clamp(0.0, (total - height).max(0.0));
    let (left, content) = column(width);
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         p,h1,span{{position:absolute;margin:0;white-space:pre;overflow:hidden;\
         font:14px system-ui,sans-serif;}}\
         h1{{font:500 20px/28px system-ui,sans-serif;}}\
         span{{box-sizing:border-box;text-align:center;border-radius:{radius}px;}}\
         </style></head><body style=\"height:{height}px;overflow:hidden\">\
         <main aria-label=\"History\" style=\"position:absolute;left:0;top:{}px;width:{width}px;height:{total}px\">\
         <h1 style=\"left:{left}px;top:36px;width:300px;height:28px\">History</h1>",
        -scroll
    );
    let at = |wanted: Hit| {
        hits.iter()
            .find(|(hit, _)| *hit == wanted)
            .map(|&(_, rect)| rect)
    };
    if let Some((l, t, w, h)) = at(Hit::ClearAll) {
        let _ = write!(
            html,
            "<span role=\"button\" tabindex=\"0\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{h}px;\
             background:{raised};color:{danger};border:1px solid {sunken}\">Clear browsing data</span>"
        );
    }
    let recent = history.recent(SHOWN);
    if recent.is_empty() {
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{LIST_TOP}px;width:{content}px;height:24px;color:{muted}\">\
             Pages you visit will appear here.</p>"
        );
    }
    for (index, entry) in recent.iter().enumerate() {
        let top = LIST_TOP + ROW * index as f64;
        let text_width = content - 160.0;
        let title = if entry.title.is_empty() {
            entry.short_url()
        } else {
            entry.title.as_str()
        };
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{top}px;width:{content}px;height:{ROW}px;\
             border-top:1px solid {sunken}\"></p>\
             <p role=\"link\" tabindex=\"0\" style=\"left:{left}px;top:{}px;width:{text_width}px;height:20px;font-weight:500\">{}</p>\
             <p dir=\"ltr\" style=\"left:{left}px;top:{}px;width:{text_width}px;height:20px;color:{muted};font-size:13px\">{}</p>\
             <p style=\"left:{}px;top:{}px;width:110px;height:20px;color:{muted};font-size:13px;text-align:right\">{}</p>",
            top + 9.0,
            escape(&fit(title, text_width)),
            top + 30.0,
            escape(&fit(entry.short_url(), text_width)),
            left + content - BUTTON - 124.0,
            top + 18.0,
            escape(&when(entry.last, now)),
        );
        if let Some((l, t, w, h)) = at(Hit::Remove(index)) {
            let _ = write!(
                html,
                "<span role=\"button\" tabindex=\"0\" aria-label=\"Remove from history\" title=\"Remove from history\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;\
                 line-height:{h}px;color:{muted};font-size:18px\">&#215;</span>"
            );
        }
    }
    html.push_str("</main></body></html>");
    html
}

/// The URL of the visit at `index` of the list.
pub fn url_at(history: &History, index: usize) -> Option<String> {
    history.recent(SHOWN).get(index).map(|e| e.url.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_open_and_remove_and_clear_all_empties_the_page() {
        let mut history = History::new();
        history.record("https://a.example/", "A", true, 1_000_000);
        history.record("https://b.example/x", "B", false, 2_000_000);
        // Newest first.
        assert_eq!(url_at(&history, 0).as_deref(), Some("https://b.example/x"));
        let (hits, _) = layout(&history, 1000.0);
        let center = |wanted: Hit| {
            let (l, t, w, h) = hits.iter().find(|(hit, _)| *hit == wanted).unwrap().1;
            (l + w / 2.0, t + h / 2.0)
        };
        let (x, y) = center(Hit::Remove(1));
        assert_eq!(hit(&history, 1000.0, x, y), Some(Hit::Remove(1)));
        let (x, y) = center(Hit::Open(0));
        assert_eq!(hit(&history, 1000.0, x, y), Some(Hit::Open(0)));
        let theme = Theme::get(rustic_harness::tokens::ThemeName::Light);
        let html = document(&history, 1000.0, 600.0, 0.0, 2_000_000, &theme);
        assert!(html.contains("Clear browsing data") && html.contains("Today"));
        assert!(html.is_ascii());
        history.clear(rustic_harness::history::Range::All);
        let html = document(&history, 1000.0, 600.0, 0.0, 2_000_000, &theme);
        assert!(html.contains("Pages you visit will appear here."));
        assert_eq!(when(0, 3 * 86_400), "3 days ago");
        assert_eq!(when(0, 70 * 86_400), "2 months ago");
    }
}
