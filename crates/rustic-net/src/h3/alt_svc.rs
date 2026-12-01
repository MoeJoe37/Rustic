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

    /// Clear all known alternatives and broken marks for `origin` (across all
    /// partitions) — used when clearing site data.
    #[allow(dead_code, reason = "called by profile site-data clearing and tests")]
    pub(crate) fn clear_for_origin(&self, origin: &str) {
        let mut state = self.lock();
        state.known.retain(|(o, _), _| o != origin);
        state.broken.retain(|((o, _), _), _| o != origin);
    }

    /// Clear every cached alternative and broken mark.
    #[allow(dead_code, reason = "called by profile reset and tests")]
    pub(crate) fn clear_all(&self) {
        let mut state = self.lock();
        state.known.clear();
        state.broken.clear();
    }

    /// Serialize all unexpired `Alt-Svc` entries and active broken marks into a
    /// deterministic, versioned, CRC32-protected binary snapshot (TD-262).
    ///
    /// Monotonic `Instant` deadlines are converted to Unix timestamps using
    /// `(now_instant, now_unix_secs)` and capped to [`MAX_AGE_CAP`] /
    /// [`BROKEN_CAP`]. Output order is deterministic (sorted by key).
    #[allow(dead_code, reason = "profile persistence hook (TD-262)")]
    pub(crate) fn encode_snapshot(&self, now_instant: Instant, now_unix_secs: u64) -> Vec<u8> {
        let state = self.lock();

        let mut known: Vec<(&str, &str, u16, u64)> = state
            .known
            .iter()
            .filter_map(|((origin, partition), entry)| {
                if entry.expires <= now_instant {
                    return None;
                }
                let remaining = entry
                    .expires
                    .saturating_duration_since(now_instant)
                    .min(MAX_AGE_CAP);
                let expires_unix = now_unix_secs.saturating_add(remaining.as_secs());
                Some((
                    origin.as_str(),
                    partition.as_str(),
                    entry.port,
                    expires_unix,
                ))
            })
            .collect();
        known.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        known.truncate(MAX_ENTRIES);

        let mut broken: Vec<(&str, &str, u16, u64, u32)> = state
            .broken
            .iter()
            .filter_map(|(((origin, partition), port), entry)| {
                if entry.until <= now_instant {
                    return None;
                }
                let remaining = entry
                    .until
                    .saturating_duration_since(now_instant)
                    .min(BROKEN_CAP);
                let until_unix = now_unix_secs.saturating_add(remaining.as_secs());
                Some((
                    origin.as_str(),
                    partition.as_str(),
                    *port,
                    until_unix,
                    entry.failures,
                ))
            })
            .collect();
        broken.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
        broken.truncate(MAX_ENTRIES);

        let mut out = Vec::new();
        out.extend_from_slice(SNAPSHOT_MAGIC);
        out.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());

        let known_count = u32::try_from(known.len()).expect("bounded by MAX_ENTRIES");
        out.extend_from_slice(&known_count.to_le_bytes());
        for (origin, partition, port, expires_unix) in known {
            put_str(&mut out, origin);
            put_str(&mut out, partition);
            out.extend_from_slice(&port.to_le_bytes());
            out.extend_from_slice(&expires_unix.to_le_bytes());
        }

        let broken_count = u32::try_from(broken.len()).expect("bounded by MAX_ENTRIES");
        out.extend_from_slice(&broken_count.to_le_bytes());
        for (origin, partition, port, until_unix, failures) in broken {
            put_str(&mut out, origin);
            put_str(&mut out, partition);
            out.extend_from_slice(&port.to_le_bytes());
            out.extend_from_slice(&until_unix.to_le_bytes());
            out.extend_from_slice(&failures.to_le_bytes());
        }

        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    /// Validate and atomically restore a binary snapshot produced by
    /// [`Self::encode_snapshot`].
    ///
    /// Expired entries (`expires_unix <= now_unix_secs`) are skipped. If any
    /// header, length, UTF-8, port, count-bound, or CRC32 check fails, this
    /// cache is left untouched and an error is returned. Returns the number of
    /// live known alternatives loaded.
    #[allow(dead_code, reason = "profile persistence hook (TD-262)")]
    pub(crate) fn decode_snapshot(
        &self,
        bytes: &[u8],
        now_instant: Instant,
        now_unix_secs: u64,
    ) -> Result<usize, SnapshotError> {
        let min_len = SNAPSHOT_MAGIC.len() + 2 + 4 + 4 + 4;
        if bytes.len() < min_len {
            return Err(SnapshotError::Corrupt);
        }
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(SnapshotError::LimitExceeded);
        }
        let payload_len = bytes.len() - 4;
        let expected_crc = u32::from_le_bytes(
            bytes[payload_len..]
                .try_into()
                .map_err(|_| SnapshotError::Corrupt)?,
        );
        let actual_crc = crc32(&bytes[..payload_len]);
        if actual_crc != expected_crc {
            return Err(SnapshotError::ChecksumMismatch);
        }

        let mut reader = SnapshotReader::new(&bytes[..payload_len]);
        let magic = reader.take(SNAPSHOT_MAGIC.len())?;
        if magic != SNAPSHOT_MAGIC {
            return Err(SnapshotError::Corrupt);
        }
        let version = reader.u16()?;
        if version == 0 {
            return Err(SnapshotError::Corrupt);
        }
        if version > SNAPSHOT_VERSION {
            return Err(SnapshotError::UnsupportedVersion(version));
        }

        let known_count = usize::try_from(reader.u32()?).map_err(|_| SnapshotError::Corrupt)?;
        if known_count > MAX_ENTRIES {
            return Err(SnapshotError::LimitExceeded);
        }
        let mut known_map = HashMap::with_capacity(known_count);
        for _ in 0..known_count {
            let origin = reader.string()?;
            if origin.is_empty() {
                return Err(SnapshotError::Corrupt);
            }
            let partition = reader.string()?;
            let port = reader.u16()?;
            if port == 0 {
                return Err(SnapshotError::Corrupt);
            }
            let expires_unix = reader.u64()?;
            if expires_unix > now_unix_secs {
                let remaining_secs = (expires_unix - now_unix_secs).min(MAX_AGE_CAP.as_secs());
                known_map.insert(
                    (origin, partition),
                    Known {
                        port,
                        expires: now_instant + Duration::from_secs(remaining_secs),
                    },
                );
            }
        }

        let broken_count = usize::try_from(reader.u32()?).map_err(|_| SnapshotError::Corrupt)?;
        if broken_count > MAX_ENTRIES {
            return Err(SnapshotError::LimitExceeded);
        }
        let mut broken_map = HashMap::with_capacity(broken_count);
        for _ in 0..broken_count {
            let origin = reader.string()?;
            if origin.is_empty() {
                return Err(SnapshotError::Corrupt);
            }
            let partition = reader.string()?;
            let port = reader.u16()?;
            if port == 0 {
                return Err(SnapshotError::Corrupt);
            }
            let until_unix = reader.u64()?;
            let failures = reader.u32()?;
            if until_unix > now_unix_secs {
                let remaining_secs = (until_unix - now_unix_secs).min(BROKEN_CAP.as_secs());
                broken_map.insert(
                    ((origin, partition), port),
                    Broken {
                        until: now_instant + Duration::from_secs(remaining_secs),
                        failures,
                    },
                );
            }
        }

        if reader.remaining() != 0 {
            return Err(SnapshotError::Corrupt);
        }

        let loaded = known_map.len();
        let mut state = self.lock();
        state.known = known_map;
        state.broken = broken_map;
        Ok(loaded)
    }
}

