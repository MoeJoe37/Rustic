//! IndexedDB 3.0 §2.4 keys, total ordering, key ranges, and order-preserving
//! binary key codec.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use super::error::IdbError;

/// Maximum nesting depth allowed for `IdbKey::Array` (scalar keys have depth 0).
pub const MAX_KEY_DEPTH: usize = 64;

const TAG_ARRAY_END: u8 = 0x00;
const TAG_NUMBER: u8 = 0x10;
const TAG_DATE: u8 = 0x20;
const TAG_STRING: u8 = 0x30;
const TAG_BINARY: u8 = 0x40;
const TAG_ARRAY: u8 = 0x50;

/// An IndexedDB 3.0 §2.4 key.
///
/// Keys have a strict total order:
/// `Number < Date < String (UTF-16 code units) < Binary < Array`.
#[derive(Clone, Debug)]
pub enum IdbKey {
    /// IEEE-754 number (excluding `NaN`; `-0.0` normalizes to `+0.0`).
    Number(f64),
    /// Timestamp in milliseconds since Unix epoch (excluding `NaN`).
    Date(f64),
    /// Sequence of UTF-16 code units.
    String(Vec<u16>),
    /// Sequence of raw bytes.
    Binary(Vec<u8>),
    /// Nested array of valid keys, up to [`MAX_KEY_DEPTH`] levels deep.
    Array(Vec<IdbKey>),
}

