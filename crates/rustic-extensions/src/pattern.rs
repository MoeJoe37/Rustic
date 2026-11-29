//! MV2 match patterns and content-script globs.
//!
//! A match pattern is `<all_urls>` or `scheme://host/path` where the scheme
//! is `*` (http and https), `http`, `https`, `ws`, `wss` or `file`; the host
//! is `*`, `*.` followed by a domain, or a domain; and the path is a glob in
//! which `*` matches any run of characters. Patterns are parsed once and
//! matched without recursion or backtracking blow-up (a greedy two-pointer
//! glob match, linear in the subject times the number of stars).

use std::fmt;

use rustic_url::Url;

/// Longest pattern accepted.
pub const MAX_PATTERN_LEN: usize = 2048;

/// Why a pattern is invalid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PatternError {
    /// Missing `://`.
    MissingSchemeSeparator,
    /// The scheme is not one patterns support.
    UnsupportedScheme,
    /// The host part is empty or has a misplaced `*`.
    InvalidHost,
    /// No path after the host.
    MissingPath,
    /// Longer than [`MAX_PATTERN_LEN`].
    TooLong,
}

impl fmt::Display for PatternError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::MissingSchemeSeparator => "match pattern has no '://'",
            Self::UnsupportedScheme => "match pattern scheme is not supported",
            Self::InvalidHost => "match pattern host is invalid",
            Self::MissingPath => "match pattern has no path",
            Self::TooLong => "match pattern is too long",
        })
    }
}

impl std::error::Error for PatternError {}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Schemes {
    /// `*`: http and https (and ws/wss for request hooks).
    Web,
    One(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum HostPattern {
    Any,
    /// `*.example.com` (also matches `example.com`).
    Suffix(String),
    Exact(String),
}

/// A parsed MV2 match pattern.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchPattern {
    source: String,
    kind: PatternKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum PatternKind {
    AllUrls,
    Parts {
        schemes: Schemes,
        host: HostPattern,
        path: Glob,
    },
}

impl MatchPattern {
    /// Parse `text`.
    pub fn parse(text: &str) -> Result<Self, PatternError> {
        if text.len() > MAX_PATTERN_LEN {
            return Err(PatternError::TooLong);
        }
        if text == "<all_urls>" {
            return Ok(Self {
                source: text.to_owned(),
                kind: PatternKind::AllUrls,
            });
        }
        let (scheme, rest) = text
            .split_once("://")
            .ok_or(PatternError::MissingSchemeSeparator)?;
        let schemes = match scheme {
            "*" => Schemes::Web,
            "http" | "https" | "ws" | "wss" | "file" => Schemes::One(scheme.to_owned()),
            _ => return Err(PatternError::UnsupportedScheme),
        };
        let slash = rest.find('/').ok_or(PatternError::MissingPath)?;
        let (host, path) = rest.split_at(slash);
        let host = if scheme == "file" {
            if !host.is_empty() {
                return Err(PatternError::InvalidHost);
            }
            HostPattern::Exact(String::new())
        } else if host == "*" {
            HostPattern::Any
        } else if let Some(domain) = host.strip_prefix("*.") {
            if domain.is_empty() || domain.contains('*') {
                return Err(PatternError::InvalidHost);
            }
            HostPattern::Suffix(domain.to_ascii_lowercase())
        } else {
            if host.is_empty() || host.contains('*') || host.contains(':') && !host.starts_with('[')
            {
                return Err(PatternError::InvalidHost);
            }
            HostPattern::Exact(host.to_ascii_lowercase())
        };
        Ok(Self {
            source: text.to_owned(),
            kind: PatternKind::Parts {
                schemes,
                host,
                path: Glob::new(path),
            },
        })
    }

    /// The pattern as written.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// Whether the pattern matches every URL of its schemes on every host.
    pub fn matches_all_hosts(&self) -> bool {
        matches!(
            &self.kind,
            PatternKind::AllUrls
                | PatternKind::Parts {
                    host: HostPattern::Any,
                    ..
                }
        )
    }

    /// Whether `url` matches.
    pub fn matches(&self, url: &Url) -> bool {
        let scheme = url.scheme();
        match &self.kind {
            PatternKind::AllUrls => {
                matches!(scheme, "http" | "https" | "ws" | "wss" | "file")
            }
            PatternKind::Parts {
                schemes,
                host,
                path,
            } => {
                let scheme_ok = match schemes {
                    Schemes::Web => matches!(scheme, "http" | "https" | "ws" | "wss"),
                    Schemes::One(one) => one == scheme,
                };
                if !scheme_ok {
                    return false;
                }
                let url_host = host_of(url);
                let host_ok = match host {
                    HostPattern::Any => true,
                    HostPattern::Exact(exact) => *exact == url_host,
                    HostPattern::Suffix(domain) => {
                        url_host == *domain
                            || url_host
                                .strip_suffix(domain.as_str())
                                .is_some_and(|prefix| prefix.ends_with('.'))
                    }
                };
                host_ok && path.matches(&path_and_query(url))
            }
        }
    }

    /// Whether every URL this pattern matches is also matched by `other`
    /// (used to decide whether an update widens host access).
    pub fn is_covered_by(&self, other: &MatchPattern) -> bool {
        match (&self.kind, &other.kind) {
            (_, PatternKind::AllUrls) => true,
            (PatternKind::AllUrls, _) => false,
            (
                PatternKind::Parts {
                    schemes: s1,
                    host: h1,
                    path: p1,
                },
                PatternKind::Parts {
                    schemes: s2,
                    host: h2,
                    path: p2,
                },
            ) => {
                let schemes = match (s1, s2) {
                    (_, Schemes::Web) => !matches!(s1, Schemes::One(s) if s == "file"),
                    (Schemes::One(a), Schemes::One(b)) => a == b,
                    (Schemes::Web, Schemes::One(_)) => false,
                };
                let hosts = match (h1, h2) {
                    (_, HostPattern::Any) => true,
                    (HostPattern::Any, _) => false,
                    (HostPattern::Exact(a), HostPattern::Exact(b)) => a == b,
                    (HostPattern::Exact(a), HostPattern::Suffix(d)) => {
                        a == d || a.ends_with(&format!(".{d}"))
                    }
                    (HostPattern::Suffix(a), HostPattern::Suffix(d)) => {
                        a == d || a.ends_with(&format!(".{d}"))
                    }
                    (HostPattern::Suffix(_), HostPattern::Exact(_)) => false,
                };
                let paths = p2.source == "/*" || p1.source == p2.source;
                schemes && hosts && paths
            }
        }
    }
}

impl fmt::Display for MatchPattern {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.source)
    }
}

