//! `rustic://shields` and `rustic://extensions` (HAR-11), and making
//! Rustic the default browser. Pages are drawn and hit-tested by the
//! broker; no script runs.

use std::fmt::Write as _;
use std::path::Path;

use rustic_harness::tokens::{Role, Theme, metrics};

pub use crate::error_pages::{
    NetworkErrorPageKind, PageError, PageErrorKind, classify_network_error, error_page_hit,
    error_retry_rect, render_error_page, render_network_error_page,
};

/// What the Shields page shows (figures from the filtering engine).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShieldsPage {
    /// Whether content filtering is configured.
    pub available: bool,
    /// Requests blocked since start, on every site.
    pub blocked_total: u64,
    /// Sites with Shields down.
    pub trusted: Vec<String>,
}

const MARGIN: f64 = 48.0;
const MAX_CONTENT: f64 = 760.0;
const LIST_TOP: f64 = 196.0;
const ROW: f64 = 48.0;
const BUTTON: f64 = 72.0;

fn column(width: f64) -> (f64, f64) {
    (MARGIN, (width - 2.0 * MARGIN).clamp(0.0, MAX_CONTENT))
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

/// The "Put Shields up" button of trusted site `index`.
fn remove_rect(width: f64, index: usize) -> (f64, f64, f64, f64) {
    let (left, content) = column(width);
    let top = LIST_TOP + ROW * index as f64;
    (
        left + content - BUTTON,
        top + (ROW - 28.0) / 2.0,
        BUTTON,
        28.0,
    )
}

/// The trusted site whose button a click at page coordinates hits.
pub fn shields_hit(page: &ShieldsPage, width: f64, x: f64, y: f64) -> Option<String> {
    page.trusted.iter().enumerate().find_map(|(index, host)| {
        let (l, t, w, h) = remove_rect(width, index);
        (x >= l && x < l + w && y >= t && y < t + h).then(|| host.clone())
    })
}

/// The Shields page as a document `width` by `height` CSS pixels.
pub fn shields_document(
    page: &ShieldsPage,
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
    let radius = metrics::RADIUS_CONTROL;
    let (left, content) = column(width);
    let total = LIST_TOP + ROW * page.trusted.len().max(1) as f64 + 48.0;
    let scroll = scroll.clamp(0.0, (total - height).max(0.0));
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         p,h1,h2,span{{position:absolute;margin:0;white-space:pre;overflow:hidden;font:14px system-ui,sans-serif;}}\
         h1{{font:500 20px/28px system-ui,sans-serif;}}\
         h2{{font:500 15px/20px system-ui,sans-serif;color:{accent};}}\
         span{{box-sizing:border-box;text-align:center;border-radius:{radius}px;}}\
         </style></head><body style=\"height:{height}px;overflow:hidden\">\
         <main aria-label=\"Shields\" style=\"position:absolute;left:0;top:{}px;width:{width}px;height:{total}px\">\
         <h1 style=\"left:{left}px;top:36px;width:300px;height:28px\">Shields</h1>",
        -scroll
    );
    let summary = if page.available {
        format!(
            "{} requests blocked since Rustic started. Shields use the filter lists Rustic was started with.",
            page.blocked_total
        )
    } else {
        "Content filtering is off: Rustic was started without filter lists.".to_owned()
    };
    let _ = write!(
        html,
        "<p style=\"left:{left}px;top:84px;width:{content}px;height:44px;color:{muted};white-space:normal\">{}</p>\
         <h2 style=\"left:{left}px;top:156px;width:{content}px;height:20px\">Sites with Shields down</h2>",
        escape(&summary)
    );
    if page.trusted.is_empty() {
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{LIST_TOP}px;width:{content}px;height:24px;color:{muted}\">\
             Shields are up everywhere. Turn them down for a site from the Shields button.</p>"
        );
    }
    for (index, host) in page.trusted.iter().enumerate() {
        let top = LIST_TOP + ROW * index as f64;
        let (l, t, w, h) = remove_rect(width, index);
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{top}px;width:{content}px;height:{ROW}px;border-top:1px solid {sunken}\"></p>\
             <p dir=\"ltr\" style=\"left:{left}px;top:{}px;width:{}px;height:20px\">{}</p>\
             <span role=\"button\" tabindex=\"0\" style=\"left:{l}px;top:{t}px;width:{w}px;height:{h}px;line-height:{h}px;background:{raised};\
             border:1px solid {sunken};color:{accent}\">Put up</span>",
            top + 14.0,
            content - BUTTON - 16.0,
            escape(host)
        );
    }
    html.push_str("</main></body></html>");
    html
}