const SNAPSHOT_MAGIC: &[u8; 8] = b"RALTSVC1";
const SNAPSHOT_VERSION: u16 = 1;
const MAX_KEY_BYTES: usize = 2048;
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

/// Why an `Alt-Svc` persistence snapshot could not be decoded.
#[allow(dead_code, reason = "profile persistence error type (TD-262)")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SnapshotError {
    /// Truncated, malformed, non-UTF-8, or trailing-garbage payload.
    Corrupt,
    /// Snapshot CRC32 did not match payload bytes.
    ChecksumMismatch,
    /// Snapshot format version is newer than this binary supports.
    UnsupportedVersion(u16),
    /// Entry count or field byte length exceeded safety bounds.
    LimitExceeded,
}

fn put_str(out: &mut Vec<u8>, value: &str) {
    let bytes = value.as_bytes();
    let len = u32::try_from(bytes.len()).expect("key length fits u32");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

struct SnapshotReader<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> SnapshotReader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.input.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], SnapshotError> {
        let end = self.pos.checked_add(len).ok_or(SnapshotError::Corrupt)?;
        if end > self.input.len() {
            return Err(SnapshotError::Corrupt);
        }
        let slice = &self.input[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16, SnapshotError> {
        let bytes: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| SnapshotError::Corrupt)?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32, SnapshotError> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| SnapshotError::Corrupt)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64, SnapshotError> {
        let bytes: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| SnapshotError::Corrupt)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn string(&mut self) -> Result<String, SnapshotError> {
        let len = usize::try_from(self.u32()?).map_err(|_| SnapshotError::Corrupt)?;
        if len > MAX_KEY_BYTES {
            return Err(SnapshotError::LimitExceeded);
        }
        let raw = self.take(len)?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| SnapshotError::Corrupt)
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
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

