//! QPACK field compression (RFC 9204) without a dynamic table.
//!
//! Rustic advertises `SETTINGS_QPACK_MAX_TABLE_CAPACITY = 0`, so a
//! conforming server never references dynamic entries and the encoder
//! and decoder streams carry nothing that matters. Every field section is
//! decoded on its own: a section that claims a non-zero Required Insert
//! Count, or uses a post-base or dynamic reference, fails with
//! `QPACK_DECOMPRESSION_FAILED`. The encoder uses the static table and
//! literals only, so its sections never block.

use super::frame::ErrorCode;
use crate::h2::hpack::{self, Field, HpackError};

/// The 99 static table entries (RFC 9204 Appendix A).
pub(crate) const STATIC_TABLE: [(&str, &str); 99] = [
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains; preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

/// Fields an intermediary must never add to a dynamic table (RFC 9204
/// §4.5.4): sent with the N bit set.
fn is_sensitive(name: &str) -> bool {
    matches!(name, "authorization" | "proxy-authorization" | "cookie")
}

/// Encode one field section from lower-case names, static table and
/// literals only.
pub(crate) fn encode<'a>(fields: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Vec<u8> {
    // Required Insert Count 0, Base 0.
    let mut output = vec![0, 0];
    for (name, value) in fields {
        let mut name_index = None;
        let mut full = None;
        for (index, &(static_name, static_value)) in STATIC_TABLE.iter().enumerate() {
            if static_name == name {
                name_index.get_or_insert(index);
                if static_value.as_bytes() == value {
                    full = Some(index);
                    break;
                }
            }
        }
        let never = if is_sensitive(name) { 0x20 } else { 0 };
        match (full, name_index) {
            // Indexed field line, static (`11xxxxxx`).
            (Some(index), _) if never == 0 => hpack::encode_integer(index, 6, 0xc0, &mut output),
            // Literal with static name reference (`01NTxxxx`, T = 1).
            (_, Some(index)) => {
                hpack::encode_integer(index, 4, 0x50 | never, &mut output);
                hpack::encode_string(value, &mut output);
            }
            // Literal with literal name (`001NHxxx`).
            _ => {
                let coded = hpack::huffman_length(name.as_bytes());
                if coded < name.len() {
                    hpack::encode_integer(coded, 3, 0x28 | (never >> 1), &mut output);
                    hpack::huffman_encode(name.as_bytes(), &mut output);
                } else {
                    hpack::encode_integer(name.len(), 3, 0x20 | (never >> 1), &mut output);
                    output.extend_from_slice(name.as_bytes());
                }
                hpack::encode_string(value, &mut output);
            }
        }
    }
    output
}

/// Why a field section was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QpackError {
    /// Malformed, or references the dynamic table we never allowed.
    Decompression,
    /// The decoded list is larger than the limits allow.
    TooLarge,
}

impl QpackError {
    pub(crate) fn code(self) -> ErrorCode {
        match self {
            Self::Decompression => ErrorCode::QpackDecompressionFailed,
            Self::TooLarge => ErrorCode::ExcessiveLoad,
        }
    }
}

impl From<HpackError> for QpackError {
    fn from(error: HpackError) -> Self {
        match error {
            HpackError::Compression => Self::Decompression,
            HpackError::TooLarge => Self::TooLarge,
        }
    }
}

/// Read a string literal whose length has a `prefix`-bit prefix and whose
/// Huffman flag is the bit just above it.
fn string(
    input: &[u8],
    position: &mut usize,
    prefix: u32,
    max: usize,
) -> Result<Vec<u8>, QpackError> {
    let huffman = input
        .get(*position)
        .is_some_and(|&byte| byte & (1 << prefix) != 0);
    let length = hpack::decode_integer(input, position, prefix)?;
    let end = position
        .checked_add(length)
        .filter(|&end| end <= input.len())
        .ok_or(QpackError::Decompression)?;
    let raw = &input[*position..end];
    *position = end;
    if huffman {
        let mut output = Vec::with_capacity(length.min(max));
        hpack::huffman_decode(raw, max, &mut output)?;
        Ok(output)
    } else if raw.len() > max {
        Err(QpackError::TooLarge)
    } else {
        Ok(raw.to_vec())
    }
}

fn lookup(index: usize) -> Result<&'static (&'static str, &'static str), QpackError> {
    STATIC_TABLE.get(index).ok_or(QpackError::Decompression)
}

