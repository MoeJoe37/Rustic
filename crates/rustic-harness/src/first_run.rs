//! First-run onboarding wizard and browser data importers (`ui.first_run`).
//!
//! Guides new users through importing bookmarks and passwords from existing
//! browsers (Chrome, Firefox, Edge, Brave, Safari), selecting a default search
//! engine, and choosing a theme before launching the browser.

use crate::bookmarks::{BAR, Bookmarks};
use crate::passwords::PasswordVault;
use crate::settings::Settings;
use crate::tokens::ThemeName;

/// External browsers Rustic can import bookmarks and passwords from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExternalBrowser {
    /// Google Chrome (Chromium JSON bookmarks + CSV passwords).
    Chrome,
    /// Mozilla Firefox (Netscape HTML bookmarks + CSV passwords).
    Firefox,
    /// Microsoft Edge (Chromium JSON bookmarks + CSV passwords).
    Edge,
    /// Brave Browser (Chromium JSON bookmarks + CSV passwords).
    Brave,
    /// Apple Safari (Netscape HTML bookmarks + CSV passwords).
    Safari,
}

impl ExternalBrowser {
    /// All supported import sources.
    pub const ALL: [Self; 5] = [
        Self::Chrome,
        Self::Firefox,
        Self::Edge,
        Self::Brave,
        Self::Safari,
    ];

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Firefox => "Mozilla Firefox",
            Self::Edge => "Microsoft Edge",
            Self::Brave => "Brave",
            Self::Safari => "Safari",
        }
    }

    /// Whether this browser stores bookmarks in Chromium's JSON format.
    #[must_use]
    pub const fn uses_chromium_json(self) -> bool {
        matches!(self, Self::Chrome | Self::Edge | Self::Brave)
    }
}

/// Summary of an import operation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ImportSummary {
    /// Number of bookmarks imported.
    pub bookmarks_imported: usize,
    /// Number of saved logins imported into the password vault.
    pub passwords_imported: usize,
    /// Number of invalid or duplicate rows skipped.
    pub skipped: usize,
}

/// Parse `(title, url)` bookmark entries from a Chromium/Chrome/Edge/Brave
/// `Bookmarks` JSON file in safe, dependency-free Rust.
#[must_use]
pub fn parse_chromium_bookmarks_json(json: &str) -> Vec<(String, String)> {
    const MAX_BOOKMARKS: usize = 50_000;
    let mut results = Vec::new();
    let bytes = json.as_bytes();
    let mut i = 0usize;

    // Scan each JSON object block `{ ... }` that contains `"type": "url"`,
    // extracting `"name"` and `"url"` strings cleanly without recursion.
    while i < bytes.len() && results.len() < MAX_BOOKMARKS {
        if bytes[i] == b'{' {
            // Find the end of a leaf object (no nested `{` before `}`).
            let mut j = i + 1;
            let mut in_str = false;
            let mut escape = false;
            let mut has_nested = false;
            while j < bytes.len() {
                let b = bytes[j];
                if in_str {
                    if escape {
                        escape = false;
                    } else if b == b'\\' {
                        escape = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else if b == b'"' {
                    in_str = true;
                } else if b == b'{' {
                    has_nested = true;
                    break;
                } else if b == b'}' {
                    break;
                }
                j += 1;
            }
            if !has_nested && j < bytes.len() && bytes[j] == b'}' {
                let obj = &json[i + 1..j];
                if extract_json_string_field(obj, "type").as_deref() == Some("url") {
                    if let Some(url) = extract_json_string_field(obj, "url") {
                        if url.starts_with("http://") || url.starts_with("https://") {
                            let name = extract_json_string_field(obj, "name")
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| url.clone());
                            results.push((name, url));
                        }
                    }
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    results
}

fn extract_json_string_field(object_body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut search_from = 0usize;
    while let Some(rel) = object_body[search_from..].find(&needle) {
        let mut pos = search_from + rel + needle.len();
        let bytes = object_body.as_bytes();
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b':' {
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < bytes.len() && bytes[pos] == b'"' {
                pos += 1;
                let mut out = String::new();
                while pos < bytes.len() {
                    let b = bytes[pos];
                    if b == b'"' {
                        return Some(out);
                    }
                    if b == b'\\' && pos + 1 < bytes.len() {
                        pos += 1;
                        match bytes[pos] {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'n' => out.push('\n'),
                            b't' => out.push('\t'),
                            b'r' => out.push('\r'),
                            other => out.push(char::from(other)),
                        }
                        pos += 1;
                        continue;
                    }
                    let ch = object_body[pos..].chars().next()?;
                    out.push(ch);
                    pos += ch.len_utf8();
                }
            }
        }
        search_from += rel + needle.len();
    }
    None
}

/// Import bookmarks (Chromium JSON or Netscape HTML) and optional CSV
/// passwords from `browser`.
pub fn import_from_browser(
    bookmarks: &mut Bookmarks,
    vault: Option<&mut PasswordVault>,
    browser: ExternalBrowser,
    bookmarks_payload: Option<&str>,
    passwords_csv: Option<&str>,
    now_unix: u64,
) -> ImportSummary {
    let mut summary = ImportSummary::default();

    if let Some(raw) = bookmarks_payload {
        if browser.uses_chromium_json() {
            for (title, url) in parse_chromium_bookmarks_json(raw) {
                if bookmarks.add(BAR, &title, &url, now_unix).is_some() {
                    summary.bookmarks_imported += 1;
                } else {
                    summary.skipped += 1;
                }
            }
        } else {
            let before = bookmarks.len();
            let skipped = bookmarks.import_into(raw, BAR);
            summary.bookmarks_imported += bookmarks.len().saturating_sub(before);
            summary.skipped += skipped;
        }
    }

    if let (Some(csv), Some(v)) = (passwords_csv, vault) {
        if let Ok((added, skipped)) = v.import_csv(csv, now_unix) {
            summary.passwords_imported += added;
            summary.skipped += skipped;
        } else {
            summary.skipped += 1;
        }
    }

    summary
}

/// Steps in the first-run onboarding wizard.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FirstRunStep {
    /// Welcome screen.
    #[default]
    Welcome,
    /// Import bookmarks and passwords from another browser.
    ImportData,
    /// Pick a default search engine.
    SearchEngine,
    /// Pick appearance theme and Shields defaults.
    Appearance,
    /// Summary and finish.
    Complete,
}

impl FirstRunStep {
    /// Advance to the next step.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Welcome => Self::ImportData,
            Self::ImportData => Self::SearchEngine,
            Self::SearchEngine => Self::Appearance,
            Self::Appearance | Self::Complete => Self::Complete,
        }
    }

    /// Return to the previous step.
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Welcome | Self::ImportData => Self::Welcome,
            Self::SearchEngine => Self::ImportData,
            Self::Appearance => Self::SearchEngine,
            Self::Complete => Self::Appearance,
        }
    }
}

