//! A private HTTP cache (RFC 9111) for one profile, partitioned like
//! Chromium's: entries are keyed by the network partition key (the
//! top-level site) as well as the URL, so one site cannot probe what
//! another loaded (Fetch §2.8 "HTTP cache partitions").
//!
//! It stores complete `GET` responses whose status is heuristically
//! cacheable (200, 203, 204, 300, 301, 308, 404, 405, 410, 414, 501) or
//! carries explicit freshness (`max-age`, `Expires` or `public`), within
//! `max_entry_bytes` (with or without `Content-Length`); `no-store`,
//! `Vary: *`, `Set-Cookie` and requests with `Authorization` are not
//! stored. Freshness is `max-age`, else `Expires` − `Date` (falling back
//! to receipt time when `Date` is absent), else 10% of `Date` −
//! `Last-Modified` (heuristic, capped at a day); `no-cache` always
//! revalidates. Stale entries with an `ETag` or `Last-Modified` are
//! revalidated with `If-None-Match` / `If-Modified-Since`; a 304 updates
//! the stored headers (§4.3.4). A non-error response to an unsafe request
//! invalidates the target URL and any same-origin `Location` or
//! `Content-Location` URL in every partition (§4.4). Ages are in whole
//! seconds of the fetcher's clock.

use std::collections::HashMap;

use rustic_url::Url;

use crate::Headers;
use crate::response::ResponseHead;

/// Bounds of one cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheLimits {
    /// Most entries.
    pub max_entries: usize,
    /// Most body bytes of all entries together.
    pub max_total_bytes: usize,
    /// Largest body stored.
    pub max_entry_bytes: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_entries: 512,
            max_total_bytes: 32 * 1024 * 1024,
            max_entry_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Heuristic freshness never exceeds a day (RFC 9111 §4.2.2 suggests a
/// bound; Chromium and Firefox use 10% of the age since modification).
const MAX_HEURISTIC_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Key {
    partition: String,
    url: String,
}

#[derive(Clone, Debug)]
struct Entry {
    head: ResponseHead,
    body: Vec<u8>,
    /// Combined, normalized request header values named by `Vary`, lowercase names.
    vary: Vec<(String, Option<Vec<u8>>)>,
    /// When the response arrived (fetcher clock).
    stored_at: i64,
    last_used: u64,
}

impl Entry {
    fn vary_matches(&self, request: &Headers) -> bool {
        self.vary
            .iter()
            .all(|(name, value)| normalized_header_value(request, name) == *value)
    }
}

/// What a lookup found.
#[derive(Debug)]
pub(crate) enum Lookup {
    /// Nothing usable.
    Miss,
    /// A fresh response to deliver as is.
    Fresh(ResponseHead, Vec<u8>),
    /// A stale response: send these conditional headers, and on 304 use it.
    Revalidate(Vec<(&'static str, Vec<u8>)>),
    /// Request carried `Cache-Control: only-if-cached` with no usable entry.
    GatewayTimeout,
}

/// Split a `Cache-Control` header value on commas outside quoted strings.
fn split_directives(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, character) in text.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_quotes = false;
            }
        } else if character == '"' {
            in_quotes = true;
        } else if character == ',' {
            parts.push(&text[start..index]);
            start = index + 1;
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Remove surrounding quotes and backslash escapes from a directive argument.
fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        let mut out = String::with_capacity(inner.len());
        let mut escaped = false;
        for character in inner.chars() {
            if escaped {
                out.push(character);
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else {
                out.push(character);
            }
        }
        if escaped {
            out.push('\\');
        }
        out
    } else {
        trimmed.to_owned()
    }
}

/// Cache-Control directives of a header section (lowercase names).
struct Directives(Vec<(String, Option<String>)>);

impl Directives {
    fn of(headers: &Headers) -> Self {
        let mut list = Vec::new();
        for value in headers.get_all("cache-control") {
            let text = String::from_utf8_lossy(value);
            for part in split_directives(&text) {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let (name, argument) = match part.split_once('=') {
                    Some((name, argument)) => (name.trim(), Some(unquote(argument))),
                    None => (part, None),
                };
                if !name.is_empty() {
                    list.push((name.to_ascii_lowercase(), argument));
                }
            }
        }
        Self(list)
    }

    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(directive, _)| directive == name)
    }

    fn seconds(&self, name: &str) -> Option<i64> {
        self.0
            .iter()
            .find(|(directive, _)| directive == name)
            .and_then(|(_, argument)| argument.as_deref()?.parse::<u64>().ok())
            .map(|seconds| i64::try_from(seconds).unwrap_or(i64::MAX))
    }

    /// `None` if `max-stale` is absent or invalid, `Some(None)` if bare
    /// `max-stale` (any staleness), or `Some(Some(seconds))`.
    fn max_stale(&self) -> Option<Option<i64>> {
        let (_, argument) = self
            .0
            .iter()
            .find(|(directive, _)| directive == "max-stale")?;
        match argument.as_deref() {
            None => Some(None),
            Some(text) => text
                .parse::<u64>()
                .ok()
                .map(|seconds| Some(i64::try_from(seconds).unwrap_or(i64::MAX))),
        }
    }
}