/// Decode one field section. `max_list` bounds the decoded size (names
/// plus values plus 32 per field, RFC 9114 §4.2.2) and `max_fields` the
/// number of fields.
pub(crate) fn decode(
    block: &[u8],
    max_list: usize,
    max_fields: usize,
) -> Result<Vec<Field>, QpackError> {
    let mut position = 0;
    // Encoded Required Insert Count, then Delta Base: with no dynamic
    // table both must be zero (RFC 9204 §4.5.1).
    if hpack::decode_integer(block, &mut position, 8)? != 0 {
        return Err(QpackError::Decompression);
    }
    if hpack::decode_integer(block, &mut position, 7)? != 0 {
        return Err(QpackError::Decompression);
    }
    let mut fields = Vec::new();
    let mut list_size = 0usize;
    while position < block.len() {
        let byte = block[position];
        let remaining = max_list.saturating_sub(list_size);
        let field: Field = if byte & 0x80 != 0 {
            // Indexed field line; T (0x40) must select the static table.
            if byte & 0x40 == 0 {
                return Err(QpackError::Decompression);
            }
            let (name, value) = lookup(hpack::decode_integer(block, &mut position, 6)?)?;
            (name.as_bytes().to_vec(), value.as_bytes().to_vec())
        } else if byte & 0xc0 == 0x40 {
            // Literal with name reference; T is 0x10.
            if byte & 0x10 == 0 {
                return Err(QpackError::Decompression);
            }
            let (name, _) = lookup(hpack::decode_integer(block, &mut position, 4)?)?;
            let value = string(block, &mut position, 7, remaining)?;
            (name.as_bytes().to_vec(), value)
        } else if byte & 0xe0 == 0x20 {
            // Literal with literal name.
            let name = string(block, &mut position, 3, remaining)?;
            let value = string(block, &mut position, 7, remaining)?;
            (name, value)
        } else {
            // Post-base forms reference the dynamic table.
            return Err(QpackError::Decompression);
        };
        list_size += field.0.len() + field.1.len() + 32;
        if list_size > max_list || fields.len() >= max_fields {
            return Err(QpackError::TooLarge);
        }
        fields.push(field);
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(fields: &[(&str, &[u8])]) -> Vec<Field> {
        let block = encode(fields.iter().copied());
        decode(&block, 1 << 16, 100).unwrap()
    }

    #[test]
    fn sections_round_trip_through_every_representation() {
        let fields: [(&str, &[u8]); 7] = [
            (":method", b"GET"),
            (":path", b"/index.html"),
            ("cookie", b""),
            ("content-type", b"text/css"),
            ("x-custom-field", b"some value"),
            ("q", b""),
            ("authorization", b"Basic YWxhZGRpbjpvcGVuc2VzYW1l"),
        ];
        let decoded = round_trip(&fields);
        assert_eq!(decoded.len(), fields.len());
        for ((name, value), (decoded_name, decoded_value)) in fields.iter().zip(&decoded) {
            assert_eq!(name.as_bytes(), decoded_name.as_slice());
            assert_eq!(*value, decoded_value.as_slice());
        }
    }

    #[test]
    fn static_entries_are_indexed_and_sensitive_ones_never_are() {
        let block = encode([
            (":method", b"GET".as_slice()),
            (":status", b"200".as_slice()),
        ]);
        // Index 17 and 25 with the static T bit.
        assert_eq!(block, vec![0, 0, 0xc0 | 17, 0xc0 | 25]);
        let block = encode([("cookie", b"".as_slice())]);
        // Literal with name reference, N and T set, index 5.
        assert_eq!(block[2], 0x70 | 5);
    }

    #[test]
    fn rfc_9204_static_only_example_decodes() {
        // RFC 9204 Appendix B.1: `:path: /index.html` as a literal with
        // a static name reference.
        let block = [
            0x00, 0x00, 0x51, 0x0b, 0x2f, 0x69, 0x6e, 0x64, 0x65, 0x78, 0x2e, 0x68, 0x74, 0x6d,
            0x6c,
        ];
        assert_eq!(
            decode(&block, 1000, 10).unwrap(),
            vec![(b":path".to_vec(), b"/index.html".to_vec())]
        );
    }

    #[test]
    fn dynamic_references_and_limits_are_refused() {
        // Required Insert Count 1.
        assert_eq!(
            decode(&[0x01, 0x00, 0xc0], 1000, 10),
            Err(QpackError::Decompression)
        );
        // Indexed dynamic (T = 0).
        assert_eq!(
            decode(&[0x00, 0x00, 0x80], 1000, 10),
            Err(QpackError::Decompression)
        );
        // Indexed post-base.
        assert_eq!(
            decode(&[0x00, 0x00, 0x10], 1000, 10),
            Err(QpackError::Decompression)
        );
        // Static index out of range.
        assert_eq!(
            decode(&[0x00, 0x00, 0xff, 0x24], 1000, 10),
            Err(QpackError::Decompression)
        );
        // Truncated literal.
        assert_eq!(
            decode(&[0x00, 0x00, 0x51, 0x05, b'a'], 1000, 10),
            Err(QpackError::Decompression)
        );
        let block = encode([("x-big", [b'a'; 500].as_slice())]);
        assert_eq!(decode(&block, 100, 10), Err(QpackError::TooLarge));
        let block = encode([
            (":status", b"200".as_slice()),
            (":status", b"200".as_slice()),
        ]);
        assert_eq!(decode(&block, 1000, 1), Err(QpackError::TooLarge));
    }
}
