//! Accessible `rustic://crashes` page allowing users to review, send, dismiss,
//! or delete local crash reports (`stability.crash_reports`).

use std::fmt::Write as _;

use rustic_harness::crash_reports::{CrashReportStatus, CrashReportStore};
use rustic_harness::tokens::{Role, Theme};

/// Render the `rustic://crashes` review page in `theme`.
#[must_use]
pub fn render_crashes_page_html(store: &CrashReportStore, theme: &Theme) -> String {
    let surface = theme.color(Role::Raised);
    let sunken = theme.color(Role::Sunken);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let border = theme.color(Role::Boundary);

    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Crash reports</title><style>\
         html,body{{margin:0;background:{sunken};color:{ink};font:14px/1.5 system-ui,sans-serif;}}\
         main{{max-width:760px;margin:32px auto;background:{surface};border:1px solid {border};\
         border-radius:8px;padding:24px;}}\
         h1{{margin:0 0 8px;font-size:22px;}} .muted{{color:{muted};margin:0 0 20px;}}\
         .card{{border:1px solid {border};border-radius:6px;padding:14px;margin-bottom:14px;background:{sunken};}}\
         pre{{font:12px/1.4 monospace;background:{surface};padding:8px;border-radius:4px;overflow:auto;}}\
         .actions{{display:flex;gap:8px;margin-top:10px;}}\
         .btn{{padding:4px 10px;border:1px solid {border};border-radius:4px;background:{surface};}}\
         </style></head><body><main aria-label=\"Crash reports\" tabindex=\"0\">"
    );

    html.push_str("<h1>Crash reports</h1>");
    html.push_str(
        "<p class=\"muted\">Crash reports stay on your device until you review and choose to send them.</p>",
    );

    if store.all().is_empty() {
        html.push_str("<p>No crash reports recorded.</p>");
    } else {
        for report in store.all().iter().rev() {
            let _ = write!(
                html,
                "<article class=\"card\"><h2>{} ({}, {})</h2><p>{}</p>",
                escape_html(&report.id),
                report.process.as_str(),
                report.status.as_str(),
                escape_html(&report.summary)
            );
            if let Some(url) = &report.redacted_url {
                let _ = write!(html, "<p>URL: {}</p>", escape_html(url));
            }
            if !report.frames.is_empty() {
                html.push_str("<pre>");
                for frame in &report.frames {
                    let _ = writeln!(html, "{}", escape_html(frame));
                }
                html.push_str("</pre>");
            }
            html.push_str("<div class=\"actions\">");
            if report.status == CrashReportStatus::PendingReview {
                let _ = write!(
                    html,
                    "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Send {}\">Send report</span>",
                    escape_html(&report.id)
                );
                let _ = write!(
                    html,
                    "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Dismiss {}\">Dismiss</span>",
                    escape_html(&report.id)
                );
            }
            let _ = write!(
                html,
                "<span class=\"btn\" role=\"button\" tabindex=\"0\" aria-label=\"Delete {}\">Delete</span>",
                escape_html(&report.id)
            );
            html.push_str("</div></article>");
        }
    }

    html.push_str("</main></body></html>");
    html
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
