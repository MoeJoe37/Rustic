//! Accessible first-run onboarding page (`ui.first_run`).

use std::fmt::Write as _;

use rustic_harness::first_run::{
    ExternalBrowser, FIRST_RUN_SEARCH_ENGINES, FirstRunStep, FirstRunWizard,
};
use rustic_harness::tokens::{Role, Theme};

/// Render the interactive first-run onboarding wizard as an accessible HTML/CSS
/// document in `theme`.
#[must_use]
pub fn render_first_run_html(wizard: &FirstRunWizard, theme: &Theme) -> String {
    let surface = theme.color(Role::Raised);
    let sunken = theme.color(Role::Sunken);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let accent = theme.color(Role::Accent);
    let border = theme.color(Role::Boundary);

    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Welcome to Rustic</title><style>\
         html,body{{margin:0;background:{sunken};color:{ink};font:15px/1.5 system-ui,sans-serif;}}\
         main{{max-width:680px;margin:40px auto;background:{surface};border:1px solid {border};\
         border-radius:10px;padding:28px;}}\
         h1{{margin:0 0 12px;font-size:24px;}} h2{{margin:20px 0 10px;font-size:17px;}}\
         .muted{{color:{muted};}} .grid{{display:flex;flex-wrap:wrap;gap:10px;margin:12px 0;}}\
         .choice{{padding:10px 14px;border:1px solid {border};border-radius:6px;background:{sunken};}}\
         .choice.selected{{border:2px solid {accent};font-weight:600;}}\
         .actions{{display:flex;justify-content:space-between;margin-top:24px;}}\
         .btn{{padding:8px 16px;border:1px solid {border};border-radius:6px;background:{sunken};}}\
         </style></head><body><main aria-label=\"Welcome to Rustic\" tabindex=\"0\">"
    );

    html.push_str("<h1>Welcome to Rustic</h1>");
    match wizard.step {
        FirstRunStep::Welcome => {
            html.push_str(
                "<p class=\"muted\">Set up your privacy-first browser in under a minute.</p>",
            );
        }
        FirstRunStep::ImportData => {
            html.push_str("<h2>Import bookmarks and passwords</h2><div class=\"grid\">");
            for browser in ExternalBrowser::ALL {
                let cls = if wizard.selected_browser == Some(browser) {
                    "choice selected"
                } else {
                    "choice"
                };
                let _ = write!(
                    html,
                    "<span class=\"{cls}\" role=\"button\" tabindex=\"0\">{}</span>",
                    browser.label()
                );
            }
            html.push_str("</div>");
            if let Some(summary) = wizard.import_summary {
                let _ = write!(
                    html,
                    "<p>Imported {} bookmarks and {} passwords.</p>",
                    summary.bookmarks_imported, summary.passwords_imported
                );
            }
        }
        FirstRunStep::SearchEngine => {
            html.push_str("<h2>Choose your default search engine</h2><div class=\"grid\">");
            for (id, label) in FIRST_RUN_SEARCH_ENGINES {
                let cls = if wizard.search_engine == id {
                    "choice selected"
                } else {
                    "choice"
                };
                let _ = write!(
                    html,
                    "<span class=\"{cls}\" role=\"button\" tabindex=\"0\">{label}</span>"
                );
            }
            html.push_str("</div>");
        }
        FirstRunStep::Appearance => {
            let _ = write!(
                html,
                "<h2>Appearance</h2><p>Selected theme: {:?}</p>",
                wizard.theme
            );
        }
        FirstRunStep::Complete => {
            let _ = write!(
                html,
                "<h2>You are ready to browse</h2><p>Default search engine: {}</p>",
                wizard.search_engine
            );
        }
    }

    html.push_str("<div class=\"actions\">");
    html.push_str("<span class=\"btn\" role=\"button\" tabindex=\"0\">Back</span>");
    html.push_str("<span class=\"btn\" role=\"button\" tabindex=\"0\">Continue</span>");
    html.push_str("</div></main></body></html>");
    html
}
