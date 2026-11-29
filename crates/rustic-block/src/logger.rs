//! The request logger (BLK-05): a bounded, local record of decisions for
//! the dashboard's logger and the popup's counts.
//!
//! URLs lose their credentials before they are kept; entries from private
//! profiles are kept only in memory and never exported.

use std::collections::VecDeque;

use rustic_devtools::json::Value;

use crate::filter::TypeMask;
use crate::network::type_names;

/// Most entries kept.
pub const MAX_ENTRIES: usize = 5000;
/// Longest URL kept (longer ones are cut, with an ellipsis).
pub const MAX_URL_CHARS: usize = 1024;

/// What happened to a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Allowed (no filter, or an exception).
    Allowed,
    /// Blocked.
    Blocked,
    /// Redirected to a resource or a cleaned URL.
    Redirected,
    /// A response header changed or the response was blocked by its head.
    Modified,
}

impl Outcome {
    fn name(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Blocked => "blocked",
            Self::Redirected => "redirected",
            Self::Modified => "modified",
        }
    }
}

/// One logged decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LogEntry {
    /// A sequence number.
    pub sequence: u64,
    /// The document's host.
    pub document_host: String,
    /// The request URL (credentials removed).
    pub url: String,
    /// The request type.
    pub kind: TypeMask,
    /// What happened.
    pub outcome: Outcome,
    /// The filter or rule that decided (or allowed).
    pub filter: Option<String>,
    /// From a private profile.
    pub private: bool,
}

/// Remove `user:password@` from a URL and bound its length.
pub fn redact_url(url: &str) -> String {
    let mut out = match url.find("://") {
        Some(scheme_end) => {
            let rest = &url[scheme_end + 3..];
            let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            match rest[..authority_end].rfind('@') {
                Some(at) => format!("{}{}", &url[..scheme_end + 3], &rest[at + 1..]),
                None => url.to_owned(),
            }
        }
        None => url.to_owned(),
    };
    if out.chars().count() > MAX_URL_CHARS {
        out = out.chars().take(MAX_URL_CHARS).collect();
        out.push('…');
    }
    out
}

/// The logger.
#[derive(Clone, Debug, Default)]
pub struct Logger {
    entries: VecDeque<LogEntry>,
    next: u64,
    enabled: bool,
    blocked_total: u64,
    allowed_total: u64,
}

impl Logger {
    /// Turn detailed logging on or off (counts are always kept).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.entries.clear();
        }
    }

    /// Whether detailed logging is on.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Record a decision.
    pub fn record(
        &mut self,
        document_host: &str,
        url: &str,
        kind: TypeMask,
        outcome: Outcome,
        filter: Option<&str>,
        private: bool,
    ) {
        match outcome {
            Outcome::Blocked | Outcome::Redirected => self.blocked_total += 1,
            Outcome::Allowed | Outcome::Modified => self.allowed_total += 1,
        }
        if !self.enabled {
            return;
        }
        if self.entries.len() == MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.next += 1;
        self.entries.push_back(LogEntry {
            sequence: self.next,
            document_host: document_host.to_owned(),
            url: redact_url(url),
            kind,
            outcome,
            filter: filter.map(|f| f.chars().take(512).collect()),
            private,
        });
    }

    /// The entries, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = &LogEntry> {
        self.entries.iter()
    }

    /// Requests blocked or redirected since start.
    pub fn blocked_total(&self) -> u64 {
        self.blocked_total
    }

    /// Requests allowed since start.
    pub fn allowed_total(&self) -> u64 {
        self.allowed_total
    }

    /// A private profile closed: its entries go.
    pub fn forget_private(&mut self) {
        self.entries.retain(|entry| !entry.private);
    }

    /// Clear the log.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The non-private entries as JSON lines, for saving a log.
    pub fn export(&self) -> String {
        let mut out = String::new();
        for entry in self.entries.iter().filter(|entry| !entry.private) {
            let value = Value::object([
                ("sequence", Value::Number(entry.sequence as f64)),
                ("document", Value::string(entry.document_host.as_str())),
                ("url", Value::string(entry.url.as_str())),
                ("type", Value::string(type_names(entry.kind).join("|"))),
                ("outcome", Value::string(entry.outcome.name())),
                (
                    "filter",
                    entry
                        .filter
                        .as_ref()
                        .map_or(Value::Null, |f| Value::string(f.as_str())),
                ),
            ]);
            out.push_str(&value.to_json());
            out.push('\n');
        }
        out
    }
}
