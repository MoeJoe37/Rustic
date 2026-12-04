//! The NaN-boxed value layout of `rustic-js` (ADR 0015), as generated code
//! sees it. `rustic-js` checks these constants against its `Value` type in
//! its own tests, so the two cannot drift apart.

/// Every NaN is stored as this bit pattern.
pub const CANONICAL_NAN: u64 = 0x7FF8_0000_0000_0000;
/// The smallest tagged (non-Number) bit pattern: a value is a Number
/// exactly when its bits are below this (unsigned).
pub const FIRST_TAG: u64 = 0xFFF9_0000_0000_0000;
/// `undefined`.
pub const UNDEFINED: u64 = 0xFFF9_0000_0000_0000;
/// `null`.
pub const NULL: u64 = 0xFFFA_0000_0000_0000;
/// `false`.
pub const FALSE: u64 = 0xFFFB_0000_0000_0000;
/// `true`.
pub const TRUE: u64 = 0xFFFB_0000_0000_0001;
/// The tag (top 16 bits) of strings.
pub const TAG_STRING: u16 = 0xFFFC;
/// The tag of objects.
pub const TAG_OBJECT: u16 = 0xFFFE;
/// The tag of BigInts and the uninitialized marker.
pub const TAG_OTHER: u16 = 0xFFFF;
/// The temporal-dead-zone marker.
pub const UNINITIALIZED: u64 = 0xFFFF_0000_0000_0000;

/// The bits of a Number, NaN canonicalized.
pub fn number(n: f64) -> u64 {
    if n.is_nan() {
        CANONICAL_NAN
    } else {
        n.to_bits()
    }
}

/// The Number in `bits`, if it is one.
pub fn as_number(bits: u64) -> Option<f64> {
    (bits < FIRST_TAG).then(|| f64::from_bits(bits))
}

/// The bits of a Boolean.
pub fn boolean(b: bool) -> u64 {
    if b { TRUE } else { FALSE }
}
