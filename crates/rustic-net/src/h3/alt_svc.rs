//! HTTP/3 discovery through `Alt-Svc` (RFC 7838, RFC 9114 §3.1.1).
//!
//! A response over `https` may advertise `h3` on a UDP port of the same
//! host. Rustic remembers that per origin and connection partition, for
//! the advertised `ma` (capped), and tries HTTP/3 for later requests.
//! Alternatives naming another host are ignored: the network policy
//! granted the address of this origin's host only, and QUIC still
//! verifies the certificate for the origin's name. A failed attempt marks
//! the alternative broken for a while (doubling per failure, RFC 7838
//! §2.4) and the request falls back to TCP.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::Headers;

/// The default freshness of an alternative (RFC 7838 §3.1).
const DEFAULT_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Advertised lifetimes are capped here.
const MAX_AGE_CAP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long an alternative stays broken after its first failure.
const BROKEN_FOR: Duration = Duration::from_secs(5 * 60);
/// The longest broken period.
const BROKEN_CAP: Duration = Duration::from_secs(48 * 60 * 60);
/// Origins remembered at most (entries past this evict the soonest to
/// expire).
const MAX_ENTRIES: usize = 1024;

/// One advertised alternative this client can use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Advertised {
    pub(crate) port: u16,
    pub(crate) max_age: Duration,
}

/// What one response's `Alt-Svc` fields say.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AltSvc {
    /// `clear`: forget every alternative for the origin.
    Clear,
    /// The usable `h3` alternatives, in preference order (possibly none).
    Alternatives(Vec<Advertised>),
}

fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// A parser over one field value.
struct Cursor<'a> {
    input: &'a [u8],
    position: usize,
}

impl Cursor<'_> {
    fn skip_whitespace(&mut self) {
        while matches!(self.input.get(self.position), Some(b' ' | b'\t')) {
            self.position += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.skip_whitespace();
        if self.input.get(self.position) == Some(&byte) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn token(&mut self) -> Option<&[u8]> {
        self.skip_whitespace();
        let start = self.position;
        while self
            .input
            .get(self.position)
            .is_some_and(|&byte| is_tchar(byte))
        {
            self.position += 1;
        }
        (self.position > start).then(|| &self.input[start..self.position])
    }

    fn quoted(&mut self) -> Option<Vec<u8>> {
        self.skip_whitespace();
        if self.input.get(self.position) != Some(&b'"') {
            return None;
        }
        self.position += 1;
        let mut output = Vec::new();
        loop {
            let byte = *self.input.get(self.position)?;
            self.position += 1;
            match byte {
                b'"' => return Some(output),
                b'\\' => {
                    output.push(*self.input.get(self.position)?);
                    self.position += 1;
                }
                _ => output.push(byte),
            }
        }
    }

    fn value(&mut self) -> Option<Vec<u8>> {
        self.quoted().or_else(|| self.token().map(<[u8]>::to_vec))
    }

    /// Skip to just after the next top-level comma (error recovery).
    fn skip_element(&mut self) {
        while let Some(&byte) = self.input.get(self.position) {
            if byte == b'"' {
                if self.quoted().is_none() {
                    self.position = self.input.len();
                }
                continue;
            }
            self.position += 1;
            if byte == b',' {
                return;
            }
        }
    }
}

/// Percent-decode a protocol-id (RFC 7838 §3).
fn protocol_id(raw: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'%' {
            let hex = std::str::from_utf8(raw.get(index + 1..index + 3)?).ok()?;
            output.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            output.push(raw[index]);
            index += 1;
        }
    }
    Some(output)
}

/// Parse every `Alt-Svc` field of a response for an origin whose host is
/// `host` (serialized, lower case). `None` when there is no field.
pub(crate) fn parse(headers: &Headers, host: &str) -> Option<AltSvc> {
    let mut found = false;
    let mut alternatives = Vec::new();
    for value in headers.get_all("alt-svc") {
        found = true;
        let mut cursor = Cursor {
            input: value,
            position: 0,
        };
        cursor.skip_whitespace();
        let rest = &cursor.input[cursor.position..];
        let trimmed = rest
            .iter()
            .rposition(|byte| !matches!(byte, b' ' | b'\t'))
            .map_or(&rest[..0], |end| &rest[..=end]);
        if trimmed.eq_ignore_ascii_case(b"clear") {
            return Some(AltSvc::Clear);
        }
        while cursor.position < cursor.input.len() {
            if let Some(alternative) = element(&mut cursor, host) {
                alternatives.push(alternative);
            }
        }
    }
    found.then_some(AltSvc::Alternatives(alternatives))
}

