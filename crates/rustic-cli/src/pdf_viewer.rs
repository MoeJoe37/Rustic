//! Built-in safe-Rust PDF viewer page (`features.pdf`).
//!
//! Renders a [`rustic_codecs::pdf::PdfDocument`] into a trusted, accessible
//! HTML/CSS document styled with the active [`Theme`], complete with page
//! navigation, zoom (`25%`..=`400%`), clockwise rotation, outline bookmarks,
//! find-in-PDF match highlighting, vector graphics, and selectable text.

use std::fmt::Write as _;

use rustic_codecs::pdf::{PdfDocument, PdfOutlineItem, PdfPage};
use rustic_harness::tokens::{Role, Theme};

/// Minimum zoom percentage supported by the PDF viewer.
pub const MIN_ZOOM_PERCENT: u16 = 25;
/// Maximum zoom percentage supported by the PDF viewer.
pub const MAX_ZOOM_PERCENT: u16 = 400;
/// Step used by zoom-in / zoom-out controls.
pub const ZOOM_STEP_PERCENT: u16 = 25;

/// Interactive state of the built-in PDF viewer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PdfViewerState {
    /// Currently focused zero-based page index.
    pub current_page: usize,
    /// Display zoom percentage (`25`..=`400`, default `100`).
    pub zoom_percent: u16,
    /// User clockwise rotation applied on top of page `/Rotate` (`0`, `90`, `180`, `270`).
    pub rotation_deg: u16,
    /// Active find-in-PDF query string.
    pub find_query: String,
    /// Active search match index (0-based into [`PdfDocument::search`]).
    pub active_match: usize,
    /// Whether the document outline sidebar is expanded.
    pub show_outlines: bool,
}

impl Default for PdfViewerState {
    fn default() -> Self {
        Self {
            current_page: 0,
            zoom_percent: 100,
            rotation_deg: 0,
            find_query: String::new(),
            active_match: 0,
            show_outlines: true,
        }
    }
}

/// User actions dispatched by PDF viewer toolbar controls or shortcuts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PdfViewerAction {
    /// Move to the previous page.
    PrevPage,
    /// Move to the next page.
    NextPage,
    /// Decrease zoom by one step.
    ZoomOut,
    /// Increase zoom by one step.
    ZoomIn,
    /// Reset zoom to 100%.
    ResetZoom,
    /// Rotate all pages 90 degrees clockwise.
    RotateClockwise,
    /// Toggle the document outlines panel.
    ToggleOutlines,
    /// Jump to the next find-in-PDF match.
    NextMatch,
    /// Jump to the previous find-in-PDF match.
    PrevMatch,
}

impl PdfViewerState {
    /// Jump to `page` clamped to `0..total_pages`.
    pub fn go_to_page(&mut self, page: usize, total_pages: usize) {
        if total_pages == 0 {
            self.current_page = 0;
        } else {
            self.current_page = page.min(total_pages - 1);
        }
    }

    /// Update the find-in-PDF query and reset the active match index.
    pub fn set_find_query(&mut self, query: impl Into<String>) {
        self.find_query = query.into();
        self.active_match = 0;
    }

    /// Apply a toolbar or keyboard [`PdfViewerAction`] against `doc`.
    pub fn apply(&mut self, action: PdfViewerAction, doc: &PdfDocument) {
        let total = doc.page_count();
        match action {
            PdfViewerAction::PrevPage => {
                self.current_page = self.current_page.saturating_sub(1);
            }
            PdfViewerAction::NextPage => {
                if total > 0 && self.current_page + 1 < total {
                    self.current_page += 1;
                }
            }
            PdfViewerAction::ZoomOut => {
                self.zoom_percent = self
                    .zoom_percent
                    .saturating_sub(ZOOM_STEP_PERCENT)
                    .max(MIN_ZOOM_PERCENT);
            }
            PdfViewerAction::ZoomIn => {
                self.zoom_percent = self
                    .zoom_percent
                    .saturating_add(ZOOM_STEP_PERCENT)
                    .min(MAX_ZOOM_PERCENT);
            }
            PdfViewerAction::ResetZoom => {
                self.zoom_percent = 100;
            }
            PdfViewerAction::RotateClockwise => {
                self.rotation_deg = (self.rotation_deg + 90) % 360;
            }
            PdfViewerAction::ToggleOutlines => {
                self.show_outlines = !self.show_outlines;
            }
            PdfViewerAction::NextMatch => {
                let matches = doc.search(&self.find_query);
                if !matches.is_empty() {
                    self.active_match = (self.active_match + 1) % matches.len();
                    self.current_page = matches[self.active_match].page_index;
                }
            }
            PdfViewerAction::PrevMatch => {
                let matches = doc.search(&self.find_query);
                if !matches.is_empty() {
                    self.active_match = if self.active_match == 0 {
                        matches.len() - 1
                    } else {
                        self.active_match - 1
                    };
                    self.current_page = matches[self.active_match].page_index;
                }
            }
        }
    }
}

