//! What text typed in the address field means (HARNESS.md §7).
//!
//! [`interpret`] turns the field's text into a navigation, a search, an
//! internal page, a local path or a refusal. It decides *shape* only: the
//! caller parses the resulting URL with `rustic-url`, checks that a local
//! path exists, and applies HTTPS-only. Classification runs on every
//! keystroke for the inline hint, so it is linear in the input and
//! allocates only for its result.
//!
//! The rules, in order:
//! 1. ASCII tabs and line breaks are removed (as the URL parser does), so a
//!    pasted multi-line URL still works; surrounding spaces are trimmed.
//! 2. A leading `?` forces a search.
//! 3. `rustic:` names an internal page.
//! 4. A Windows drive path or a `/`, `~/` or `\\` path is a local path.
//! 5. `javascript:` and `data:` are refused: typed or pasted script URLs
//!    are a self-XSS vector, and top-level `data:` navigation is blocked.
//! 6. A host, optionally with a port and path, becomes `https://` (or
//!    `http://` for loopback and IP literals, which are secure contexts or
//!    rarely have certificates).
//! 7. Any other `scheme://` URL, and `about:`, `mailto:`, `tel:` and
//!    `view-source:`, is navigated as typed.
//! 8. Everything else, and anything with a space, `@` or a single-label
//!    host without a port, is a search.

use std::fmt::Write as _;

/// A search provider. The table's keys are exactly the `search.engine`
/// setting's choices (a test checks both directions).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SearchEngine {
    /// The setting value.
    pub key: &'static str,
    /// The name shown on the settings page and in the field's hint.
    pub name: &'static str,
    /// The results URL with `{q}` where the encoded query goes.
    pub template: &'static str,
}

/// The built-in providers, in the order the first-run picker lists them.
pub const ENGINES: &[SearchEngine] = &[
    SearchEngine {
        key: "duckduckgo",
        name: "DuckDuckGo",
        template: "https://duckduckgo.com/?q={q}",
    },
    SearchEngine {
        key: "brave",
        name: "Brave Search",
        template: "https://search.brave.com/search?q={q}",
    },
    SearchEngine {
        key: "startpage",
        name: "Startpage",
        template: "https://www.startpage.com/do/search?q={q}",
    },
    SearchEngine {
        key: "mojeek",
        name: "Mojeek",
        template: "https://www.mojeek.com/search?q={q}",
    },
    SearchEngine {
        key: "ecosia",
        name: "Ecosia",
        template: "https://www.ecosia.org/search?q={q}",
    },
    SearchEngine {
        key: "google",
        name: "Google",
        template: "https://www.google.com/search?q={q}",
    },
    SearchEngine {
        key: "bing",
        name: "Bing",
        template: "https://www.bing.com/search?q={q}",
    },
];

/// The engine for a `search.engine` value (the first one for an unknown
/// value, which validated settings never contain).
pub fn engine(key: &str) -> &'static SearchEngine {
    ENGINES.iter().find(|e| e.key == key).unwrap_or(&ENGINES[0])
}

impl SearchEngine {
    /// The results URL for a query, `application/x-www-form-urlencoded`.
    pub fn url(&self, query: &str) -> String {
        let mut encoded = String::with_capacity(query.len());
        for byte in query.bytes() {
            match byte {
                b' ' => encoded.push('+'),
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    encoded.push(char::from(byte));
                }
                _ => {
                    let _ = write!(encoded, "%{byte:02X}");
                }
            }
        }
        self.template.replace("{q}", &encoded)
    }
}

/// A browser page served by the harness, never by the network.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InternalPage {
    /// The new tab page.
    NewTab,
    /// Settings.
    Settings,
    /// History.
    History,
    /// Bookmarks manager.
    Bookmarks,
    /// Downloads.
    Downloads,
    /// Extensions.
    Extensions,
    /// Shields: blocking counts, filter lists, per-site overrides.
    Shields,
    /// Version, licences, component status.
    About,
}