/// One `alt-value`, leaving the cursor after its comma. `None` when it is
/// malformed or not a usable `h3` alternative.
fn element(cursor: &mut Cursor<'_>, host: &str) -> Option<Advertised> {
    let start = cursor.position;
    let parsed = (|| {
        let protocol = protocol_id(cursor.token()?)?;
        if !cursor.eat(b'=') {
            return None;
        }
        let authority = cursor.quoted()?;
        let mut max_age = DEFAULT_MAX_AGE;
        while cursor.eat(b';') {
            let name = cursor.token()?.to_ascii_lowercase();
            if !cursor.eat(b'=') {
                return None;
            }
            let value = cursor.value()?;
            if name == b"ma" {
                let seconds = std::str::from_utf8(&value).ok()?.parse::<u64>().ok()?;
                max_age = Duration::from_secs(seconds);
            }
        }
        cursor.skip_whitespace();
        match cursor.input.get(cursor.position) {
            None => {}
            Some(b',') => cursor.position += 1,
            Some(_) => return None,
        }
        if protocol != b"h3" {
            return Some(None);
        }
        let authority = std::str::from_utf8(&authority).ok()?;
        let (alt_host, port) = authority.rsplit_once(':')?;
        if !alt_host.is_empty() && !alt_host.eq_ignore_ascii_case(host) {
            return Some(None);
        }
        let port = port.parse::<u16>().ok().filter(|&port| port != 0)?;
        Some(Some(Advertised {
            port,
            max_age: max_age.min(MAX_AGE_CAP),
        }))
    })();
    match parsed {
        Some(result) => result,
        None => {
            cursor.position = start;
            cursor.skip_element();
            if cursor.position == start {
                cursor.position = cursor.input.len();
            }
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Known {
    port: u16,
    expires: Instant,
}

#[derive(Clone, Copy, Debug)]
struct Broken {
    until: Instant,
    failures: u32,
}

/// Where an origin's alternatives are kept: the origin and the
/// connection partition (alternatives learned under one top-level site
/// are not used under another).
pub(crate) type AltKey = (String, String);

#[derive(Debug, Default)]
struct State {
    known: HashMap<AltKey, Known>,
    broken: HashMap<(AltKey, u16), Broken>,
}

/// The alternative services this client learned.
#[derive(Debug, Default)]
pub(crate) struct AltSvcCache {
    state: Mutex<State>,
}

impl AltSvcCache {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record what a response said for `key`.
    pub(crate) fn note(&self, key: &AltKey, advertised: AltSvc, now: Instant) {
        let mut state = self.lock();
        match advertised {
            AltSvc::Clear => {
                state.known.remove(key);
            }
            AltSvc::Alternatives(alternatives) => {
                let Some(first) = alternatives.first() else {
                    return;
                };
                if first.max_age.is_zero() {
                    state.known.remove(key);
                    return;
                }
                if state.known.len() >= MAX_ENTRIES && !state.known.contains_key(key) {
                    state.known.retain(|_, known| known.expires > now);
                    if state.known.len() >= MAX_ENTRIES {
                        let soonest = state
                            .known
                            .iter()
                            .min_by_key(|(_, known)| known.expires)
                            .map(|(key, _)| key.clone());
                        if let Some(soonest) = soonest {
                            state.known.remove(&soonest);
                        }
                    }
                }
                state.known.insert(
                    key.clone(),
                    Known {
                        port: first.port,
                        expires: now + first.max_age,
                    },
                );
            }
        }
    }

    /// The UDP port to try HTTP/3 on for `key`, if one is known, fresh
    /// and not broken.
    pub(crate) fn alternative(&self, key: &AltKey, now: Instant) -> Option<u16> {
        let mut state = self.lock();
        let known = *state.known.get(key)?;
        if known.expires <= now {
            state.known.remove(key);
            return None;
        }
        let broken = state.broken.get(&(key.clone(), known.port));
        if broken.is_some_and(|broken| broken.until > now) {
            return None;
        }
        Some(known.port)
    }

    /// An attempt on `port` failed before the connection was usable.
    pub(crate) fn mark_broken(&self, key: &AltKey, port: u16, now: Instant) {
        let mut state = self.lock();
        if state.broken.len() >= MAX_ENTRIES {
            state.broken.retain(|_, broken| broken.until > now);
        }
        let entry = state.broken.entry((key.clone(), port)).or_insert(Broken {
            until: now,
            failures: 0,
        });
        let period = BROKEN_FOR
            .checked_mul(1 << entry.failures.min(16))
            .unwrap_or(BROKEN_CAP)
            .min(BROKEN_CAP);
        entry.failures = entry.failures.saturating_add(1);
        entry.until = now + period;
    }

    /// A connection on `port` worked: forget earlier failures.
    pub(crate) fn mark_working(&self, key: &AltKey, port: u16) {
        self.lock().broken.remove(&(key.clone(), port));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&str]) -> Headers {
        let mut headers = Headers::new();
        for value in values {
            headers.append("Alt-Svc", value.as_bytes()).unwrap();
        }
        headers
    }

    fn ports(values: &[&str]) -> Option<AltSvc> {
        parse(&headers(values), "a.test")
    }

    #[test]
    fn h3_alternatives_on_the_same_host_are_kept() {
        assert_eq!(
            ports(&[r#"h3=":443"; ma=3600, h2=":443", h3="a.test:8443""#]),
            Some(AltSvc::Alternatives(vec![
                Advertised {
                    port: 443,
                    max_age: Duration::from_secs(3600)
                },
                Advertised {
                    port: 8443,
                    max_age: DEFAULT_MAX_AGE
                },
            ]))
        );
        // Other hosts, other protocols and drafts are ignored; a broken
        // element does not hide the next one.
        assert_eq!(
            ports(&[
                r#"h3="b.test:443", h3-29=":443", h3=":0", h3=":x"; ma=1, bogus, h3=":9000"; persist=1"#
            ]),
            Some(AltSvc::Alternatives(vec![Advertised {
                port: 9000,
                max_age: DEFAULT_MAX_AGE
            }]))
        );
        // Percent-encoded protocol ids and capped lifetimes.
        assert_eq!(
            ports(&[r#"%68%33=":1234"; ma=999999999"#]),
            Some(AltSvc::Alternatives(vec![Advertised {
                port: 1234,
                max_age: MAX_AGE_CAP
            }]))
        );
        assert_eq!(ports(&[" clear"]), Some(AltSvc::Clear));
        assert_eq!(ports(&[]), None);
        assert_eq!(
            ports(&["\"unterminated"]),
            Some(AltSvc::Alternatives(Vec::new()))
        );
    }

    #[test]
    fn the_cache_expires_clears_and_backs_off() {
        let cache = AltSvcCache::default();
        let key = ("https://a.test".to_owned(), String::new());
        let now = Instant::now();
        let advertised = |port, seconds| {
            AltSvc::Alternatives(vec![Advertised {
                port,
                max_age: Duration::from_secs(seconds),
            }])
        };
        assert_eq!(cache.alternative(&key, now), None);
        cache.note(&key, advertised(4433, 60), now);
        assert_eq!(cache.alternative(&key, now), Some(4433));
        assert_eq!(cache.alternative(&key, now + Duration::from_secs(61)), None);
        cache.note(&key, advertised(4433, 600), now);
        cache.mark_broken(&key, 4433, now);
        assert_eq!(cache.alternative(&key, now + Duration::from_secs(60)), None);
        assert_eq!(cache.alternative(&key, now + BROKEN_FOR), Some(4433));
        cache.mark_broken(&key, 4433, now);
        assert_eq!(cache.alternative(&key, now + BROKEN_FOR), None);
        cache.mark_working(&key, 4433);
        assert_eq!(cache.alternative(&key, now), Some(4433));
        // Another partition knows nothing.
        let other = ("https://a.test".to_owned(), "https://b.test".to_owned());
        assert_eq!(cache.alternative(&other, now), None);
        cache.note(&key, AltSvc::Clear, now);
        assert_eq!(cache.alternative(&key, now), None);
        cache.note(&key, advertised(4433, 0), now);
        assert_eq!(cache.alternative(&key, now), None);
    }
}