fn normalize_f64(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn cmp_f64_normalized(a: f64, b: f64) -> Ordering {
    normalize_f64(a).total_cmp(&normalize_f64(b))
}

impl IdbKey {
    /// Construct a valid `Number` key, rejecting `NaN` and normalizing `-0.0`.
    pub fn number(value: f64) -> Result<Self, IdbError> {
        if value.is_nan() {
            return Err(IdbError::DataError(
                "NaN is not a valid IndexedDB key".into(),
            ));
        }
        Ok(Self::Number(normalize_f64(value)))
    }

    /// Construct a valid `Date` key (milliseconds), rejecting `NaN`.
    pub fn date(ms: f64) -> Result<Self, IdbError> {
        if ms.is_nan() {
            return Err(IdbError::DataError(
                "Invalid Date (NaN) is not a valid IndexedDB key".into(),
            ));
        }
        Ok(Self::Date(normalize_f64(ms)))
    }

    /// Construct a `String` key from UTF-16 code units.
    pub fn string(units: Vec<u16>) -> Self {
        Self::String(units)
    }

    /// Construct a `String` key from a UTF-8 Rust string slice.
    pub fn from_utf8(text: &str) -> Self {
        Self::String(text.encode_utf16().collect())
    }

    /// Construct a `Binary` key from raw bytes.
    pub fn binary(bytes: Vec<u8>) -> Self {
        Self::Binary(bytes)
    }

    /// Construct an `Array` key, validating every descendant and enforcing
    /// [`MAX_KEY_DEPTH`].
    pub fn array(items: Vec<IdbKey>) -> Result<Self, IdbError> {
        let key = Self::Array(items);
        key.validate()?;
        Ok(key)
    }

    /// Iteratively validate that this key contains no `NaN` numbers/dates and
    /// does not exceed [`MAX_KEY_DEPTH`].
    pub fn validate(&self) -> Result<(), IdbError> {
        let mut stack: Vec<(&IdbKey, usize)> = vec![(self, 0)];
        while let Some((node, depth)) = stack.pop() {
            match node {
                Self::Number(n) => {
                    if n.is_nan() {
                        return Err(IdbError::DataError(
                            "NaN is not a valid IndexedDB key".into(),
                        ));
                    }
                }
                Self::Date(ms) => {
                    if ms.is_nan() {
                        return Err(IdbError::DataError(
                            "Invalid Date (NaN) is not a valid IndexedDB key".into(),
                        ));
                    }
                }
                Self::String(_) | Self::Binary(_) => {}
                Self::Array(items) => {
                    let next_depth = depth + 1;
                    if next_depth > MAX_KEY_DEPTH {
                        return Err(IdbError::DataError(format!(
                            "array key exceeds maximum depth of {MAX_KEY_DEPTH}"
                        )));
                    }
                    for item in items.iter().rev() {
                        stack.push((item, next_depth));
                    }
                }
            }
        }
        Ok(())
    }

    /// Return a normalized copy where `-0.0` is canonicalized to `+0.0`
    /// iteratively (returns an error if invalid).
    pub(crate) fn normalized(&self) -> Result<Self, IdbError> {
        let encoded = encode_key(self)?;
        decode_key(&encoded)
    }

    /// Encoded byte length of this key, used for deterministic quota charging.
    pub fn encoded_size(&self) -> usize {
        encode_key(self).map_or(0, |bytes| bytes.len())
    }

    fn type_rank(&self) -> u8 {
        match self {
            Self::Number(_) => 0,
            Self::Date(_) => 1,
            Self::String(_) => 2,
            Self::Binary(_) => 3,
            Self::Array(_) => 4,
        }
    }
}

impl Ord for IdbKey {
    /// Iterative total ordering per IndexedDB 3.0 §2.4.
    fn cmp(&self, other: &Self) -> Ordering {
        enum Work<'a> {
            Pair(&'a IdbKey, &'a IdbKey),
            Slice(&'a [IdbKey], &'a [IdbKey]),
        }

        let mut stack = vec![Work::Pair(self, other)];
        while let Some(item) = stack.pop() {
            match item {
                Work::Pair(a, b) => {
                    let rank = a.type_rank().cmp(&b.type_rank());
                    if rank != Ordering::Equal {
                        return rank;
                    }
                    match (a, b) {
                        (Self::Number(x), Self::Number(y)) | (Self::Date(x), Self::Date(y)) => {
                            let ord = cmp_f64_normalized(*x, *y);
                            if ord != Ordering::Equal {
                                return ord;
                            }
                        }
                        (Self::String(x), Self::String(y)) => {
                            let ord = x.cmp(y);
                            if ord != Ordering::Equal {
                                return ord;
                            }
                        }
                        (Self::Binary(x), Self::Binary(y)) => {
                            let ord = x.cmp(y);
                            if ord != Ordering::Equal {
                                return ord;
                            }
                        }
                        (Self::Array(x), Self::Array(y)) => {
                            stack.push(Work::Slice(x.as_slice(), y.as_slice()));
                        }
                        _ => unreachable!("type_rank matched"),
                    }
                }
                Work::Slice(xs, ys) => match (xs.split_first(), ys.split_first()) {
                    (Some((x, x_rest)), Some((y, y_rest))) => {
                        stack.push(Work::Slice(x_rest, y_rest));
                        stack.push(Work::Pair(x, y));
                    }
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (None, None) => {}
                },
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for IdbKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for IdbKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for IdbKey {}

impl Hash for IdbKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let mut stack: Vec<&IdbKey> = vec![self];
        while let Some(node) = stack.pop() {
            node.type_rank().hash(state);
            match node {
                Self::Number(v) | Self::Date(v) => {
                    normalize_f64(*v).to_bits().hash(state);
                }
                Self::String(units) => units.hash(state),
                Self::Binary(bytes) => bytes.hash(state),
                Self::Array(items) => {
                    items.len().hash(state);
                    for item in items.iter().rev() {
                        stack.push(item);
                    }
                }
            }
        }
    }
}

fn encode_sortable_f64(value: f64, out: &mut Vec<u8>) {
    let normalized = normalize_f64(value);
    let bits = normalized.to_bits();
    let sortable = if (bits & (1u64 << 63)) != 0 {
        !bits
    } else {
        bits ^ (1u64 << 63)
    };
    out.extend_from_slice(&sortable.to_be_bytes());
}

fn decode_sortable_f64(bytes: &[u8]) -> Result<f64, IdbError> {
    let encoded = u64::from_be_bytes(
        bytes
            .try_into()
            .map_err(|_| IdbError::DataError("truncated encoded float key".into()))?,
    );
    let bits = if (encoded & (1u64 << 63)) != 0 {
        encoded ^ (1u64 << 63)
    } else {
        !encoded
    };
    let value = f64::from_bits(bits);
    if value.is_nan() {
        return Err(IdbError::DataError("decoded NaN key".into()));
    }
    Ok(normalize_f64(value))
}

fn encode_escaped_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    for &byte in bytes {
        if byte == 0x00 {
            out.push(0x00);
            out.push(0xFF);
        } else {
            out.push(byte);
        }
    }
    out.push(0x00);
    out.push(0x00);
}

fn decode_escaped_bytes(input: &[u8], pos: &mut usize) -> Result<Vec<u8>, IdbError> {
    let mut out = Vec::new();
    while *pos < input.len() {
        let byte = input[*pos];
        *pos += 1;
        if byte == 0x00 {
            if *pos >= input.len() {
                return Err(IdbError::DataError("truncated escaped key".into()));
            }
            let next = input[*pos];
            *pos += 1;
            match next {
                0x00 => return Ok(out),
                0xFF => out.push(0x00),
                _ => {
                    return Err(IdbError::DataError(
                        "invalid escape sequence in encoded key".into(),
                    ));
                }
            }
        } else {
            out.push(byte);
        }
    }
    Err(IdbError::DataError(
        "unterminated escaped key sequence".into(),
    ))
}

/// Encode `key` into a self-delimiting, order-preserving byte vector such that
/// `encode_key(a) < encode_key(b)` iff `a < b`.
pub fn encode_key(key: &IdbKey) -> Result<Vec<u8>, IdbError> {
    key.validate()?;
    enum Step<'a> {
        Key(&'a IdbKey),
        EndArray,
    }
    let mut out = Vec::new();
    let mut stack = vec![Step::Key(key)];
    while let Some(step) = stack.pop() {
        match step {
            Step::EndArray => out.push(TAG_ARRAY_END),
            Step::Key(node) => match node {
                IdbKey::Number(n) => {
                    out.push(TAG_NUMBER);
                    encode_sortable_f64(*n, &mut out);
                }
                IdbKey::Date(ms) => {
                    out.push(TAG_DATE);
                    encode_sortable_f64(*ms, &mut out);
                }
                IdbKey::String(units) => {
                    out.push(TAG_STRING);
                    for &unit in units {
                        let [hi, lo] = unit.to_be_bytes();
                        for byte in [hi, lo] {
                            if byte == 0x00 {
                                out.push(0x00);
                                out.push(0xFF);
                            } else {
                                out.push(byte);
                            }
                        }
                    }
                    out.push(0x00);
                    out.push(0x00);
                }
                IdbKey::Binary(bytes) => {
                    out.push(TAG_BINARY);
                    encode_escaped_bytes(bytes, &mut out);
                }
                IdbKey::Array(items) => {
                    out.push(TAG_ARRAY);
                    stack.push(Step::EndArray);
                    for item in items.iter().rev() {
                        stack.push(Step::Key(item));
                    }
                }
            },
        }
    }
    Ok(out)
}

/// Decode a key previously produced by [`encode_key`].
pub fn decode_key(bytes: &[u8]) -> Result<IdbKey, IdbError> {
    let mut pos = 0usize;
    let mut arrays: Vec<Vec<IdbKey>> = Vec::new();
    let mut root: Option<IdbKey> = None;

    while pos < bytes.len() {
        if root.is_some() {
            return Err(IdbError::DataError(
                "trailing bytes after decoded IndexedDB key".into(),
            ));
        }
        let tag = bytes[pos];
        pos += 1;
        if tag == TAG_ARRAY_END {
            let completed = arrays
                .pop()
                .ok_or_else(|| IdbError::DataError("unexpected array terminator".into()))?;
            let key = IdbKey::Array(completed);
            if let Some(parent) = arrays.last_mut() {
                parent.push(key);
            } else {
                root = Some(key);
            }
            continue;
        }
        if tag == TAG_ARRAY {
            if arrays.len() >= MAX_KEY_DEPTH {
                return Err(IdbError::DataError(format!(
                    "encoded array key exceeds maximum depth of {MAX_KEY_DEPTH}"
                )));
            }
            arrays.push(Vec::new());
            continue;
        }
        let key = match tag {
            TAG_NUMBER => {
                if bytes.len() - pos < 8 {
                    return Err(IdbError::DataError("truncated Number key".into()));
                }
                let value = decode_sortable_f64(&bytes[pos..pos + 8])?;
                pos += 8;
                IdbKey::Number(value)
            }
            TAG_DATE => {
                if bytes.len() - pos < 8 {
                    return Err(IdbError::DataError("truncated Date key".into()));
                }
                let value = decode_sortable_f64(&bytes[pos..pos + 8])?;
                pos += 8;
                IdbKey::Date(value)
            }
            TAG_STRING => {
                let raw = decode_escaped_bytes(bytes, &mut pos)?;
                if raw.len() % 2 != 0 {
                    return Err(IdbError::DataError(
                        "odd byte length in encoded UTF-16 String key".into(),
                    ));
                }
                let units = raw
                    .chunks_exact(2)
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                    .collect();
                IdbKey::String(units)
            }
            TAG_BINARY => {
                let raw = decode_escaped_bytes(bytes, &mut pos)?;
                IdbKey::Binary(raw)
            }
            _ => {
                return Err(IdbError::DataError(format!(
                    "unknown encoded key tag 0x{tag:02x}"
                )));
            }
        };
        if let Some(parent) = arrays.last_mut() {
            parent.push(key);
        } else {
            root = Some(key);
        }
    }

    if !arrays.is_empty() {
        return Err(IdbError::DataError("unterminated encoded array key".into()));
    }
    root.ok_or_else(|| IdbError::DataError("empty encoded key".into()))
}

/// An IndexedDB 3.0 §2.6 continuous key range.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IdbKeyRange {
    lower: Option<IdbKey>,
    upper: Option<IdbKey>,
    lower_open: bool,
    upper_open: bool,
}

