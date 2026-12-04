//! `harness-parsers` (HAR-12): every parser of the browser harness, fed
//! the same hostile bytes: settings and policy files, keymap overrides,
//! address-field input, history, bookmarks (Netscape bookmark files from
//! other browsers), sessions, site permissions, downloads and site zoom.
//!
//! Invariants: nothing panics; loading is total; and each format is a
//! fixed point after one load, so what a damaged file loads to is saved
//! and loaded back unchanged (`from_text(to_text(x)) == x`).

use rustic_harness::Platform;
use rustic_harness::bookmarks::Bookmarks;
use rustic_harness::downloads::Downloads;
use rustic_harness::history::History;
use rustic_harness::keymap::Keymap;
use rustic_harness::omnibox::{Interpretation, engine, interpret};
use rustic_harness::permissions::Permissions;
use rustic_harness::session::{SavedSession, SiteZoom};
use rustic_harness::settings::{HEADER, POLICY_HEADER, Settings};

use crate::Target;

/// Seeds: one valid file of each format.
pub(crate) fn seeds() -> Vec<Vec<u8>> {
    [
        format!("{HEADER}\nappearance.theme = dark\ntabs.live_pages = 4\nbogus\n"),
        format!("{POLICY_HEADER}\nprivacy.https_only = true\n"),
        "mod+k = find\nctrl+shift+x = new-tab\n".to_owned(),
        "rustic://settings/privacy".to_owned(),
        "rustic-history 1\n100 3 1 https://a.example/\tA title\n".to_owned(),
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<DL><p><DT><H3 PERSONAL_TOOLBAR_FOLDER=\"true\">Bar</H3>\
         <DL><p><DT><A HREF=\"https://a.example/\">A &amp; B</A></DL><p></DL><p>"
            .to_owned(),
        "rustic-session 1\nactive 0\ntab pinned group Work\n*entry 0 10 https://a.example/\n".to_owned(),
        "rustic-permissions 1\nhttps://a.example camera allow 5\n".to_owned(),
        "rustic-downloads 1\n9\tsaved\ta.pdf\thttps://a.example/a.pdf\t/d/a.pdf\n".to_owned(),
        "rustic-zoom 1\nhttps://a.example 1.25\n".to_owned(),
    ]
    .into_iter()
    .map(String::into_bytes)
    .chain(vocabulary_seeds())
    .collect()
}

/// One seed per setting, per keymap command and per address-field case,
/// and the bookmark files of three browsers.
fn vocabulary_seeds() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for def in rustic_harness::settings::SCHEMA {
        let value = rustic_harness::settings::Value::from(def.default);
        out.push(format!("{HEADER}\n{} = {value}\n", def.key).into_bytes());
        out.push(format!("{POLICY_HEADER}\n{} = {value}\n", def.key).into_bytes());
    }
    for command in rustic_harness::keymap::Command::SIMPLE {
        out.push(format!("ctrl+alt+k = {}\n", command.id()).into_bytes());
    }
    for input in [
        "example.com",
        "https://a.example/path?q=1#f",
        "rust programming",
        "localhost:8080",
        "javascript:alert(1)",
        "data:text/html,x",
        "file:///etc/hosts",
        "/home/user/page.html",
        "C:\\Users\\page.html",
        "[::1]:443",
        "xn--bcher-kva.example",
        "  spaced  ",
    ] {
        out.push(input.as_bytes().to_vec());
    }
    for file in [
        include_str!("../../rustic-harness/tests/fixtures/bookmarks/chrome.html"),
        include_str!("../../rustic-harness/tests/fixtures/bookmarks/firefox.html"),
        include_str!("../../rustic-harness/tests/fixtures/bookmarks/safari.html"),
    ] {
        out.push(file.as_bytes().to_vec());
    }
    out
}

/// Every harness parser.
pub(crate) struct HarnessParsersTarget;

fn fixed_point<T: PartialEq + std::fmt::Debug>(
    what: &str,
    first: T,
    to_text: impl Fn(&T) -> String,
    from_text: impl Fn(&str) -> T,
) -> Result<(), String> {
    let text = to_text(&first);
    let again = from_text(&text);
    if again != first {
        return Err(format!(
            "{what}: a saved load reads back differently: {first:?} vs {again:?}"
        ));
    }
    Ok(())
}

impl Target for HarnessParsersTarget {
    fn name(&self) -> &'static str {
        "harness-parsers"
    }

    fn max_len(&self) -> usize {
        8192
    }

    fn dictionary(&self) -> &'static [&'static [u8]] {
        &[
            b"rustic-settings 1\n",
            b"rustic-policy 1\n",
            b"rustic-history 1\n",
            b"rustic-session 1\n",
            b"rustic-permissions 1\n",
            b"rustic-downloads 1\n",
            b"rustic-zoom 1\n",
            b" = ",
            b"\t",
            b"\n",
            b"*entry ",
            b"tab pinned group ",
            b"<DT><H3>",
            b"<DT><A HREF=\"",
            b"<DL><p>",
            b"</DL>",
            b"&#x",
            b"https://",
            b"javascript:",
            b"rustic://",
            b"mod+",
            b"\xe2\x80\xae",
        ]
    }

    fn check(&self, input: &[u8]) -> Result<(), String> {
        let text = String::from_utf8_lossy(input);
        // Settings and policy.
        let (settings, _) = Settings::from_text(&text);
        fixed_point("settings", settings.clone(), Settings::to_text, |t| {
            Settings::from_text(t).0
        })?;
        let mut locked = settings;
        locked.apply_policy(&text);
        // Keymap overrides on every platform.
        for platform in Platform::ALL {
            let (keymap, _) = Keymap::with_overrides(platform, &text);
            let again = Keymap::with_overrides(platform, &keymap.overrides_text()).0;
            if again != keymap {
                return Err(format!("keymap overrides on {platform:?} do not read back"));
            }
        }
        // The address field never turns input into a javascript: or data:
        // navigation.
        for line in text.lines().take(16) {
            if let Interpretation::Navigate(url) = interpret(line, engine("duckduckgo")) {
                let lower = url.to_ascii_lowercase();
                if lower.starts_with("javascript:") || lower.starts_with("data:") {
                    return Err(format!("{line:?} navigates to {url:?}"));
                }
            }
        }
        // Stores.
        let history = History::from_text(&text).0.to_text();
        if History::from_text(&history).0.to_text() != history {
            return Err("history does not read back".to_owned());
        }
        let (bookmarks, _) = Bookmarks::import(&text);
        let (again, lost) = Bookmarks::import(&bookmarks.export());
        let count = |tree: &Bookmarks| {
            tree.walk(rustic_harness::bookmarks::BAR).len()
                + tree.walk(rustic_harness::bookmarks::OTHER).len()
        };
        if lost != 0 || count(&again) != count(&bookmarks) {
            return Err("bookmarks do not survive an export".to_owned());
        }
        fixed_point(
            "session",
            SavedSession::from_text(&text),
            SavedSession::to_text,
            SavedSession::from_text,
        )?;
        let permissions = Permissions::from_text(&text).0;
        if Permissions::from_text(&permissions.to_text()).0.to_text() != permissions.to_text() {
            return Err("permissions do not read back".to_owned());
        }
        fixed_point(
            "downloads",
            Downloads::from_text(&text).0,
            Downloads::to_text,
            |t| Downloads::from_text(t).0,
        )?;
        fixed_point(
            "zoom",
            SiteZoom::from_text(&text),
            SiteZoom::to_text,
            SiteZoom::from_text,
        )?;
        Ok(())
    }
}