impl InternalPage {
    /// Every internal page.
    pub const ALL: [Self; 8] = [
        Self::NewTab,
        Self::Settings,
        Self::History,
        Self::Bookmarks,
        Self::Downloads,
        Self::Extensions,
        Self::Shields,
        Self::About,
    ];

    /// The host in `rustic://<name>`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NewTab => "newtab",
            Self::Settings => "settings",
            Self::History => "history",
            Self::Bookmarks => "bookmarks",
            Self::Downloads => "downloads",
            Self::Extensions => "extensions",
            Self::Shields => "shields",
            Self::About => "about",
        }
    }

    /// The canonical URL.
    pub fn url(self) -> String {
        format!("rustic://{}", self.name())
    }
}

/// What the field's text means.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Interpretation {
    /// Nothing to do (empty input).
    Nothing,
    /// Navigate to this absolute URL text (the caller parses it).
    Navigate(String),
    /// Search for this query at this URL.
    Search {
        /// The query as the user typed it.
        query: String,
        /// The provider's results URL.
        url: String,
    },
    /// Open an internal page, with the rest of its path (`privacy` for
    /// `rustic://settings/privacy`).
    Internal(InternalPage, String),
    /// A file system path; the caller checks it exists and makes a
    /// `file:` URL, or searches for the text if it does not.
    LocalPath(String),
    /// Refused, with the message the field shows.
    Refused(&'static str),
}

/// Interprets address-field text with a search provider.
pub fn interpret(input: &str, search: &SearchEngine) -> Interpretation {
    let cleaned: String = input
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let text = cleaned.trim();
    if text.is_empty() {
        return Interpretation::Nothing;
    }
    let searched = |query: &str| Interpretation::Search {
        query: query.to_owned(),
        url: search.url(query),
    };
    if let Some(query) = text.strip_prefix('?') {
        let query = query.trim();
        return if query.is_empty() {
            Interpretation::Nothing
        } else {
            searched(query)
        };
    }
    let scheme = scheme_of(text);
    if scheme.as_deref() == Some("rustic") {
        return internal(&text["rustic:".len()..]);
    }
    if is_local_path(text) {
        return Interpretation::LocalPath(text.to_owned());
    }
    match scheme.as_deref() {
        Some("javascript") => {
            return Interpretation::Refused(
                "Script addresses can't be opened from the address bar.",
            );
        }
        Some("data") => {
            return Interpretation::Refused("Data addresses can't be opened as pages.");
        }
        _ => {}
    }
    if let Some(scheme) = host_scheme(text) {
        return Interpretation::Navigate(format!("{scheme}://{text}"));
    }
    if let Some(scheme) = scheme.as_deref() {
        let rest = &text[scheme.len() + 1..];
        let url_like = rest.starts_with("//") || OPAQUE_SCHEMES.contains(&scheme);
        if url_like && !text.contains(char::is_whitespace) {
            return Interpretation::Navigate(text.to_owned());
        }
    }
    searched(text)
}

/// Schemes navigated without `//` (`mailto:a@b.test`, `about:blank`).
/// Any other `word:rest` without `//` is a search, so `note:remember milk`
/// or `host:99999` never becomes a navigation.
const OPAQUE_SCHEMES: [&str; 4] = ["about", "mailto", "tel", "view-source"];

/// The lower-cased scheme if the text starts with `scheme:` (RFC 3986:
/// a letter then letters, digits, `+`, `-` or `.`).
fn scheme_of(text: &str) -> Option<String> {
    let (scheme, _) = text.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    let valid = first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then(|| scheme.to_ascii_lowercase())
}

fn internal(rest: &str) -> Interpretation {
    let rest = rest.trim_start_matches('/');
    let (name, path) = rest.split_once('/').unwrap_or((rest, ""));
    InternalPage::ALL
        .into_iter()
        .find(|page| page.name().eq_ignore_ascii_case(name))
        .map_or(
            Interpretation::Refused("There's no Rustic page with that name."),
            |page| Interpretation::Internal(page, path.trim_end_matches('/').to_owned()),
        )
}

