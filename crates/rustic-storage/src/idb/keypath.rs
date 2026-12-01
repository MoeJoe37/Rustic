//! IndexedDB 3.0 §2.5 key paths, key evaluation/injection, and §2.11 key generator helpers.

use std::collections::{BTreeMap, BTreeSet};

use super::error::IdbError;
use super::key::{IdbKey, MAX_KEY_DEPTH};

/// Maximum integer an IndexedDB key generator can emit (`2^53`).
pub const MAX_KEY_GENERATOR: u64 = 9_007_199_254_740_992;

/// An IndexedDB key path: either a single path (`""` or `"a.b.c"`) or an array
/// of single paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyPath {
    /// A single key path (empty UTF-16 slice or dot-separated JS identifiers).
    Single(Vec<u16>),
    /// A sequence of valid single key paths.
    Array(Vec<Vec<u16>>),
}

impl KeyPath {
    /// Validate and construct a single key path from UTF-16 code units.
    pub fn single(units: Vec<u16>) -> Result<Self, IdbError> {
        if !is_valid_single_key_path(&units) {
            return Err(IdbError::SyntaxError("invalid IndexedDB key path".into()));
        }
        Ok(Self::Single(units))
    }

    /// Validate and construct a single key path from a UTF-8 string.
    pub fn from_utf8(path: &str) -> Result<Self, IdbError> {
        Self::single(path.encode_utf16().collect())
    }

    /// Validate and construct an array key path from UTF-16 code-unit paths.
    pub fn array(paths: Vec<Vec<u16>>) -> Result<Self, IdbError> {
        for path in &paths {
            if !is_valid_single_key_path(path) {
                return Err(IdbError::SyntaxError(
                    "invalid element in IndexedDB array key path".into(),
                ));
            }
        }
        Ok(Self::Array(paths))
    }

    /// Validate and construct an array key path from UTF-8 slices.
    pub fn from_utf8_array(paths: &[&str]) -> Result<Self, IdbError> {
        Self::array(paths.iter().map(|p| p.encode_utf16().collect()).collect())
    }