/// Interactive state machine for Rustic's first-run setup flow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstRunWizard {
    /// Current onboarding step.
    pub step: FirstRunStep,
    /// Selected browser to import from, if any.
    pub selected_browser: Option<ExternalBrowser>,
    /// Result of the most recent import attempt.
    pub import_summary: Option<ImportSummary>,
    /// Selected default search engine identifier (`"duckduckgo"`, `"kagi"`,
    /// `"startpage"`, `"bing"`, `"google"`).
    pub search_engine: String,
    /// Selected interface theme.
    pub theme: ThemeName,
    /// Whether the wizard has completed or been skipped.
    pub finished: bool,
}

impl Default for FirstRunWizard {
    fn default() -> Self {
        Self {
            step: FirstRunStep::Welcome,
            selected_browser: None,
            import_summary: None,
            search_engine: "duckduckgo".to_owned(),
            theme: ThemeName::Light,
            finished: false,
        }
    }
}

/// Built-in search engine choices offered during first run `(id, label)`
/// matching `settings.rs`'s `search.engine` schema.
pub const FIRST_RUN_SEARCH_ENGINES: [(&str, &str); 7] = [
    ("duckduckgo", "DuckDuckGo"),
    ("brave", "Brave Search"),
    ("startpage", "Startpage"),
    ("mojeek", "Mojeek"),
    ("ecosia", "Ecosia"),
    ("google", "Google"),
    ("bing", "Bing"),
];

impl FirstRunWizard {
    /// Advance to the next step.
    pub fn next(&mut self) {
        self.step = self.step.next();
    }

    /// Go back one step.
    pub fn back(&mut self) {
        self.step = self.step.prev();
    }

    /// Choose a search engine by id (must be one of [`FIRST_RUN_SEARCH_ENGINES`]).
    pub fn choose_search_engine(&mut self, id: &str) -> bool {
        if FIRST_RUN_SEARCH_ENGINES.iter().any(|(k, _)| *k == id) {
            self.search_engine = id.to_owned();
            true
        } else {
            false
        }
    }

    /// Apply the chosen search engine and theme to `settings` and mark the
    /// wizard finished.
    pub fn finish(&mut self, settings: &mut Settings) {
        let _ = settings.set("search.engine", &self.search_engine);
        let theme_value = match self.theme {
            ThemeName::Light => "light",
            ThemeName::Dark => "dark",
            ThemeName::HighContrast => "high-contrast",
        };
        let _ = settings.set("appearance.theme", theme_value);
        self.step = FirstRunStep::Complete;
        self.finished = true;
    }
}