fn is_local_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    drive
        || text.starts_with("\\\\")
        || text.starts_with("~/")
        || (text.starts_with('/') && !text.starts_with("//"))
}

/// `Some("https")` or `Some("http")` when the text is a host with an
/// optional port, path, query or fragment.
fn host_scheme(text: &str) -> Option<&'static str> {
    if text.contains(char::is_whitespace) || text.contains('@') {
        return None;
    }
    let end = text.find(['/', '?', '#']).unwrap_or(text.len());
    let authority = &text[..end];
    let (host, port) = split_port(authority)?;
    if let Some(port) = port {
        let valid = !port.is_empty()
            && port.len() <= 5
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u32>().is_ok_and(|p| p <= 65_535);
        if !valid {
            return None;
        }
    }
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return Some("http");
    }
    if is_ipv4(host) || (host.starts_with('[') && is_ipv6_literal(host)) {
        return Some("http");
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    let labels: Vec<&str> = host.split('.').collect();
    if !labels.iter().all(|l| is_label(l)) {
        return None;
    }
    if labels.len() < 2 {
        // `intranet:8080` is a host; `intranet` alone is a search.
        return port.map(|_| "https");
    }
    let tld = labels[labels.len() - 1];
    let tld_ok = (tld.chars().count() >= 2
        && tld
            .chars()
            .all(|c| c.is_ascii_alphabetic() || !c.is_ascii()))
        || tld.to_ascii_lowercase().starts_with("xn--");
    tld_ok.then_some("https")
}

fn split_port(authority: &str) -> Option<(&str, Option<&str>)> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        let (host, rest) = authority.split_at(close + 1);
        return match rest.strip_prefix(':') {
            Some(port) => Some((host, Some(port))),
            None if rest.is_empty() => Some((host, None)),
            None => None,
        };
    }
    match authority.split_once(':') {
        Some((host, port)) if !host.is_empty() => Some((host, Some(port))),
        Some(_) => None,
        None if authority.is_empty() => None,
        None => Some((authority, None)),
    }
}

fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.chars().count() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.chars().all(|c| {
            c.is_ascii_alphanumeric() || c == '-' || (!c.is_ascii() && c.is_alphanumeric())
        })
}

fn is_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.len() <= 3
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n <= 255)
        })
}

