//! Filter lists as hostile data (BLK-06): authentication, bounded
//! preprocessing and parsing, transactional updates and last-known-good
//! rollback.
//!
//! A list update is accepted only after its bytes are authenticated (a
//! pinned SHA-256 digest or an Ed25519 signature by the list's pinned
//! key), it fits every budget, and it compiles; otherwise the previous
//! version stays active and the failure is reported. The engine then
//! publishes indexes built from the new set in one step.

use std::collections::BTreeMap;
use std::fmt;

use rustic_net::crypto;

use crate::filter::{Filter, FilterError, Pattern, parse_line};

/// Context string signed by list maintainers.
pub const SIGNATURE_CONTEXT: &[u8] = b"rustic-filter-list-v1\0";

/// Budgets for one list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListLimits {
    /// Most bytes (includes counted).
    pub max_bytes: usize,
    /// Most lines.
    pub max_lines: usize,
    /// Most regular-expression network filters.
    pub max_regex_filters: usize,
    /// Most procedural or HTML filters.
    pub max_procedural_filters: usize,
    /// Most `!#include` directives.
    pub max_includes: usize,
    /// Deepest `!#if` nesting.
    pub max_if_depth: usize,
}

impl Default for ListLimits {
    fn default() -> Self {
        Self {
            max_bytes: 16 * 1024 * 1024,
            max_lines: 500_000,
            max_regex_filters: 5_000,
            max_procedural_filters: 20_000,
            max_includes: 16,
            max_if_depth: 32,
        }
    }
}

/// How a list's bytes are authenticated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ListAuth {
    /// Exactly these bytes (a pinned release).
    Digest([u8; 32]),
    /// Signed by this Ed25519 key (over [`SIGNATURE_CONTEXT`] + bytes).
    Signed([u8; crypto::PUBLIC_KEY_LEN]),
    /// The user's own filters (typed in the dashboard).
    User,
}

/// Why a list update was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ListError {
    /// The digest or signature does not match.
    Unauthenticated,
    /// Not UTF-8.
    NotText,
    /// Over a budget (which).
    OverBudget(&'static str),
    /// A `!#if` block is not closed or closed twice.
    BadConditional(usize),
    /// No such list.
    Unknown,
    /// Nothing to roll back to.
    NoPrevious,
}

impl fmt::Display for ListError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthenticated => formatter.write_str("the list is not authenticated"),
            Self::NotText => formatter.write_str("the list is not UTF-8 text"),
            Self::OverBudget(what) => write!(formatter, "the list has too many {what}"),
            Self::BadConditional(line) => write!(formatter, "unbalanced !#if at line {line}"),
            Self::Unknown => formatter.write_str("no such list"),
            Self::NoPrevious => formatter.write_str("no previous version to restore"),
        }
    }
}

impl std::error::Error for ListError {}

/// A list's header metadata.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListMetadata {
    /// `! Title:`.
    pub title: Option<String>,
    /// `! Version:`.
    pub version: Option<String>,
    /// `! Expires:` in hours.
    pub expires_hours: Option<u32>,
    /// `! Homepage:`.
    pub homepage: Option<String>,
    /// `! License:` (shown as the list's notice).
    pub license: Option<String>,
}

/// A compiled list version.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledList {
    /// Header metadata.
    pub metadata: ListMetadata,
    /// The filters, in order.
    pub filters: Vec<Filter>,
    /// Lines that did not parse (line number, error), at most 1000 kept.
    pub errors: Vec<(usize, FilterError)>,
    /// How many lines did not parse.
    pub error_count: usize,
    /// SHA-256 of the authenticated bytes.
    pub digest: [u8; 32],
}

/// Preprocessor tokens that are true for Rustic Block.
pub const TRUE_TOKENS: &[&str] = &[
    "ext_ublock",
    "ext_rustic",
    "cap_html_filtering",
    "cap_user_stylesheet",
    "env_desktop",
];

fn evaluate_condition(condition: &str) -> bool {
    // `a || b && !c`: `||` binds loosest; no parentheses in practice.
    condition.split("||").any(|any| {
        any.split("&&").all(|term| {
            let term = term.trim();
            let (negated, token) = match term.strip_prefix('!') {
                Some(token) => (true, token.trim()),
                None => (false, term),
            };
            let value = match token {
                "true" => true,
                "false" => false,
                token => TRUE_TOKENS.contains(&token),
            };
            value != negated
        })
    })
}

fn metadata_line(metadata: &mut ListMetadata, line: &str) {
    let Some(rest) = line.strip_prefix('!') else {
        return;
    };
    let Some((key, value)) = rest.split_once(':') else {
        return;
    };
    let value: String = value.trim().chars().take(256).collect();
    match key.trim().to_ascii_lowercase().as_str() {
        "title" => metadata.title = Some(value),
        "version" => metadata.version = Some(value),
        "homepage" => metadata.homepage = Some(value),
        "license" => metadata.license = Some(value),
        "expires" => {
            let mut parts = value.split_whitespace();
            let count: Option<u32> = parts.next().and_then(|n| n.parse().ok());
            let unit = parts.next().unwrap_or("days");
            metadata.expires_hours = count.map(|count| {
                if unit.starts_with("hour") {
                    count
                } else {
                    count.saturating_mul(24)
                }
            });
        }
        _ => {}
    }
}