/// The host of `url` as patterns compare it: the serialized host, lowercase,
/// empty for hostless URLs.
pub fn host_of(url: &Url) -> String {
    url.host().map(|host| host.serialize()).unwrap_or_default()
}

/// The serialized path and query of `url` (no fragment).
pub fn path_and_query(url: &Url) -> String {
    let mut out = url.pathname();
    if let Some(query) = url.query() {
        out.push('?');
        out.push_str(query);
    }
    out
}

/// A glob where `*` matches any run of characters and `?` one character
/// (`?` only in content-script globs; patterns treat it literally).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Glob {
    source: String,
    question_wildcard: bool,
}

impl Glob {
    /// A pattern-path glob (`*` only).
    pub fn new(source: &str) -> Self {
        Self {
            source: source.to_owned(),
            question_wildcard: false,
        }
    }

    /// A content-script `include_globs`/`exclude_globs` entry (`*` and `?`).
    pub fn content_script(source: &str) -> Self {
        Self {
            source: source.to_owned(),
            question_wildcard: true,
        }
    }

    /// Whether `subject` matches the whole glob.
    pub fn matches(&self, subject: &str) -> bool {
        let pattern: Vec<char> = self.source.chars().collect();
        let text: Vec<char> = subject.chars().collect();
        let (mut p, mut t) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while t < text.len() {
            if p < pattern.len()
                && (pattern[p] == text[t] || self.question_wildcard && pattern[p] == '?')
            {
                p += 1;
                t += 1;
            } else if p < pattern.len() && pattern[p] == '*' {
                star = Some((p, t));
                p += 1;
            } else if let Some((star_p, star_t)) = star {
                p = star_p + 1;
                t = star_t + 1;
                star = Some((star_p, star_t + 1));
            } else {
                return false;
            }
        }
        while p < pattern.len() && pattern[p] == '*' {
            p += 1;
        }
        p == pattern.len()
    }
}