impl IdbKeyRange {
    /// A range matching only `value`.
    pub fn only(value: IdbKey) -> Result<Self, IdbError> {
        let key = value.normalized()?;
        Ok(Self {
            lower: Some(key.clone()),
            upper: Some(key),
            lower_open: false,
            upper_open: false,
        })
    }

    /// A range with only a lower bound (`>= lower`, or `> lower` when `open`).
    pub fn lower_bound(lower: IdbKey, open: bool) -> Result<Self, IdbError> {
        let key = lower.normalized()?;
        Ok(Self {
            lower: Some(key),
            upper: None,
            lower_open: open,
            upper_open: false,
        })
    }

    /// A range with only an upper bound (`<= upper`, or `< upper` when `open`).
    pub fn upper_bound(upper: IdbKey, open: bool) -> Result<Self, IdbError> {
        let key = upper.normalized()?;
        Ok(Self {
            lower: None,
            upper: Some(key),
            lower_open: false,
            upper_open: open,
        })
    }

    /// A range with both lower and upper bounds.
    pub fn bound(
        lower: IdbKey,
        upper: IdbKey,
        lower_open: bool,
        upper_open: bool,
    ) -> Result<Self, IdbError> {
        let lower = lower.normalized()?;
        let upper = upper.normalized()?;
        match lower.cmp(&upper) {
            Ordering::Greater => {
                return Err(IdbError::DataError(
                    "lower bound is greater than upper bound".into(),
                ));
            }
            Ordering::Equal if lower_open || upper_open => {
                return Err(IdbError::DataError(
                    "lower and upper bounds are equal with an open endpoint".into(),
                ));
            }
            _ => {}
        }
        Ok(Self {
            lower: Some(lower),
            upper: Some(upper),
            lower_open,
            upper_open,
        })
    }

    /// The lower bound, if any.
    pub fn lower(&self) -> Option<&IdbKey> {
        self.lower.as_ref()
    }

    /// The upper bound, if any.
    pub fn upper(&self) -> Option<&IdbKey> {
        self.upper.as_ref()
    }

    /// Whether the lower bound is excluded.
    pub fn lower_open(&self) -> bool {
        self.lower_open
    }

    /// Whether the upper bound is excluded.
    pub fn upper_open(&self) -> bool {
        self.upper_open
    }

    /// Whether `key` falls inside this range (`IDBKeyRange.includes`).
    pub fn includes(&self, key: &IdbKey) -> Result<bool, IdbError> {
        key.validate()?;
        Ok(self.contains_valid(key))
    }

    pub(crate) fn contains_valid(&self, key: &IdbKey) -> bool {
        if let Some(lower) = &self.lower {
            match key.cmp(lower) {
                Ordering::Less => return false,
                Ordering::Equal if self.lower_open => return false,
                _ => {}
            }
        }
        if let Some(upper) = &self.upper {
            match key.cmp(upper) {
                Ordering::Greater => return false,
                Ordering::Equal if self.upper_open => return false,
                _ => {}
            }
        }
        true
    }
}