/// Compile authenticated list text. `include` resolves `!#include` paths
/// (relative to the list; the caller decides what may be fetched) and is
/// not consulted for included text.
pub fn compile(
    text: &str,
    limits: &ListLimits,
    include: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<CompiledList, ListError> {
    let mut list = CompiledList {
        metadata: ListMetadata::default(),
        filters: Vec::new(),
        errors: Vec::new(),
        error_count: 0,
        digest: crypto::sha256(text.as_bytes()),
    };
    let mut total_bytes = text.len();
    let mut includes = 0;
    let mut lines = 0;
    let mut regexes = 0;
    let mut procedural = 0;
    let mut sources: Vec<(String, bool)> = vec![(text.to_owned(), true)];
    let mut pending_includes: Vec<String> = Vec::new();
    while let Some((source, top)) = sources.pop() {
        let mut active: Vec<bool> = Vec::new();
        for (number, line) in source.lines().enumerate() {
            lines += 1;
            if lines > limits.max_lines {
                return Err(ListError::OverBudget("lines"));
            }
            let trimmed = line.trim();
            if let Some(condition) = trimmed.strip_prefix("!#if ") {
                if active.len() >= limits.max_if_depth {
                    return Err(ListError::OverBudget("nested conditions"));
                }
                active.push(evaluate_condition(condition));
                continue;
            }
            if trimmed == "!#else" {
                let last = active
                    .last_mut()
                    .ok_or(ListError::BadConditional(number + 1))?;
                *last = !*last;
                continue;
            }
            if trimmed == "!#endif" {
                active.pop().ok_or(ListError::BadConditional(number + 1))?;
                continue;
            }
            if active.iter().any(|on| !on) {
                continue;
            }
            if let Some(path) = trimmed.strip_prefix("!#include ") {
                if top {
                    includes += 1;
                    if includes > limits.max_includes {
                        return Err(ListError::OverBudget("includes"));
                    }
                    pending_includes.push(path.trim().to_owned());
                }
                continue;
            }
            if top && number < 64 {
                metadata_line(&mut list.metadata, trimmed);
            }
            match parse_line(line) {
                Ok(None) => {}
                Ok(Some(filter)) => {
                    match &filter {
                        Filter::Network(network)
                            if matches!(network.pattern, Pattern::Regex(_)) =>
                        {
                            regexes += 1;
                            if regexes > limits.max_regex_filters {
                                return Err(ListError::OverBudget("regular expressions"));
                            }
                        }
                        Filter::Cosmetic(cosmetic) if cosmetic.procedural => procedural += 1,
                        Filter::Html(_) => procedural += 1,
                        _ => {}
                    }
                    if procedural > limits.max_procedural_filters {
                        return Err(ListError::OverBudget("procedural filters"));
                    }
                    list.filters.push(filter);
                }
                Err(error) => {
                    list.error_count += 1;
                    if list.errors.len() < 1000 {
                        list.errors.push((number + 1, error));
                    }
                }
            }
        }
        if !active.is_empty() {
            return Err(ListError::BadConditional(source.lines().count()));
        }
        if top {
            for path in pending_includes.drain(..).rev() {
                // Only plain relative paths: no scheme, no parent steps.
                if path.contains("://") || path.contains("..") || path.starts_with('/') {
                    continue;
                }
                if let Some(text) = include(&path) {
                    total_bytes += text.len();
                    if total_bytes > limits.max_bytes {
                        return Err(ListError::OverBudget("bytes"));
                    }
                    sources.push((text, false));
                }
            }
        }
    }
    if total_bytes > limits.max_bytes {
        return Err(ListError::OverBudget("bytes"));
    }
    Ok(list)
}

/// Whether `bytes` are authentic for `auth`.
pub fn authenticate(auth: &ListAuth, bytes: &[u8], signature: Option<&[u8]>) -> bool {
    match auth {
        ListAuth::User => true,
        ListAuth::Digest(digest) => crypto::sha256(bytes) == *digest,
        ListAuth::Signed(key) => signature.is_some_and(|signature| {
            let mut message = SIGNATURE_CONTEXT.to_vec();
            message.extend_from_slice(bytes);
            crypto::ed25519_verify(key, &message, signature)
        }),
    }
}

/// Sign list bytes (for maintainers' tools and tests).
pub fn sign(key: &crypto::SigningKey, bytes: &[u8]) -> [u8; crypto::SIGNATURE_LEN] {
    let mut message = SIGNATURE_CONTEXT.to_vec();
    message.extend_from_slice(bytes);
    key.sign(&message)
}

/// One subscribed list.
#[derive(Clone, Debug)]
pub struct Subscription {
    /// Display name.
    pub name: String,
    /// Where updates come from (fetched by the browser, not by lists).
    pub url: String,
    /// How updates are authenticated.
    pub auth: ListAuth,
    /// Whether it is applied.
    pub enabled: bool,
    /// The active version.
    pub current: Option<CompiledList>,
    /// The version before it.
    pub previous: Option<CompiledList>,
    /// When it was last updated (seconds since the epoch).
    pub updated_at: Option<u64>,
    /// The last update failure, shown in the dashboard.
    pub last_error: Option<ListError>,
}

/// What an accepted update changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateReport {
    /// Filters in the new version.
    pub filters: usize,
    /// Lines that did not parse.
    pub errors: usize,
    /// Whether the bytes were the same as the active version.
    pub unchanged: bool,
}