/// The extensions page: each extension with a toolbar action and its
/// badge.
pub fn extensions_document(
    actions: &[(String, Option<String>)],
    width: f64,
    height: f64,
    theme: &Theme,
) -> String {
    let surface = theme.color(Role::Surface);
    let sunken = theme.color(Role::Sunken);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let (left, content) = column(width);
    let mut html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>\
         html,body{{margin:0;background:{surface};color:{ink};}}\
         p,h1{{position:absolute;margin:0;white-space:pre;overflow:hidden;font:14px system-ui,sans-serif;}}\
         h1{{font:500 20px/28px system-ui,sans-serif;}}\
         </style></head><body style=\"height:{height}px;overflow:hidden\">\
         <h1 style=\"left:{left}px;top:36px;width:300px;height:28px\">Extensions</h1>"
    );
    if actions.is_empty() {
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:96px;width:{content}px;height:44px;color:{muted};white-space:normal\">\
             No extensions are installed. Start Rustic with --extension to add one.</p>"
        );
    }
    for (index, (name, badge)) in actions.iter().enumerate() {
        let top = 96.0 + ROW * index as f64;
        let badge = badge
            .as_ref()
            .map(|b| {
                format!(
                    "  <i style=\"font-style:normal;color:{muted}\">{}</i>",
                    escape(b)
                )
            })
            .unwrap_or_default();
        let _ = write!(
            html,
            "<p style=\"left:{left}px;top:{top}px;width:{content}px;height:{ROW}px;line-height:{ROW}px;\
             border-top:1px solid {sunken}\">{}{badge}</p>",
            escape(name)
        );
    }
    html.push_str("</body></html>");
    html
}

/// The desktop entry that registers Rustic for web pages and `http(s)`
/// links on Linux and the BSDs.
pub fn desktop_entry(exe: &Path) -> String {
    let exe = exe.to_string_lossy().replace(['"', '\\', '`', '$'], "");
    format!(
        "[Desktop Entry]\nType=Application\nName=Rustic\nComment=Browse the web\n\
         Exec=\"{exe}\" view %u\nTerminal=false\nCategories=Network;WebBrowser;\n\
         MimeType=text/html;application/xhtml+xml;x-scheme-handler/http;x-scheme-handler/https;\n"
    )
}

/// Make Rustic the default browser, as each platform allows: Linux writes
/// the desktop entry and sets it with `xdg-settings`; Windows and macOS
/// open their default-apps settings, where the user confirms. Returns what
/// to tell the user.
pub fn make_default() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let open = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .status()
            .map_err(|e| format!("{program}: {e}"))
            .and_then(|status| {
                status
                    .success()
                    .then_some(())
                    .ok_or(format!("{program} failed"))
            })
    };
    if cfg!(windows) {
        open("cmd", &["/C", "start", "", "ms-settings:defaultapps"])?;
        return Ok("Choose Rustic as the web browser in Default apps.".to_owned());
    }
    if cfg!(target_os = "macos") {
        open(
            "/usr/bin/open",
            &["x-apple.systempreferences:com.apple.Desktop-Settings.extension"],
        )?;
        return Ok("Choose Rustic as the default web browser in Desktop & Dock.".to_owned());
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))
        .ok_or("no home folder")?;
    let dir = data.join("applications");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("rustic.desktop"), desktop_entry(&exe)).map_err(|e| e.to_string())?;
    open(
        "xdg-settings",
        &["set", "default-web-browser", "rustic.desktop"],
    )?;
    Ok("Rustic is now the default browser.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shields_page_lists_trusted_sites_and_its_buttons_hit() {
        let page = ShieldsPage {
            available: true,
            blocked_total: 12,
            trusted: vec!["a.example".into(), "b.example".into()],
        };
        let (l, t, w, h) = remove_rect(1000.0, 1);
        assert_eq!(
            shields_hit(&page, 1000.0, l + w / 2.0, t + h / 2.0).as_deref(),
            Some("b.example")
        );
        assert_eq!(shields_hit(&page, 1000.0, 1.0, 1.0), None);
        let theme = Theme::get(rustic_harness::tokens::ThemeName::Light);
        let html = shields_document(&page, 1000.0, 600.0, 0.0, &theme);
        assert!(html.contains("12 requests blocked") && html.contains("b.example"));
        let off = shields_document(&ShieldsPage::default(), 1000.0, 600.0, 0.0, &theme);
        assert!(off.contains("Content filtering is off"));
        let ext = extensions_document(&[("Demo".into(), Some("3".into()))], 1000.0, 600.0, &theme);
        assert!(ext.contains("Demo") && ext.contains(">3<"));
    }

    #[test]
    fn the_desktop_entry_registers_web_links_without_shell_tricks() {
        let entry = desktop_entry(Path::new("/opt/rus\"tic $HOME/bin/rustic"));
        assert!(entry.contains("x-scheme-handler/https"));
        assert!(entry.contains("Exec=\"/opt/rustic HOME/bin/rustic\" view %u"));
    }
}