fn header_text(headers: &Headers, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value).trim().to_owned())
}

/// Collect every `Vary` field name across all `Vary` headers (lowercase,
/// deduplicated). Returns `None` if any `Vary` header contains `*`.
fn vary_names(headers: &Headers) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for value in headers.get_all("vary") {
        for part in String::from_utf8_lossy(value).split(',') {
            let name = part.trim().to_ascii_lowercase();
            if name == "*" {
                return None;
            }
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Some(names)
}

/// Combine all values of `name` and normalize runs of ASCII OWS (SP/HTAB)
/// to a single space (RFC 9111 §4.1).
fn normalized_header_value(headers: &Headers, name: &str) -> Option<Vec<u8>> {
    let combined = headers.combined(name)?;
    let mut normalized = Vec::with_capacity(combined.len());
    let mut in_ows = false;
    for &byte in &combined {
        if matches!(byte, b' ' | b'\t') {
            if !normalized.is_empty() {
                in_ows = true;
            }
        } else {
            if in_ows {
                normalized.push(b' ');
                in_ows = false;
            }
            normalized.push(byte);
        }
    }
    Some(normalized)
}

fn date(headers: &Headers, name: &str) -> Option<i64> {
    crate::cookie::parse_cookie_date(&header_text(headers, name)?)
}

fn is_heuristically_cacheable_status(status: u16) -> bool {
    matches!(
        status,
        200 | 203 | 204 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501
    )
}

/// RFC 9111 §4.2.1: the freshness lifetime in seconds.
fn freshness_lifetime(head: &ResponseHead, stored_at: i64) -> i64 {
    let headers = head.headers();
    let directives = Directives::of(headers);
    if let Some(max_age) = directives.seconds("max-age") {
        return max_age;
    }
    let response_date = date(headers, "date").unwrap_or(stored_at);
    if headers.contains("expires") {
        // An invalid `Expires` means already expired (RFC 9111 §5.3).
        return match date(headers, "expires") {
            Some(expires) => expires.saturating_sub(response_date).max(0),
            None => 0,
        };
    }
    let heuristic = is_heuristically_cacheable_status(head.status()) || directives.has("public");
    match (heuristic, date(headers, "last-modified")) {
        (true, Some(modified)) if response_date > modified => {
            ((response_date - modified) / 10).min(MAX_HEURISTIC_SECONDS)
        }
        _ => 0,
    }
}

/// An HTTP cache for one profile.
#[derive(Debug)]
pub struct HttpCache {
    entries: HashMap<Key, Vec<Entry>>,
    limits: CacheLimits,
    count: usize,
    bytes: usize,
    tick: u64,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::new(CacheLimits::default())
    }
}

impl HttpCache {
    /// An empty cache.
    pub fn new(limits: CacheLimits) -> Self {
        Self {
            entries: HashMap::new(),
            limits,
            count: 0,
            bytes: 0,
            tick: 0,
        }
    }