/// Every subscribed list.
#[derive(Clone, Debug, Default)]
pub struct ListManager {
    lists: BTreeMap<String, Subscription>,
    limits: ListLimits,
}

impl ListManager {
    /// A manager with `limits` per list.
    pub fn new(limits: ListLimits) -> Self {
        Self {
            lists: BTreeMap::new(),
            limits,
        }
    }

    /// Subscribe to a list (no version until its first update).
    pub fn subscribe(&mut self, id: &str, name: &str, url: &str, auth: ListAuth) {
        self.lists.insert(
            id.to_owned(),
            Subscription {
                name: name.to_owned(),
                url: url.to_owned(),
                auth,
                enabled: true,
                current: None,
                previous: None,
                updated_at: None,
                last_error: None,
            },
        );
    }

    /// Remove a list.
    pub fn unsubscribe(&mut self, id: &str) -> bool {
        self.lists.remove(id).is_some()
    }

    /// Enable or disable a list.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), ListError> {
        self.lists.get_mut(id).ok_or(ListError::Unknown)?.enabled = enabled;
        Ok(())
    }

    /// One list.
    pub fn get(&self, id: &str) -> Option<&Subscription> {
        self.lists.get(id)
    }

    /// Every list.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Subscription)> {
        self.lists.iter().map(|(id, list)| (id.as_str(), list))
    }

    /// Offer new bytes for a list: authenticated, compiled within budget,
    /// then made current with the old version kept for rollback. On any
    /// failure the active version is unchanged.
    pub fn update(
        &mut self,
        id: &str,
        bytes: &[u8],
        signature: Option<&[u8]>,
        now: u64,
        include: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Result<UpdateReport, ListError> {
        let limits = self.limits;
        let list = self.lists.get_mut(id).ok_or(ListError::Unknown)?;
        let result = (|| {
            if bytes.len() > limits.max_bytes {
                return Err(ListError::OverBudget("bytes"));
            }
            if !authenticate(&list.auth, bytes, signature) {
                return Err(ListError::Unauthenticated);
            }
            let text = std::str::from_utf8(bytes).map_err(|_| ListError::NotText)?;
            compile(text, &limits, include)
        })();
        match result {
            Ok(compiled) => {
                let unchanged = list
                    .current
                    .as_ref()
                    .is_some_and(|current| current.digest == compiled.digest);
                let report = UpdateReport {
                    filters: compiled.filters.len(),
                    errors: compiled.error_count,
                    unchanged,
                };
                if !unchanged {
                    list.previous = list.current.replace(compiled);
                }
                list.updated_at = Some(now);
                list.last_error = None;
                Ok(report)
            }
            Err(error) => {
                list.last_error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// Restore a list's previous version.
    pub fn rollback(&mut self, id: &str) -> Result<(), ListError> {
        let list = self.lists.get_mut(id).ok_or(ListError::Unknown)?;
        let previous = list.previous.take().ok_or(ListError::NoPrevious)?;
        list.previous = list.current.replace(previous);
        Ok(())
    }

    /// The lists due for an update at `now` (never updated, or expired;
    /// four days without an `Expires` header).
    pub fn due(&self, now: u64) -> Vec<&str> {
        self.lists
            .iter()
            .filter(|(_, list)| list.enabled)
            .filter(|(_, list)| match (list.updated_at, &list.current) {
                (Some(at), Some(current)) => {
                    let hours = u64::from(
                        current
                            .metadata
                            .expires_hours
                            .unwrap_or(96)
                            .clamp(1, 24 * 30),
                    );
                    now.saturating_sub(at) >= hours * 3600
                }
                _ => true,
            })
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// The filters of every enabled list, in list order.
    pub fn active_filters(&self) -> Vec<Filter> {
        self.lists
            .values()
            .filter(|list| list.enabled)
            .filter_map(|list| list.current.as_ref())
            .flat_map(|list| list.filters.iter().cloned())
            .collect()
    }
}
