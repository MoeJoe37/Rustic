//! HPACK header compression (RFC 7541) for HTTP/2.
//!
//! The decoder implements the whole format: indexed fields, literals with
//! and without indexing, never-indexed literals, dynamic table size updates
//! and Huffman-coded strings, under a decoded header list limit. The
//! encoder writes indexed static entries where name and value match and
//! otherwise literals without indexing (never indexed for credentials), so
//! it keeps no dynamic table state that could desynchronize (TD-224).

use std::collections::VecDeque;

/// A field block could not be decoded: the connection must end with
/// `COMPRESSION_ERROR` (RFC 9113 §4.3), or the list is over a limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HpackError {
    /// The block is malformed (truncated integer or string, index out of
    /// range, bad Huffman padding, encoded EOS, misplaced size update).
    Compression,
    /// The decoded list is larger than the limits allow.
    TooLarge,
}

/// The 61 static table entries (RFC 7541 Appendix A).
pub(crate) const STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Huffman code lengths of the 256 octets and EOS (RFC 7541 Appendix B).
/// The code is canonical, so the codes follow from the lengths; the unit
/// tests check the Kraft sum and the Appendix C examples.
const HUFFMAN_LENGTHS: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 6, 10, 10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, 5, 5,
    5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, 15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6,
    6, 5, 6, 7, 6, 5, 5, 6, 7, 7, 7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20, 22, 22, 22, 23, 22,
    23, 23, 23, 23, 23, 24, 23, 24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, 22,
    21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20,
    22, 22, 22, 23, 22, 22, 23, 26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19,
    21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27, 20, 24, 20, 21, 22, 21, 21, 23, 22,
    22, 25, 25, 24, 24, 26, 23, 26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26, 30,
];

const MAX_CODE_LENGTH: usize = 30;
const EOS: u16 = 256;

/// The canonical Huffman code, derived once from [`HUFFMAN_LENGTHS`].
struct Huffman {
    /// Code of each symbol, right-aligned.
    codes: [u32; 257],
    /// How many codes have each length.
    counts: [u16; MAX_CODE_LENGTH + 1],
    /// Symbols ordered by (length, symbol).
    symbols: [u16; 257],
}

const fn build_huffman() -> Huffman {
    let mut counts = [0u16; MAX_CODE_LENGTH + 1];
    let mut symbol = 0;
    while symbol < 257 {
        counts[HUFFMAN_LENGTHS[symbol] as usize] += 1;
        symbol += 1;
    }
    let mut symbols = [0u16; 257];
    let mut codes = [0u32; 257];
    let mut next = 0usize;
    let mut code = 0u32;
    let mut length = 1;
    while length <= MAX_CODE_LENGTH {
        let mut symbol = 0;
        while symbol < 257 {
            if HUFFMAN_LENGTHS[symbol] as usize == length {
                symbols[next] = symbol as u16;
                codes[symbol] = code;
                code += 1;
                next += 1;
            }
            symbol += 1;
        }
        code <<= 1;
        length += 1;
    }
    Huffman {
        codes,
        counts,
        symbols,
    }
}

static HUFFMAN: Huffman = build_huffman();

/// Huffman-encode `input` (padding with the EOS prefix).
pub(crate) fn huffman_encode(input: &[u8], output: &mut Vec<u8>) {
    let mut bits: u64 = 0;
    let mut count = 0u32;
    for &byte in input {
        let length = u32::from(HUFFMAN_LENGTHS[usize::from(byte)]);
        bits = (bits << length) | u64::from(HUFFMAN.codes[usize::from(byte)]);
        count += length;
        while count >= 8 {
            count -= 8;
            output.push((bits >> count) as u8);
        }
        bits &= (1u64 << count) - 1;
    }
    if count > 0 {
        let pad = 8 - count;
        output.push(((bits << pad) | ((1 << pad) - 1)) as u8);
    }
}

/// The encoded length of `input` in bytes.
pub(crate) fn huffman_length(input: &[u8]) -> usize {
    let bits: usize = input
        .iter()
        .map(|&byte| usize::from(HUFFMAN_LENGTHS[usize::from(byte)]))
        .sum();
    bits.div_ceil(8)
}