/// Render `doc` and its viewer chrome as a standalone, accessible HTML/CSS
/// document styled in `theme`.
#[must_use]
pub fn render_pdf_viewer_html(
    doc: &PdfDocument,
    source_label: &str,
    state: &PdfViewerState,
    theme: &Theme,
) -> String {
    let surface = theme.color(Role::Sunken);
    let raised = theme.color(Role::Raised);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let accent = theme.color(Role::Accent);
    let border = theme.color(Role::Boundary);

    let title = doc
        .metadata
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(source_label);

    let page_count = doc.page_count();
    let display_page = if page_count == 0 {
        0
    } else {
        state.current_page.min(page_count - 1) + 1
    };
    let matches = doc.search(&state.find_query);
    let needle = state.find_query.trim().to_ascii_lowercase();
    let scale = f64::from(state.zoom_percent.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT)) / 100.0;

    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title><style>\
         html,body{{margin:0;background:{surface};color:{ink};font:14px/1.4 system-ui,sans-serif;}}\
         .toolbar{{display:flex;align-items:center;gap:8px;padding:10px 16px;background:{raised};\
         border-bottom:1px solid {border};flex-wrap:wrap;}}\
         .toolbar h1{{font-size:15px;font-weight:600;margin:0 12px 0 0;}}\
         .btn{{display:inline-block;padding:4px 10px;border:1px solid {border};border-radius:4px;\
         background:{surface};color:{ink};font-size:13px;}}\
         .status{{color:{muted};font-size:13px;}}\
         .find{{padding:4px 8px;border:1px solid {border};border-radius:4px;background:{surface};\
         color:{ink};min-width:140px;}}\
         .layout{{display:flex;gap:16px;padding:16px;align-items:flex-start;}}\
         .outlines{{width:220px;background:{raised};border:1px solid {border};border-radius:6px;\
         padding:12px;flex-shrink:0;}}\
         .outlines h2{{font-size:13px;margin:0 0 8px;color:{muted};}}\
         .outlines ul{{list-style:none;margin:0;padding:0;}}\
         .outlines li{{margin:4px 0;}}\
         .pages{{flex:1;display:flex;flex-direction:column;align-items:center;gap:18px;}}\
         .page{{position:relative;background:#ffffff;color:#111111;border:1px solid {border};\
         overflow:hidden;box-sizing:border-box;}}\
         .page.current{{border:2px solid {accent};}}\
         .page-caption{{font-size:12px;color:{muted};margin-bottom:4px;}}\
         .pdf-rect{{position:absolute;box-sizing:border-box;}}\
         .pdf-run{{position:absolute;white-space:pre;line-height:1.1;}}\
         .pdf-hit{{background:#ffe066;color:#111111;}}\
         </style></head><body>",
        escape_html(title)
    );

    html.push_str("<main aria-label=\"PDF viewer\" tabindex=\"0\">");
    html.push_str("<div class=\"toolbar\" role=\"toolbar\" aria-label=\"PDF controls\">");
    let _ = write!(html, "<h1>{}</h1>", escape_html(title));
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Toggle outline\">Outline</span>",
    );
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Previous page\">Prev</span>",
    );
    let _ = write!(
        html,
        "<span class=\"status\" aria-label=\"Page number\">Page {display_page} / {page_count}</span>"
    );
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Next page\">Next</span>",
    );
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Zoom out\">-</span>",
    );
    let _ = write!(
        html,
        "<span class=\"status\" aria-label=\"Zoom level\">{}%</span>",
        state.zoom_percent
    );
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Zoom in\">+</span>",
    );
    let _ = write!(
        html,
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Rotate clockwise\">Rotate ({}deg)</span>",
        state.rotation_deg
    );
    let _ = write!(
        html,
        "<span class=\"find\" role=\"searchbox\" tabindex=\"0\" aria-label=\"Find in PDF\">{}</span>",
        if state.find_query.is_empty() {
            "Find in PDF".to_owned()
        } else {
            escape_html(&state.find_query)
        }
    );
    if !state.find_query.is_empty() {
        let active_disp = if matches.is_empty() {
            0
        } else {
            state.active_match.min(matches.len() - 1) + 1
        };
        let _ = write!(
            html,
            "<span class=\"status\">{active_disp} / {} matches</span>",
            matches.len()
        );
    }
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Download PDF\">Download</span>",
    );
    html.push_str(
        "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Print PDF\">Print</span>",
    );
    html.push_str("</div>");

    html.push_str("<div class=\"layout\">");
    if state.show_outlines && !doc.outlines.is_empty() {
        html.push_str(
            "<nav class=\"outlines\" aria-label=\"Document outline\"><h2>Outline</h2><ul>",
        );
        render_outline_items(&mut html, &doc.outlines, 0);
        html.push_str("</ul></nav>");
    }

    html.push_str("<div class=\"pages\" aria-label=\"PDF pages\">");
    if doc.pages.is_empty() {
        html.push_str("<p class=\"status\">This PDF contains no pages.</p>");
    } else {
        for page in &doc.pages {
            render_page_card(
                &mut html,
                page,
                page.index == state.current_page,
                scale,
                state.rotation_deg,
                &needle,
            );
        }
    }
    html.push_str("</div></div></main></body></html>");
    html
}