    /// Validate this key path.
    pub fn validate(&self) -> Result<(), IdbError> {
        match self {
            Self::Single(units) => {
                if !is_valid_single_key_path(units) {
                    return Err(IdbError::SyntaxError("invalid IndexedDB key path".into()));
                }
            }
            Self::Array(paths) => {
                for path in paths {
                    if !is_valid_single_key_path(path) {
                        return Err(IdbError::SyntaxError(
                            "invalid element in IndexedDB array key path".into(),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether this is the empty key path `""`.
    pub fn is_empty_single(&self) -> bool {
        matches!(self, Self::Single(units) if units.is_empty())
    }

    /// Whether this is an array key path.
    pub fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }
}

/// Check whether `units` is a valid single IndexedDB 3.0 §2.5 key path:
/// either empty `""` or one or more dot-separated ECMAScript `IdentifierName`s.
pub fn is_valid_single_key_path(units: &[u16]) -> bool {
    if units.is_empty() {
        return true;
    }
    for segment in units.split(|&u| u == u16::from(b'.')) {
        if !is_valid_js_identifier(segment) {
            return false;
        }
    }
    true
}

/// Split a validated single key path into its UTF-16 identifier segments.
/// Returns an empty vector for `""`.
pub fn parse_key_path_segments(units: &[u16]) -> Result<Vec<Vec<u16>>, IdbError> {
    if !is_valid_single_key_path(units) {
        return Err(IdbError::SyntaxError("invalid IndexedDB key path".into()));
    }
    if units.is_empty() {
        return Ok(Vec::new());
    }
    Ok(units
        .split(|&u| u == u16::from(b'.'))
        .map(<[u16]>::to_vec)
        .collect())
}

fn is_valid_js_identifier(units: &[u16]) -> bool {
    if units.is_empty() {
        return false;
    }
    let mut chars = std::char::decode_utf16(units.iter().copied());
    let first = match chars.next() {
        Some(Ok(ch)) => ch,
        _ => return false,
    };
    if !is_id_start(first) {
        return false;
    }
    for decoded in chars {
        match decoded {
            Ok(ch) if is_id_continue(ch) => {}
            _ => return false,
        }
    }
    true
}

fn is_id_start(ch: char) -> bool {
    ch == '$' || ch == '_' || ch.is_ascii_alphabetic() || (!ch.is_ascii() && ch.is_alphabetic())
}

fn is_id_continue(ch: char) -> bool {
    ch == '$'
        || ch == '_'
        || ch == '\u{200C}'
        || ch == '\u{200D}'
        || ch.is_ascii_alphanumeric()
        || (!ch.is_ascii() && ch.is_alphanumeric())
}

/// Generate the next key from a key generator whose current number is `current`
/// (IndexedDB 3.0 §2.11). Returns `(generated_key, next_current)`.
pub fn next_generated_key(current: u64) -> Result<(IdbKey, u64), IdbError> {
    if current > MAX_KEY_GENERATOR {
        return Err(IdbError::ConstraintError(
            "key generator has reached its maximum value (2^53)".into(),
        ));
    }
    let key = IdbKey::Number(current as f64);
    Ok((key, current.saturating_add(1)))
}

/// Possibly advance a key generator after an explicit `key` is stored
/// (IndexedDB 3.0 §2.11 "possibly update the key generator").
pub fn update_key_generator(current: u64, key: &IdbKey) -> u64 {
    let IdbKey::Number(n) = *key else {
        return current;
    };
    if n.is_nan() || n < 1.0 {
        return current;
    }
    if n >= MAX_KEY_GENERATOR as f64 {
        return MAX_KEY_GENERATOR + 1;
    }
    let floored = n.floor() as u64;
    if floored >= current {
        floored + 1
    } else {
        current
    }
}

/// A structured value representation used for pure-Rust IndexedDB 3.0 §2.5
/// key-path evaluation and §2.10 key injection.
#[derive(Clone, Debug, PartialEq)]
pub enum IdbValue {
    /// JavaScript `undefined`.
    Undefined,
    /// JavaScript `null`.
    Null,
    /// JavaScript boolean (not a valid IndexedDB key).
    Bool(bool),
    /// IEEE-754 number.
    Number(f64),
    /// JavaScript `Date` (milliseconds since Unix epoch).
    Date(f64),
    /// JavaScript string (UTF-16 code units).
    String(Vec<u16>),
    /// Binary buffer (`ArrayBuffer` / `ArrayBufferView`).
    Binary(Vec<u8>),
    /// JavaScript `Array` with an optional identity tag used for cycle detection.
    Array(Vec<IdbValue>),
    /// Reference to an already-visited array/object identity (models cyclic JS graphs).
    CycleRef(u64),
    /// JavaScript plain object mapping UTF-16 property names to values.
    Object(BTreeMap<Vec<u16>, IdbValue>),
}

impl IdbValue {
    /// Construct a string value from UTF-8.
    pub fn from_utf8(text: &str) -> Self {
        Self::String(text.encode_utf16().collect())
    }

    /// Construct an object value from `(utf8_key, value)` pairs.
    pub fn object(entries: impl IntoIterator<Item = (&'static str, IdbValue)>) -> Self {
        let map = entries
            .into_iter()
            .map(|(k, v)| (k.encode_utf16().collect(), v))
            .collect();
        Self::Object(map)
    }

    /// Convert an [`IdbKey`] back into an [`IdbValue`] iteratively.
    pub fn from_key(key: &IdbKey) -> Self {
        enum Work<'a> {
            Enter(&'a IdbKey),
            FinishArray(usize),
        }
        let mut stack = vec![Work::Enter(key)];
        let mut results: Vec<IdbValue> = Vec::new();
        while let Some(step) = stack.pop() {
            match step {
                Work::Enter(node) => match node {
                    IdbKey::Number(n) => results.push(IdbValue::Number(*n)),
                    IdbKey::Date(ms) => results.push(IdbValue::Date(*ms)),
                    IdbKey::String(units) => results.push(IdbValue::String(units.clone())),
                    IdbKey::Binary(bytes) => results.push(IdbValue::Binary(bytes.clone())),
                    IdbKey::Array(items) => {
                        stack.push(Work::FinishArray(items.len()));
                        for item in items.iter().rev() {
                            stack.push(Work::Enter(item));
                        }
                    }
                },
                Work::FinishArray(len) => {
                    let start = results.len().saturating_sub(len);
                    let elements = results.split_off(start);
                    results.push(IdbValue::Array(elements));
                }
            }
        }
        results.pop().unwrap_or(IdbValue::Undefined)
    }
}

/// Convert an [`IdbValue`] into an [`IdbKey`] per IndexedDB 3.0 §2.4
/// ("convert a value to a key"), iteratively with depth and cycle limits.
pub fn convert_value_to_key(value: &IdbValue) -> Result<IdbKey, IdbError> {
    convert_value_to_key_inner(value, false)
}

fn convert_value_to_key_inner(value: &IdbValue, multi_entry_top: bool) -> Result<IdbKey, IdbError> {
    enum Step<'a> {
        Visit(&'a IdbValue, usize),
        FinishArray(usize),
    }

    let mut stack = vec![Step::Visit(value, 0)];
    let mut built: Vec<IdbKey> = Vec::new();

    while let Some(step) = stack.pop() {
        match step {
            Step::Visit(node, depth) => match node {
                IdbValue::Number(n) => built.push(IdbKey::number(*n)?),
                IdbValue::Date(ms) => built.push(IdbKey::date(*ms)?),
                IdbValue::String(units) => built.push(IdbKey::String(units.clone())),
                IdbValue::Binary(bytes) => built.push(IdbKey::Binary(bytes.clone())),
                IdbValue::Array(items) => {
                    let next_depth = depth + 1;
                    if next_depth > MAX_KEY_DEPTH {
                        return Err(IdbError::DataError(format!(
                            "array key exceeds maximum depth of {MAX_KEY_DEPTH}"
                        )));
                    }
                    if multi_entry_top && depth == 0 {
                        // Handled specially by `extract_index_keys`.
                        return Err(IdbError::DataError("unexpected multiEntry array".into()));
                    }
                    stack.push(Step::FinishArray(items.len()));
                    for item in items.iter().rev() {
                        stack.push(Step::Visit(item, next_depth));
                    }
                }
                IdbValue::CycleRef(_) => {
                    return Err(IdbError::DataError(
                        "cyclic array is not a valid IndexedDB key".into(),
                    ));
                }
                IdbValue::Undefined | IdbValue::Null | IdbValue::Bool(_) | IdbValue::Object(_) => {
                    return Err(IdbError::DataError(
                        "value cannot be converted to an IndexedDB key".into(),
                    ));
                }
            },
            Step::FinishArray(len) => {
                let start = built.len().saturating_sub(len);
                let elements = built.split_off(start);
                built.push(IdbKey::Array(elements));
            }
        }
    }

    built
        .pop()
        .ok_or_else(|| IdbError::DataError("empty value conversion".into()))
}

/// Evaluate a single key path against `value`, returning `Ok(None)` when a
/// segment does not exist on the value (IndexedDB 3.0 §2.5).
fn evaluate_single_key_path_raw<'a>(
    value: &'a IdbValue,
    path_units: &[u16],
) -> Result<Option<EvaluatedValue<'a>>, IdbError> {
    let segments = parse_key_path_segments(path_units)?;
    let mut current = value;
    for (idx, segment) in segments.iter().enumerate() {
        let is_last = idx + 1 == segments.len();
        match current {
            IdbValue::Object(map) => match map.get(segment) {
                Some(next) => current = next,
                None => return Ok(None),
            },
            IdbValue::String(units) if is_last && is_length_segment(segment) => {
                return Ok(Some(EvaluatedValue::Owned(IdbValue::Number(
                    units.len() as f64
                ))));
            }
            IdbValue::Array(items) if is_last && is_length_segment(segment) => {
                return Ok(Some(EvaluatedValue::Owned(IdbValue::Number(
                    items.len() as f64
                ))));
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(EvaluatedValue::Borrowed(current)))
}

enum EvaluatedValue<'a> {
    Borrowed(&'a IdbValue),
    Owned(IdbValue),
}

impl EvaluatedValue<'_> {
    fn as_value(&self) -> &IdbValue {
        match self {
            Self::Borrowed(v) => v,
            Self::Owned(v) => v,
        }
    }
}

fn is_length_segment(segment: &[u16]) -> bool {
    const LENGTH: [u16; 6] = [
        b'l' as u16,
        b'e' as u16,
        b'n' as u16,
        b'g' as u16,
        b't' as u16,
        b'h' as u16,
    ];
    segment == LENGTH
}

/// Evaluate `key_path` against `value` and convert the result to an [`IdbKey`]
/// (IndexedDB 3.0 §2.5 "extract a key from a value using a key path").
///
/// Returns:
/// - `Ok(Some(key))` if extraction succeeded and produced a valid key.
/// - `Ok(None)` if the path did not resolve to a property (or resolved to an
///   invalid key when extracting for an index/auto-increment fallback).
/// - `Err(IdbError::SyntaxError)` if `key_path` itself is syntactically invalid.
pub fn evaluate_key_path(value: &IdbValue, key_path: &KeyPath) -> Result<Option<IdbKey>, IdbError> {
    key_path.validate()?;
    match key_path {
        KeyPath::Single(units) => {
            let Some(found) = evaluate_single_key_path_raw(value, units)? else {
                return Ok(None);
            };
            match convert_value_to_key(found.as_value()) {
                Ok(key) => Ok(Some(key)),
                Err(_) => Ok(None),
            }
        }
        KeyPath::Array(paths) => {
            let mut keys = Vec::with_capacity(paths.len());
            for path in paths {
                let Some(found) = evaluate_single_key_path_raw(value, path)? else {
                    return Ok(None);
                };
                let Ok(key) = convert_value_to_key(found.as_value()) else {
                    return Ok(None);
                };
                keys.push(key);
            }
            match IdbKey::array(keys) {
                Ok(arr) => Ok(Some(arr)),
                Err(_) => Ok(None),
            }
        }
    }
}

/// Extract index keys for an index with `key_path` and `multi_entry` flag
/// (IndexedDB 3.0 §2.5 "extract a key from a value using a key path" with
/// `multiEntry`).
///
/// When `multi_entry` is `true` and the evaluated property is an `Array`, each
/// element is converted individually; invalid elements are skipped and valid
/// keys are deduplicated in ascending order.
pub fn extract_index_keys(
    value: &IdbValue,
    key_path: &KeyPath,
    multi_entry: bool,
) -> Result<Vec<IdbKey>, IdbError> {
    key_path.validate()?;
    if multi_entry && key_path.is_array() {
        return Err(IdbError::InvalidAccessError(
            "multiEntry cannot be true with an array keyPath".into(),
        ));
    }
    if !multi_entry {
        return Ok(evaluate_key_path(value, key_path)?.into_iter().collect());
    }
    let KeyPath::Single(units) = key_path else {
        unreachable!("array keyPath rejected above");
    };
    let Some(found) = evaluate_single_key_path_raw(value, units)? else {
        return Ok(Vec::new());
    };
    match found.as_value() {
        IdbValue::Array(items) => {
            let mut dedup = BTreeSet::new();
            for item in items {
                if let Ok(key) = convert_value_to_key(item) {
                    dedup.insert(key);
                }
            }
            Ok(dedup.into_iter().collect())
        }
        other => match convert_value_to_key(other) {
            Ok(key) => Ok(vec![key]),
            Err(_) => Ok(Vec::new()),
        },
    }
}

/// Check whether a generated key could be injected into `value` along `key_path`
/// without mutating `value` (IndexedDB 3.0 §2.10 "check that a key could be
/// injected into a value").
pub fn check_key_could_be_injected(value: &IdbValue, key_path: &KeyPath) -> Result<bool, IdbError> {
    key_path.validate()?;
    let KeyPath::Single(units) = key_path else {
        return Ok(false);
    };
    if units.is_empty() {
        return Ok(false);
    }
    let segments = parse_key_path_segments(units)?;
    let mut current = value;
    for (idx, segment) in segments.iter().enumerate() {
        let IdbValue::Object(map) = current else {
            return Ok(false);
        };
        if idx + 1 == segments.len() {
            return Ok(true);
        }
        match map.get(segment) {
            None => {
                // Missing intermediate property can be created as an empty object.
                return Ok(true);
            }
            Some(next) => current = next,
        }
    }
    Ok(false)
}

/// Inject `key` into `value` at `key_path`, creating intermediate objects as
/// needed (IndexedDB 3.0 §2.10 "inject a key into a value using a key path").
///
/// Validates the entire path before mutating `value`, so failure leaves `value`
/// untouched.
pub fn inject_key_into_value(
    value: &mut IdbValue,
    key_path: &KeyPath,
    key: &IdbKey,
) -> Result<(), IdbError> {
    key.validate()?;
    if !check_key_could_be_injected(value, key_path)? {
        return Err(IdbError::DataError(
            "generated key cannot be injected along keyPath".into(),
        ));
    }
    let KeyPath::Single(units) = key_path else {
        return Err(IdbError::DataError(
            "cannot inject key into an array keyPath".into(),
        ));
    };
    let segments = parse_key_path_segments(units)?;
    let (last, parents) = segments
        .split_last()
        .ok_or_else(|| IdbError::DataError("cannot inject key into empty keyPath".into()))?;

    let mut current = value;
    for segment in parents {
        let IdbValue::Object(map) = current else {
            return Err(IdbError::DataError(
                "non-object intermediate encountered during key injection".into(),
            ));
        };
        current = map
            .entry(segment.clone())
            .or_insert_with(|| IdbValue::Object(BTreeMap::new()));
    }

    let IdbValue::Object(map) = current else {
        return Err(IdbError::DataError(
            "target container is not an object during key injection".into(),
        ));
    };
    map.insert(last.clone(), IdbValue::from_key(key));
    Ok(())
}