/// Decode a Huffman string. Padding longer than 7 bits, padding that is not
/// the EOS prefix, and an encoded EOS are errors (RFC 7541 §5.2).
pub(crate) fn huffman_decode(
    input: &[u8],
    max: usize,
    output: &mut Vec<u8>,
) -> Result<(), HpackError> {
    let mut code: u32 = 0;
    let mut first: u32 = 0;
    let mut index: u32 = 0;
    let mut length = 0usize;
    let mut all_ones = true;
    for &byte in input {
        for shift in (0..8).rev() {
            let bit = u32::from((byte >> shift) & 1);
            code |= bit;
            all_ones &= bit == 1;
            length += 1;
            let count = u32::from(HUFFMAN.counts[length]);
            if code.wrapping_sub(first) < count && code >= first {
                let symbol = HUFFMAN.symbols[(index + code - first) as usize];
                if symbol == EOS {
                    return Err(HpackError::Compression);
                }
                if output.len() >= max {
                    return Err(HpackError::TooLarge);
                }
                output.push(symbol as u8);
                code = 0;
                first = 0;
                index = 0;
                length = 0;
                all_ones = true;
                continue;
            }
            if length >= MAX_CODE_LENGTH {
                return Err(HpackError::Compression);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
    }
    if length > 7 || !all_ones {
        return Err(HpackError::Compression);
    }
    Ok(())
}

/// Write `value` with an `prefix`-bit prefix whose high bits are `flags`.
pub(crate) fn encode_integer(value: usize, prefix: u32, flags: u8, output: &mut Vec<u8>) {
    let limit = (1usize << prefix) - 1;
    if value < limit {
        output.push(flags | value as u8);
        return;
    }
    output.push(flags | limit as u8);
    let mut rest = value - limit;
    while rest >= 128 {
        output.push((rest % 128) as u8 | 0x80);
        rest /= 128;
    }
    output.push(rest as u8);
}

/// Read an integer with a `prefix`-bit prefix at `*position`. Values above
/// 2^28 are refused (no legitimate field needs them).
pub(crate) fn decode_integer(
    input: &[u8],
    position: &mut usize,
    prefix: u32,
) -> Result<usize, HpackError> {
    let first = *input.get(*position).ok_or(HpackError::Compression)?;
    *position += 1;
    let limit = (1usize << prefix) - 1;
    let mut value = usize::from(first) & limit;
    if value < limit {
        return Ok(value);
    }
    let mut shift = 0;
    let mut wide = value as u64;
    loop {
        let byte = *input.get(*position).ok_or(HpackError::Compression)?;
        *position += 1;
        wide += u64::from(byte & 0x7f) << shift;
        if wide > 1 << 28 {
            return Err(HpackError::Compression);
        }
        if byte & 0x80 == 0 {
            // At most 2^28, which fits every supported usize.
            value = wide as usize;
            return Ok(value);
        }
        shift += 7;
        if shift > 28 {
            return Err(HpackError::Compression);
        }
    }
}

/// Write a string literal, Huffman-coded when that is shorter.
pub(crate) fn encode_string(value: &[u8], output: &mut Vec<u8>) {
    let coded = huffman_length(value);
    if coded < value.len() {
        encode_integer(coded, 7, 0x80, output);
        huffman_encode(value, output);
    } else {
        encode_integer(value.len(), 7, 0, output);
        output.extend_from_slice(value);
    }
}

/// Read a string literal of at most `max` decoded bytes.
pub(crate) fn decode_string(
    input: &[u8],
    position: &mut usize,
    max: usize,
) -> Result<Vec<u8>, HpackError> {
    let huffman = input.get(*position).is_some_and(|&byte| byte & 0x80 != 0);
    let length = decode_integer(input, position, 7)?;
    let end = position
        .checked_add(length)
        .filter(|&end| end <= input.len())
        .ok_or(HpackError::Compression)?;
    let raw = &input[*position..end];
    *position = end;
    if huffman {
        let mut output = Vec::with_capacity(length.min(max));
        huffman_decode(raw, max, &mut output)?;
        Ok(output)
    } else if raw.len() > max {
        Err(HpackError::TooLarge)
    } else {
        Ok(raw.to_vec())
    }
}

/// One decoded header field.
pub(crate) type Field = (Vec<u8>, Vec<u8>);

/// The size of an entry for table accounting (RFC 7541 §4.1).
fn entry_size(name: &[u8], value: &[u8]) -> usize {
    name.len() + value.len() + 32
}

/// The decoding side of one connection: its dynamic table persists across
/// field blocks.
#[derive(Debug)]
pub(crate) struct Decoder {
    table: VecDeque<Field>,
    size: usize,
    /// The current maximum, changed by size updates.
    max_size: usize,
    /// The limit we advertised in `SETTINGS_HEADER_TABLE_SIZE`.
    setting: usize,
}

impl Decoder {
    /// A decoder whose table may grow to `setting` bytes.
    pub(crate) fn new(setting: usize) -> Self {
        Self {
            table: VecDeque::new(),
            size: 0,
            max_size: setting,
            setting,
        }
    }

    fn evict(&mut self, budget: usize) {
        while self.size > budget {
            let Some((name, value)) = self.table.pop_back() else {
                break;
            };
            self.size -= entry_size(&name, &value);
        }
    }

    fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) {
        let size = entry_size(&name, &value);
        if size > self.max_size {
            self.table.clear();
            self.size = 0;
            return;
        }
        self.evict(self.max_size - size);
        self.size += size;
        self.table.push_front((name, value));
    }

    fn lookup(&self, index: usize) -> Result<Field, HpackError> {
        match index {
            0 => Err(HpackError::Compression),
            1..=61 => {
                let (name, value) = STATIC_TABLE[index - 1];
                Ok((name.as_bytes().to_vec(), value.as_bytes().to_vec()))
            }
            _ => self
                .table
                .get(index - 62)
                .cloned()
                .ok_or(HpackError::Compression),
        }
    }

    /// Decode a complete field block. `max_list` bounds the decoded list
    /// size (names plus values plus 32 per field) and `max_fields` the
    /// number of fields.
    pub(crate) fn decode(
        &mut self,
        block: &[u8],
        max_list: usize,
        max_fields: usize,
    ) -> Result<Vec<Field>, HpackError> {
        let mut fields = Vec::new();
        let mut list_size = 0usize;
        let mut position = 0;
        let mut updates_allowed = true;
        while position < block.len() {
            let byte = block[position];
            let field = if byte & 0x80 != 0 {
                let index = decode_integer(block, &mut position, 7)?;
                self.lookup(index)?
            } else if byte & 0xe0 == 0x20 {
                if !updates_allowed {
                    return Err(HpackError::Compression);
                }
                let size = decode_integer(block, &mut position, 5)?;
                if size > self.setting {
                    return Err(HpackError::Compression);
                }
                self.max_size = size;
                self.evict(size);
                continue;
            } else {
                let (prefix, indexing) = if byte & 0xc0 == 0x40 {
                    (6, true)
                } else {
                    (4, false)
                };
                let index = decode_integer(block, &mut position, prefix)?;
                let remaining = max_list.saturating_sub(list_size);
                let name = if index == 0 {
                    decode_string(block, &mut position, remaining)?
                } else {
                    self.lookup(index)?.0
                };
                let value = decode_string(block, &mut position, remaining)?;
                if indexing {
                    self.insert(name.clone(), value.clone());
                }
                (name, value)
            };
            updates_allowed = false;
            list_size += entry_size(&field.0, &field.1);
            if list_size > max_list || fields.len() >= max_fields {
                return Err(HpackError::TooLarge);
            }
            fields.push(field);
        }
        Ok(fields)
    }
}

/// Fields whose values are never added to a compression table by any
/// intermediary (RFC 7541 §7.1.3).
fn is_sensitive(name: &str) -> bool {
    matches!(name, "authorization" | "proxy-authorization" | "cookie")
}

/// Encode one field block from lower-case names. Stateless: see the
/// module documentation.
pub(crate) fn encode<'a>(fields: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Vec<u8> {
    let mut output = Vec::new();
    for (name, value) in fields {
        let mut name_index = 0;
        let mut full = 0;
        for (index, (static_name, static_value)) in STATIC_TABLE.iter().enumerate() {
            if *static_name == name {
                if name_index == 0 {
                    name_index = index + 1;
                }
                if static_value.as_bytes() == value {
                    full = index + 1;
                    break;
                }
            }
        }
        if full != 0 {
            encode_integer(full, 7, 0x80, &mut output);
            continue;
        }
        let flags = if is_sensitive(name) { 0x10 } else { 0 };
        encode_integer(name_index, 4, flags, &mut output);
        if name_index == 0 {
            encode_string(name.as_bytes(), &mut output);
        }
        encode_string(value, &mut output);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        digits
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn the_code_is_complete_and_prefix_free() {
        // Kraft equality: the lengths describe a complete prefix code.
        let sum: u64 = HUFFMAN_LENGTHS
            .iter()
            .map(|&length| 1u64 << (MAX_CODE_LENGTH - usize::from(length)))
            .sum();
        assert_eq!(sum, 1 << MAX_CODE_LENGTH);
        assert_eq!(HUFFMAN.codes[usize::from(EOS)], 0x3fff_ffff);
        assert_eq!(HUFFMAN.codes[usize::from(b'0')], 0);
        assert_eq!(HUFFMAN.codes[usize::from(b'a')], 0x3);
    }

    /// RFC 7541 Appendix C.4 and C.6 strings.
    #[test]
    fn appendix_c_huffman_strings() {
        let cases = [
            ("www.example.com", "f1e3 c2e5 f23a 6ba0 ab90 f4ff"),
            ("no-cache", "a8eb 1064 9cbf"),
            ("custom-key", "25a8 49e9 5ba9 7d7f"),
            ("custom-value", "25a8 49e9 5bb8 e8b4 bf"),
            ("302", "6402"),
            ("private", "aec3 771a 4b"),
            (
                "Mon, 21 Oct 2013 20:13:21 GMT",
                "d07a be94 1054 d444 a820 0595 040b 8166 e082 a62d 1bff",
            ),
            (
                "https://www.example.com",
                "9d29 ad17 1863 c78f 0b97 c8e9 ae82 ae43 d3",
            ),
        ];
        for (text, coded) in cases {
            let mut output = Vec::new();
            huffman_encode(text.as_bytes(), &mut output);
            assert_eq!(output, hex(coded), "{text}");
            assert_eq!(huffman_length(text.as_bytes()), output.len());
            let mut decoded = Vec::new();
            huffman_decode(&output, usize::MAX, &mut decoded).unwrap();
            assert_eq!(decoded, text.as_bytes());
        }
    }

    #[test]
    fn every_octet_round_trips_and_bad_padding_is_refused() {
        let all: Vec<u8> = (0..=255).collect();
        let mut coded = Vec::new();
        huffman_encode(&all, &mut coded);
        let mut decoded = Vec::new();
        huffman_decode(&coded, usize::MAX, &mut decoded).unwrap();
        assert_eq!(decoded, all);
        // 'a' is 00011; padding with zeros is not the EOS prefix.
        assert_eq!(
            huffman_decode(&[0b0001_1000], 10, &mut Vec::new()),
            Err(HpackError::Compression)
        );
        // A whole byte of padding is more than 7 bits.
        assert_eq!(
            huffman_decode(&[0b0001_1111, 0xff], 10, &mut Vec::new()),
            Err(HpackError::Compression)
        );
        // An encoded EOS.
        assert_eq!(
            huffman_decode(&[0xff, 0xff, 0xff, 0xff], 10, &mut Vec::new()),
            Err(HpackError::Compression)
        );
        assert_eq!(
            huffman_decode(&coded, 3, &mut Vec::new()),
            Err(HpackError::TooLarge)
        );
    }

    /// RFC 7541 Appendix C.1.
    #[test]
    fn integers_with_prefixes() {
        for (value, prefix, bytes) in [
            (10, 5, vec![0x0a]),
            (1337, 5, vec![0x1f, 0x9a, 0x0a]),
            (42, 8, vec![0x2a]),
        ] {
            let mut output = Vec::new();
            encode_integer(value, prefix, 0, &mut output);
            assert_eq!(output, bytes);
            let mut position = 0;
            assert_eq!(decode_integer(&bytes, &mut position, prefix), Ok(value));
            assert_eq!(position, bytes.len());
        }
        let mut position = 0;
        assert_eq!(
            decode_integer(&[0x1f, 0xff, 0xff, 0xff, 0xff, 0x7f], &mut position, 5),
            Err(HpackError::Compression)
        );
        let mut position = 0;
        assert_eq!(
            decode_integer(&[0x1f, 0x9a], &mut position, 5),
            Err(HpackError::Compression)
        );
    }

    fn text(fields: &[Field]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|(name, value)| {
                (
                    String::from_utf8(name.clone()).unwrap(),
                    String::from_utf8(value.clone()).unwrap(),
                )
            })
            .collect()
    }

    /// RFC 7541 Appendix C.6: responses with Huffman coding and eviction
    /// under a 256-byte table.
    #[test]
    fn appendix_c6_responses_with_eviction() {
        let mut decoder = Decoder::new(256);
        let first = decoder
            .decode(
                &hex(
                    "4882 6402 5885 aec3 771a 4b61 96d0 7abe 9410 54d4 44a8 2005 9504 0b81 66e0
                      82a6 2d1b ff6e 919d 29ad 1718 63c7 8f0b 97c8 e9ae 82ae 43d3",
                ),
                usize::MAX,
                100,
            )
            .unwrap();
        assert_eq!(
            text(&first),
            [
                (":status", "302"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
        assert_eq!(decoder.size, 222);
        let second = decoder
            .decode(&hex("4883 640e ffc1 c0bf"), usize::MAX, 100)
            .unwrap();
        assert_eq!(text(&second)[0], (":status".into(), "307".into()));
        assert_eq!(text(&second)[3].1, "https://www.example.com");
        assert_eq!(decoder.size, 222);
        let third = decoder
            .decode(
                &hex(
                    "88c1 6196 d07a be94 1054 d444 a820 0595 040b 8166 e084 a62d 1bff c05a 839b
                      d9ab 77ad 94e7 821d d7f2 e6c7 b335 dfdf cd5b 3960 d5af 2708 7f36 72c1 ab27
                      0fb5 291f 9587 3160 65c0 03ed 4ee5 b106 3d50 07",
                ),
                usize::MAX,
                100,
            )
            .unwrap();
        assert_eq!(text(&third)[0], (":status".into(), "200".into()));
        assert_eq!(text(&third)[4].1, "gzip");
        assert_eq!(
            text(&third)[5].1,
            "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1"
        );
        assert_eq!(decoder.size, 215);
    }

    #[test]
    fn size_updates_limits_and_bad_indexes() {
        let mut decoder = Decoder::new(4096);
        // A size update above the advertised setting.
        assert_eq!(
            decoder.decode(&[0x3f, 0xe2, 0x1f], 1000, 10),
            Err(HpackError::Compression)
        );
        // A size update after a field.
        assert_eq!(
            Decoder::new(4096).decode(&[0x82, 0x20], 1000, 10),
            Err(HpackError::Compression)
        );
        // Index 0 and an index past the tables.
        assert_eq!(
            Decoder::new(4096).decode(&[0x80], 1000, 10),
            Err(HpackError::Compression)
        );
        assert_eq!(
            Decoder::new(4096).decode(&[0xbe], 1000, 10),
            Err(HpackError::Compression)
        );
        // Literal with incremental indexing, then a size update to zero
        // in the next block empties the table.
        let mut decoder = Decoder::new(4096);
        let mut block = vec![0x40];
        encode_string(b"x-a", &mut block);
        encode_string(b"1", &mut block);
        decoder.decode(&block, 1000, 10).unwrap();
        assert_eq!(
            text(&decoder.decode(&[0xbe], 1000, 10).unwrap())[0].0,
            "x-a"
        );
        decoder.decode(&[0x20], 1000, 10).unwrap();
        assert_eq!(
            decoder.decode(&[0xbe], 1000, 10),
            Err(HpackError::Compression)
        );
        // Too many fields and too large a list.
        assert_eq!(
            Decoder::new(4096).decode(&[0x82, 0x82, 0x82], 1000, 2),
            Err(HpackError::TooLarge)
        );
        assert_eq!(
            Decoder::new(4096).decode(&[0x82, 0x82], 50, 10),
            Err(HpackError::TooLarge)
        );
    }

    #[test]
    fn the_encoder_round_trips_and_never_indexes_credentials() {
        let fields: [(&str, &[u8]); 5] = [
            (":method", b"GET"),
            (":path", b"/a?b"),
            (":scheme", b"https"),
            ("cookie", b"secret=1"),
            ("x-custom", b"\x01binary\xff"),
        ];
        let block = encode(fields);
        assert_eq!(block[0], 0x82);
        let decoded = Decoder::new(4096).decode(&block, 4096, 10).unwrap();
        assert_eq!(decoded.len(), 5);
        for ((name, value), (decoded_name, decoded_value)) in fields.iter().zip(&decoded) {
            assert_eq!(name.as_bytes(), decoded_name.as_slice());
            assert_eq!(*value, decoded_value.as_slice());
        }
        // cookie (static index 32) uses the never-indexed form.
        let cookie = block.iter().position(|&byte| byte == 0x1f).unwrap();
        assert_eq!(block[cookie + 1], 32 - 15);
    }
}