fn render_outline_items(html: &mut String, items: &[PdfOutlineItem], depth: usize) {
    if depth > 16 {
        return;
    }
    for item in items {
        let pad = depth * 12;
        let page_suffix = item
            .page_index
            .map(|p| format!(" (p. {})", p + 1))
            .unwrap_or_default();
        let _ = write!(
            html,
            "<li style=\"padding-left:{pad}px\"><a href=\"#page-{}\" tabindex=\"0\">{}{}</a></li>",
            item.page_index.unwrap_or(0) + 1,
            escape_html(&item.title),
            page_suffix
        );
        if !item.children.is_empty() {
            render_outline_items(html, &item.children, depth + 1);
        }
    }
}

fn render_page_card(
    html: &mut String,
    page: &PdfPage,
    is_current: bool,
    scale: f64,
    user_rotation: u16,
    needle: &str,
) {
    let eff_rot = (page.rotation + user_rotation) % 360;
    let (raw_w, raw_h) = if eff_rot == 90 || eff_rot == 270 {
        (page.height, page.width)
    } else {
        (page.width, page.height)
    };
    let px_w = (raw_w * scale).clamp(64.0, 4096.0);
    let px_h = (raw_h * scale).clamp(64.0, 4096.0);

    let _ = write!(
        html,
        "<section id=\"page-{}\" aria-label=\"Page {}\"><div class=\"page-caption\">Page {} ({}x{} pt, {}deg)</div>",
        page.index + 1,
        page.index + 1,
        page.index + 1,
        page.width.round() as i64,
        page.height.round() as i64,
        eff_rot
    );
    let class = if is_current { "page current" } else { "page" };
    let _ = write!(
        html,
        "<div class=\"{class}\" style=\"width:{px_w:.1}px;height:{px_h:.1}px;\">"
    );

    for rect in &page.rects {
        let left = (rect.x * scale).clamp(0.0, px_w);
        let top = (rect.y * scale).clamp(0.0, px_h);
        let w = (rect.width * scale).clamp(0.0, px_w);
        let h = (rect.height * scale).clamp(0.0, px_h);
        let bg = rect
            .fill
            .map(|c| format!("background:{};", c.to_css_hex()))
            .unwrap_or_default();
        let border = rect
            .stroke
            .map(|c| {
                format!(
                    "border:{:.1}px solid {};",
                    (rect.line_width * scale).max(1.0),
                    c.to_css_hex()
                )
            })
            .unwrap_or_default();
        let _ = write!(
            html,
            "<div class=\"pdf-rect\" style=\"left:{left:.1}px;top:{top:.1}px;width:{w:.1}px;height:{h:.1}px;{bg}{border}\"></div>"
        );
    }

    for run in &page.text_runs {
        let font_px = (run.font_size * scale).clamp(6.0, 180.0);
        let left = (run.x * scale).clamp(0.0, px_w);
        let top = ((run.y - run.font_size) * scale).clamp(0.0, px_h);
        let is_hit = !needle.is_empty() && run.text.to_ascii_lowercase().contains(needle);
        let run_class = if is_hit { "pdf-run pdf-hit" } else { "pdf-run" };
        let _ = write!(
            html,
            "<span class=\"{run_class}\" style=\"left:{left:.1}px;top:{top:.1}px;font-size:{font_px:.1}px;color:{};\">{}</span>",
            run.color.to_css_hex(),
            escape_html(&run.text)
        );
    }

    html.push_str("</div></section>");
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}