    #[test]
    fn alt_svc_snapshot_round_trips_deterministically_with_expiry_and_broken_marks() {
        let cache = AltSvcCache::default();
        let now = Instant::now();
        let unix_now = 1_700_000_000u64;
        let k1 = ("https://a.test".to_owned(), "https://a.test".to_owned());
        let k2 = ("https://b.test".to_owned(), "https://a.test".to_owned());
        let k_expired = ("https://old.test".to_owned(), "https://a.test".to_owned());
        let adv = |port, secs| {
            AltSvc::Alternatives(vec![Advertised {
                port,
                max_age: Duration::from_secs(secs),
            }])
        };

        cache.note(&k1, adv(443, 3600), now);
        cache.note(&k2, adv(8443, 3600), now);
        cache.note(&k_expired, adv(443, 10), now);
        cache.mark_broken(&k2, 8443, now);

        // Snapshot at t+20s: k_expired is already expired and omitted.
        let t_export = now + Duration::from_secs(20);
        let snap1 = cache.encode_snapshot(t_export, unix_now + 20);
        let snap2 = cache.encode_snapshot(t_export, unix_now + 20);
        assert_eq!(snap1, snap2, "snapshot encoding must be deterministic");

        // Restore into a fresh cache 60s later: k1 is live, k2 is still broken
        // (BROKEN_FOR = 300s > 80s elapsed), k_expired is absent.
        let restored = AltSvcCache::default();
        let t_import = now + Duration::from_secs(80);
        let loaded = restored
            .decode_snapshot(&snap1, t_import, unix_now + 80)
            .expect("valid snapshot");
        assert_eq!(loaded, 2);
        assert_eq!(restored.alternative(&k1, t_import), Some(443));
        assert_eq!(restored.alternative(&k2, t_import), None);
        assert_eq!(restored.alternative(&k_expired, t_import), None);

        // Once the broken period expires, k2 becomes usable again.
        let after_broken = t_import + BROKEN_FOR;
        assert_eq!(restored.alternative(&k2, after_broken), Some(8443));

        // Restoring far in the future skips all expired entries.
        let future = AltSvcCache::default();
        let loaded_future = future
            .decode_snapshot(&snap1, t_import, unix_now + 100_000)
            .expect("expired entries skipped cleanly");
        assert_eq!(loaded_future, 0);
        assert_eq!(future.alternative(&k1, t_import), None);

        // clear_for_origin removes only that origin's entries.
        restored.clear_for_origin("https://a.test");
        assert_eq!(restored.alternative(&k1, t_import), None);
        assert_eq!(restored.alternative(&k2, after_broken), Some(8443));
    }

    #[test]
    fn alt_svc_snapshot_rejects_corruption_and_preserves_existing_state() {
        let cache = AltSvcCache::default();
        let now = Instant::now();
        let unix_now = 1_700_000_000u64;
        let k1 = (
            "https://keep.test".to_owned(),
            "https://keep.test".to_owned(),
        );
        cache.note(
            &k1,
            AltSvc::Alternatives(vec![Advertised {
                port: 443,
                max_age: Duration::from_secs(3600),
            }]),
            now,
        );
        let valid = cache.encode_snapshot(now, unix_now);

        // 1. Truncated buffer.
        assert_eq!(
            cache.decode_snapshot(&valid[..4], now, unix_now),
            Err(SnapshotError::Corrupt)
        );

        // 2. Bit flip -> CRC mismatch.
        let mut bad_crc = valid.clone();
        bad_crc[10] ^= 0xFF;
        assert_eq!(
            cache.decode_snapshot(&bad_crc, now, unix_now),
            Err(SnapshotError::ChecksumMismatch)
        );

        // 3. Bad magic with recomputed CRC.
        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        let payload_len = bad_magic.len() - 4;
        let crc = crc32(&bad_magic[..payload_len]);
        bad_magic[payload_len..].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(
            cache.decode_snapshot(&bad_magic, now, unix_now),
            Err(SnapshotError::Corrupt)
        );

        // 4. Future format version with recomputed CRC.
        let mut newer = valid.clone();
        newer[8..10].copy_from_slice(&2u16.to_le_bytes());
        let crc = crc32(&newer[..payload_len]);
        newer[payload_len..].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(
            cache.decode_snapshot(&newer, now, unix_now),
            Err(SnapshotError::UnsupportedVersion(2))
        );

        // 5. Over-limit entry count with recomputed CRC.
        let mut too_many = Vec::new();
        too_many.extend_from_slice(SNAPSHOT_MAGIC);
        too_many.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
        too_many.extend_from_slice(&(u32::try_from(MAX_ENTRIES + 1).unwrap()).to_le_bytes());
        too_many.extend_from_slice(&0u32.to_le_bytes());
        let crc = crc32(&too_many);
        too_many.extend_from_slice(&crc.to_le_bytes());
        assert_eq!(
            cache.decode_snapshot(&too_many, now, unix_now),
            Err(SnapshotError::LimitExceeded)
        );

        // 6. Trailing garbage with recomputed CRC.
        let mut trailing = valid[..payload_len].to_vec();
        trailing.push(0x42);
        let crc = crc32(&trailing);
        trailing.extend_from_slice(&crc.to_le_bytes());
        assert_eq!(
            cache.decode_snapshot(&trailing, now, unix_now),
            Err(SnapshotError::Corrupt)
        );

        // Atomicity: existing cache entry was preserved across all failed decodes.
        assert_eq!(cache.alternative(&k1, now), Some(443));
    }
}