    /// Number of stored responses.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Body bytes stored.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Remove everything (`Clear-Site-Data: "cache"` for all sites).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.count = 0;
        self.bytes = 0;
    }

    fn key(partition: &str, url: &Url) -> Key {
        Key {
            partition: partition.to_owned(),
            url: url.serialize_without_fragment(),
        }
    }

    /// Whether a response to this request may be stored, judged from the
    /// response head, returning the maximum body bytes to buffer.
    pub(crate) fn may_store(&self, request: &Headers, head: &ResponseHead) -> Option<usize> {
        let status = head.status();
        if status < 200 || status == 206 || status == 304 {
            return None;
        }
        let response = Directives::of(head.headers());
        let asked = Directives::of(request);
        let has_explicit_freshness = response.seconds("max-age").is_some()
            || head.headers().contains("expires")
            || response.has("public");
        if !(is_heuristically_cacheable_status(status) || has_explicit_freshness)
            || response.has("no-store")
            || asked.has("no-store")
            || request.contains("authorization")
            || head.headers().contains("set-cookie")
            || vary_names(head.headers()).is_none()
        {
            return None;
        }
        if let Some(raw_length) = header_text(head.headers(), "content-length") {
            let length: usize = raw_length.parse().ok()?;
            return (length <= self.limits.max_entry_bytes).then_some(length);
        }
        Some(self.limits.max_entry_bytes)
    }

    /// Store a complete response received at `now`.
    pub(crate) fn store(
        &mut self,
        partition: &str,
        url: &Url,
        request: &Headers,
        head: ResponseHead,
        body: Vec<u8>,
        now: i64,
    ) {
        if body.len() > self.limits.max_entry_bytes || self.limits.max_entries == 0 {
            return;
        }
        let Some(names) = vary_names(head.headers()) else {
            return;
        };
        let vary: Vec<(String, Option<Vec<u8>>)> = names
            .into_iter()
            .map(|name| {
                let value = normalized_header_value(request, &name);
                (name, value)
            })
            .collect();
        let key = Self::key(partition, url);
        if let Some(bucket) = self.entries.get_mut(&key) {
            if let Some(existing) = bucket.iter().position(|entry| entry.vary == vary) {
                let removed = bucket.remove(existing);
                self.bytes -= removed.body.len();
                self.count -= 1;
            }
            if bucket.is_empty() {
                self.entries.remove(&key);
            }
        }
        while self.count > 0
            && (self.count >= self.limits.max_entries
                || self.bytes + body.len() > self.limits.max_total_bytes)
        {
            let oldest = self
                .entries
                .iter()
                .flat_map(|(entry_key, bucket)| {
                    bucket
                        .iter()
                        .enumerate()
                        .map(move |(index, entry)| (entry.last_used, entry_key, index))
                })
                .min_by_key(|(last_used, _, _)| *last_used)
                .map(|(_, entry_key, index)| (entry_key.clone(), index))
                .expect("non-empty");
            self.remove_at(&oldest.0, oldest.1);
        }
        if self.bytes + body.len() > self.limits.max_total_bytes {
            return;
        }
        self.tick += 1;
        self.count += 1;
        self.bytes += body.len();
        self.entries.entry(key).or_default().push(Entry {
            head,
            body,
            vary,
            stored_at: now,
            last_used: self.tick,
        });
    }

    fn remove_key(&mut self, key: &Key) {
        if let Some(bucket) = self.entries.remove(key) {
            for entry in bucket {
                self.bytes -= entry.body.len();
                self.count -= 1;
            }
        }
    }

    fn remove_at(&mut self, key: &Key, index: usize) {
        if let Some(bucket) = self.entries.get_mut(key) {
            let removed = bucket.remove(index);
            self.bytes -= removed.body.len();
            self.count -= 1;
            if bucket.is_empty() {
                self.entries.remove(key);
            }
        }
    }

    /// Look up a `GET` for `url` in `partition` with `request` headers.
    pub(crate) fn lookup(
        &mut self,
        partition: &str,
        url: &Url,
        request: &Headers,
        now: i64,
    ) -> Lookup {
        let asked = Directives::of(request);
        let only_if_cached = asked.has("only-if-cached");
        if asked.has("no-store") {
            return if only_if_cached {
                Lookup::GatewayTimeout
            } else {
                Lookup::Miss
            };
        }
        let key = Self::key(partition, url);
        let Some(bucket) = self.entries.get_mut(&key) else {
            return if only_if_cached {
                Lookup::GatewayTimeout
            } else {
                Lookup::Miss
            };
        };
        // §4.1: select the most recent variant whose `Vary` headers match.
        let Some(index) = bucket.iter().rposition(|entry| entry.vary_matches(request)) else {
            return if only_if_cached {
                Lookup::GatewayTimeout
            } else {
                Lookup::Miss
            };
        };
        self.tick += 1;
        let entry = &mut bucket[index];
        entry.last_used = self.tick;
        let headers = entry.head.headers();
        let directives = Directives::of(headers);
        let age_header = header_text(headers, "age")
            .and_then(|age| age.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        let age = now
            .saturating_sub(entry.stored_at)
            .max(0)
            .saturating_add(age_header);
        // RFC 9111 §5.4: `Pragma: no-cache` applies only when request
        // `Cache-Control` is absent.
        let pragma = !request.contains("cache-control")
            && request.get_all("pragma").any(|value| {
                String::from_utf8_lossy(value)
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("no-cache"))
            });
        let lifetime = freshness_lifetime(&entry.head, entry.stored_at);
        let within_lifetime = age < lifetime;
        let stale_ok = !within_lifetime
            && !directives.has("must-revalidate")
            && match asked.max_stale() {
                Some(None) => true,
                Some(Some(max_stale)) => age.saturating_sub(lifetime) < max_stale,
                None => false,
            };
        let fresh = (within_lifetime || stale_ok)
            && !directives.has("no-cache")
            && !asked.has("no-cache")
            && !pragma
            && asked.seconds("max-age").is_none_or(|max| age < max)
            && asked
                .seconds("min-fresh")
                .is_none_or(|min_fresh| age.saturating_add(min_fresh) < lifetime);
        if fresh {
            return Lookup::Fresh(entry.head.clone(), entry.body.clone());
        }
        if only_if_cached {
            return Lookup::GatewayTimeout;
        }
        let mut conditional = Vec::new();
        if let Some(etag) = headers.get("etag") {
            conditional.push(("If-None-Match", etag.to_vec()));
        }
        if let Some(modified) = headers.get("last-modified") {
            conditional.push(("If-Modified-Since", modified.to_vec()));
        }
        if conditional.is_empty() {
            self.remove_at(&key, index);
            return Lookup::Miss;
        }
        Lookup::Revalidate(conditional)
    }

    /// §4.3.4: freshen the stored response with a 304's headers (all but
    /// the framing fields) and return it.
    pub(crate) fn freshen(
        &mut self,
        partition: &str,
        url: &Url,
        request: &Headers,
        not_modified: &ResponseHead,
        now: i64,
    ) -> Option<(ResponseHead, Vec<u8>)> {
        let key = Self::key(partition, url);
        let bucket = self.entries.get_mut(&key)?;
        let index = bucket
            .iter()
            .rposition(|entry| entry.vary_matches(request))?;
        let entry = &mut bucket[index];
        let mut headers = Headers::new();
        let replaced: Vec<&str> = not_modified
            .headers()
            .iter()
            .map(|(name, _)| name)
            .filter(|name| {
                !matches!(
                    name.to_ascii_lowercase().as_str(),
                    "content-length" | "content-encoding" | "transfer-encoding" | "content-range"
                )
            })
            .collect();
        for (name, value) in entry.head.headers().iter() {
            if !replaced
                .iter()
                .any(|other| other.eq_ignore_ascii_case(name))
            {
                headers.append(name, value).ok()?;
            }
        }
        for (name, value) in not_modified.headers().iter() {
            if replaced
                .iter()
                .any(|other| other.eq_ignore_ascii_case(name))
            {
                headers.append(name, value).ok()?;
            }
        }
        entry.head = entry.head.with_headers(headers);
        entry.stored_at = now;
        let result = (entry.head.clone(), entry.body.clone());
        match vary_names(entry.head.headers()) {
            Some(names) => {
                entry.vary = names
                    .into_iter()
                    .map(|name| {
                        let value = normalized_header_value(request, &name);
                        (name, value)
                    })
                    .collect();
            }
            None => {
                self.remove_at(&key, index);
            }
        }
        Some(result)
    }

    /// §4.4: a non-error response to an unsafe method invalidates the URL
    /// in every partition.
    pub(crate) fn invalidate(&mut self, url: &Url) {
        let target = url.serialize_without_fragment();
        let keys: Vec<Key> = self
            .entries
            .keys()
            .filter(|key| key.url == target)
            .cloned()
            .collect();
        for key in keys {
            self.remove_key(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_cache_control_directives_do_not_split_inside_quotes() {
        let mut headers = Headers::new();
        headers
            .append(
                "Cache-Control",
                br#"ext="a, no-store, max-age=1", max-age=60, no-cache="foo, bar""#,
            )
            .unwrap();
        let directives = Directives::of(&headers);
        assert!(!directives.has("no-store"));
        assert_eq!(directives.seconds("max-age"), Some(60));
        assert!(directives.has("no-cache"));
        assert!(directives.has("ext"));
    }

    #[test]
    fn vary_reads_all_headers_and_normalizes_whitespace() {
        let mut response_headers = Headers::new();
        response_headers.append("Vary", b"Accept-Language").unwrap();
        response_headers
            .append("Vary", b"X-Custom, Accept")
            .unwrap();
        assert_eq!(
            vary_names(&response_headers),
            Some(vec![
                "accept-language".to_owned(),
                "x-custom".to_owned(),
                "accept".to_owned()
            ])
        );
        response_headers.append("Vary", b"*").unwrap();
        assert_eq!(vary_names(&response_headers), None);

        let mut req_a = Headers::new();
        req_a.append("X-Multi", b"one").unwrap();
        req_a.append("X-Multi", b"two   three").unwrap();
        let mut req_b = Headers::new();
        req_b.append("X-Multi", b"one,\ttwo\tthree").unwrap();
        assert_eq!(
            normalized_header_value(&req_a, "x-multi"),
            normalized_header_value(&req_b, "x-multi")
        );
    }
}