fn is_ipv6_literal(host: &str) -> bool {
    host.len() > 2
        && host.ends_with(']')
        && host[1..host.len() - 1]
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        && host.contains(':')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings;

    fn go(text: &str) -> Interpretation {
        interpret(text, &ENGINES[0])
    }

    fn nav(url: &str) -> Interpretation {
        Interpretation::Navigate(url.to_owned())
    }

    fn is_search(text: &str) -> bool {
        matches!(go(text), Interpretation::Search { .. })
    }

    #[test]
    fn hosts_become_https_and_loopback_http() {
        assert_eq!(go("example.com"), nav("https://example.com"));
        assert_eq!(
            go("Example.COM/a b"),
            Interpretation::Search {
                query: "Example.COM/a b".into(),
                url: "https://duckduckgo.com/?q=Example.COM%2Fa+b".into(),
            }
        );
        assert_eq!(
            go("example.com/path?q=1#x"),
            nav("https://example.com/path?q=1#x")
        );
        assert_eq!(go("example.com:8443"), nav("https://example.com:8443"));
        assert_eq!(go("intranet:8080/x"), nav("https://intranet:8080/x"));
        assert_eq!(go("localhost:3000"), nav("http://localhost:3000"));
        assert_eq!(go("app.localhost"), nav("http://app.localhost"));
        assert_eq!(go("127.0.0.1"), nav("http://127.0.0.1"));
        assert_eq!(go("[::1]:8080/"), nav("http://[::1]:8080/"));
        assert_eq!(go("bücher.de"), nav("https://bücher.de"));
        assert_eq!(go("xn--bcher-kva.de"), nav("https://xn--bcher-kva.de"));
        assert_eq!(go("example.com."), nav("https://example.com."));
    }

    #[test]
    fn schemes_are_navigated_as_typed_except_script_and_data() {
        assert_eq!(go("https://a.test/x"), nav("https://a.test/x"));
        assert_eq!(go("HTTP://A.TEST"), nav("HTTP://A.TEST"));
        assert_eq!(go("file:///etc/hosts"), nav("file:///etc/hosts"));
        assert_eq!(go("mailto:a@b.test"), nav("mailto:a@b.test"));
        assert!(matches!(
            go("javascript:alert(1)"),
            Interpretation::Refused(_)
        ));
        assert!(matches!(
            go(" JavaScript:alert(1)"),
            Interpretation::Refused(_)
        ));
        assert!(matches!(
            go("java\nscript:alert(1)"),
            Interpretation::Refused(_)
        ));
        assert!(matches!(
            go("data:text/html,hi"),
            Interpretation::Refused(_)
        ));
    }

    #[test]
    fn ambiguous_text_is_searched() {
        for text in [
            "rust borrow checker",
            "intranet",
            "1.5",
            "a@b.test",
            "what is rust: a language",
            "example.c",
            "example.123",
            "-bad-.com",
            "host:99999",
            "host:12a",
            ":80",
        ] {
            assert!(is_search(text), "{text}: {:?}", go(text));
        }
        assert_eq!(
            go("?example.com"),
            Interpretation::Search {
                query: "example.com".into(),
                url: "https://duckduckgo.com/?q=example.com".into(),
            }
        );
        assert_eq!(go("?   "), Interpretation::Nothing);
        assert_eq!(go(" \t\n "), Interpretation::Nothing);
    }

    #[test]
    fn internal_pages_and_paths() {
        assert_eq!(
            go("rustic://settings/privacy/"),
            Interpretation::Internal(InternalPage::Settings, "privacy".into())
        );
        assert_eq!(
            go("Rustic:History"),
            Interpretation::Internal(InternalPage::History, String::new())
        );
        assert!(matches!(go("rustic://nope"), Interpretation::Refused(_)));
        for page in InternalPage::ALL {
            assert_eq!(
                go(&page.url()),
                Interpretation::Internal(page, String::new())
            );
        }
        for path in [
            "/home/a/x.html",
            "~/x.html",
            "C:\\Users\\x.html",
            "c:/x.html",
            "\\\\server\\share",
        ] {
            assert_eq!(go(path), Interpretation::LocalPath(path.into()), "{path}");
        }
        assert_eq!(
            go("//a.test"),
            Interpretation::Search {
                query: "//a.test".into(),
                url: "https://duckduckgo.com/?q=%2F%2Fa.test".into(),
            }
        );
    }

    #[test]
    fn pasted_line_breaks_are_removed() {
        assert_eq!(
            go("https://a.test/\nlong\r\npath"),
            nav("https://a.test/longpath")
        );
    }

    #[test]
    fn queries_are_form_encoded() {
        let url = engine("brave").url("a+b & ü/?");
        assert_eq!(
            url,
            "https://search.brave.com/search?q=a%2Bb+%26+%C3%BC%2F%3F"
        );
        assert_eq!(engine("unknown").key, "duckduckgo");
    }

    #[test]
    fn engines_match_the_search_setting() {
        let def = settings::definition("search.engine").unwrap();
        let settings::Kind::Choice(choices) = def.kind else {
            panic!("search.engine is a choice");
        };
        let keys: Vec<&str> = ENGINES.iter().map(|e| e.key).collect();
        assert_eq!(keys, choices);
        for e in ENGINES {
            assert_eq!(e.template.matches("{q}").count(), 1, "{}", e.key);
            assert!(e.template.starts_with("https://"), "{}", e.key);
        }
    }

    #[test]
    fn long_input_is_handled_without_blowup() {
        let long = "a".repeat(100_000) + ".com";
        assert!(matches!(go(&long), Interpretation::Search { .. }));
        let dots = "a.".repeat(50_000) + "com";
        assert_eq!(
            go(&dots),
            Interpretation::Navigate(format!("https://{dots}"))
        );
    }
}
