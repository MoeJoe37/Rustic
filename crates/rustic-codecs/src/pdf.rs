//! Bounded, safe-Rust PDF parser and content-stream interpreter (ISO 32000).
//!
//! Parses untrusted PDF documents with explicit limits on input size, object
//! count, page count, nesting depth, decompressed stream bytes, content
//! operations per page and outline items. Stream decompression reuses Rustic's
//! safe-Rust [`crate::inflate::zlib_decompress`] (`FlateDecode`), alongside
//! `ASCIIHexDecode` and `ASCII85Decode`.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;

use rustic_base::CancellationToken;

use crate::inflate::{InflateError, zlib_decompress};

/// Resource bounds enforced while parsing a PDF document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PdfLimits {
    /// Maximum raw input length in bytes.
    pub max_input_bytes: usize,
    /// Maximum number of indirect objects indexed.
    pub max_objects: usize,
    /// Maximum number of pages extracted.
    pub max_pages: usize,
    /// Maximum nesting depth for objects, page trees, references and outlines.
    pub max_depth: usize,
    /// Maximum decompressed bytes per content stream.
    pub max_stream_bytes: usize,
    /// Maximum content-stream operators executed per page.
    pub max_ops_per_page: usize,
    /// Maximum outline (bookmark) entries extracted.
    pub max_outline_items: usize,
}

impl Default for PdfLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * 1024 * 1024,
            max_objects: 100_000,
            max_pages: 5_000,
            max_depth: 64,
            max_stream_bytes: 16 * 1024 * 1024,
            max_ops_per_page: 250_000,
            max_outline_items: 4_096,
        }
    }
}

/// Errors produced when parsing a PDF document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PdfError {
    /// Input exceeds [`PdfLimits::max_input_bytes`].
    InputLimit,
    /// Input does not begin with a valid `%PDF-x.y` header.
    InvalidHeader,
    /// PDF syntax or structure is malformed.
    InvalidSyntax,
    /// Document uses PDF encryption (`/Encrypt`), which is not supported yet.
    UnsupportedEncryption,
    /// Indirect object count exceeds [`PdfLimits::max_objects`].
    ObjectLimit,
    /// Page count exceeds [`PdfLimits::max_pages`].
    PageLimit,
    /// Nesting or reference depth exceeds [`PdfLimits::max_depth`].
    DepthLimit,
    /// A stream exceeds [`PdfLimits::max_stream_bytes`].
    StreamLimit,
    /// A compressed stream failed to decode.
    StreamDecode(InflateError),
    /// A cyclic object reference was detected in the page or outline tree.
    CycleDetected,
    /// Cooperative cancellation was triggered.
    Cancelled,
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputLimit => f.write_str("PDF input exceeds size limit"),
            Self::InvalidHeader => f.write_str("not a valid PDF header"),
            Self::InvalidSyntax => f.write_str("malformed PDF syntax"),
            Self::UnsupportedEncryption => f.write_str("encrypted PDF documents are unsupported"),
            Self::ObjectLimit => f.write_str("PDF object count exceeds limit"),
            Self::PageLimit => f.write_str("PDF page count exceeds limit"),
            Self::DepthLimit => f.write_str("PDF nesting depth exceeds limit"),
            Self::StreamLimit => f.write_str("PDF stream exceeds size limit"),
            Self::StreamDecode(err) => write!(f, "PDF stream decompression failed: {err}"),
            Self::CycleDetected => f.write_str("cyclic reference detected in PDF structure"),
            Self::Cancelled => f.write_str("PDF decoding cancelled"),
        }
    }
}

impl Error for PdfError {}

/// Document metadata extracted from the trailer `/Info` dictionary.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PdfMetadata {
    /// Document title (`/Title`).
    pub title: Option<String>,
    /// Document author (`/Author`).
    pub author: Option<String>,
    /// Document subject (`/Subject`).
    pub subject: Option<String>,
    /// Creating application (`/Creator`).
    pub creator: Option<String>,
    /// PDF producer (`/Producer`).
    pub producer: Option<String>,
}

/// An entry in the document's `/Outlines` bookmark tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PdfOutlineItem {
    /// Display title of the bookmark.
    pub title: String,
    /// Zero-based destination page index, when resolvable.
    pub page_index: Option<usize>,
    /// Nested child bookmarks.
    pub children: Vec<PdfOutlineItem>,
}

/// An RGB color with 8-bit channels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PdfRgb {
    /// Red channel (0..=255).
    pub r: u8,
    /// Green channel (0..=255).
    pub g: u8,
    /// Blue channel (0..=255).
    pub b: u8,
}

impl PdfRgb {
    /// Solid black (`#000000`).
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };

    fn from_unit(r: f64, g: f64, b: f64) -> Self {
        let clamp = |v: f64| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
        Self {
            r: clamp(r),
            g: clamp(g),
            b: clamp(b),
        }
    }

    /// Format as a CSS `#rrggbb` hex string.
    #[must_use]
    pub fn to_css_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// A positioned run of text extracted from a page's content stream.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfTextRun {
    /// Decoded UTF-8 text.
    pub text: String,
    /// Left origin in top-down CSS-like page points (origin at top-left).
    pub x: f64,
    /// Baseline Y coordinate in top-down page points.
    pub y: f64,
    /// Effective font size in points.
    pub font_size: f64,
    /// Fill color at the time the text was painted.
    pub color: PdfRgb,
}

/// A vector rectangle extracted from a page's content stream.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfRectOp {
    /// Top-left X coordinate in top-down page points.
    pub x: f64,
    /// Top-left Y coordinate in top-down page points.
    pub y: f64,
    /// Rectangle width in points.
    pub width: f64,
    /// Rectangle height in points.
    pub height: f64,
    /// Fill color when filled.
    pub fill: Option<PdfRgb>,
    /// Stroke color when stroked.
    pub stroke: Option<PdfRgb>,
    /// Stroke width in points.
    pub line_width: f64,
}

/// A vector line segment extracted from a page's content stream.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfLineOp {
    /// Start X in top-down page points.
    pub x1: f64,
    /// Start Y in top-down page points.
    pub y1: f64,
    /// End X in top-down page points.
    pub x2: f64,
    /// End Y in top-down page points.
    pub y2: f64,
    /// Stroke color.
    pub stroke: PdfRgb,
    /// Stroke width in points.
    pub line_width: f64,
}

/// A single decoded PDF page.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfPage {
    /// Zero-based page index.
    pub index: usize,
    /// Page width in points (from `/CropBox` or `/MediaBox`).
    pub width: f64,
    /// Page height in points (from `/CropBox` or `/MediaBox`).
    pub height: f64,
    /// Page rotation in clockwise degrees (`0`, `90`, `180`, or `270`).
    pub rotation: u16,
    /// Extracted text runs in paint order.
    pub text_runs: Vec<PdfTextRun>,
    /// Extracted vector rectangles in paint order.
    pub rects: Vec<PdfRectOp>,
    /// Extracted vector line segments in paint order.
    pub lines: Vec<PdfLineOp>,
}

impl PdfPage {
    /// Join all text runs on this page into a searchable plain-text string.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (i, run) in self.text_runs.iter().enumerate() {
            if i > 0
                && !out.ends_with(char::is_whitespace)
                && !run.text.starts_with(char::is_whitespace)
            {
                out.push(' ');
            }
            out.push_str(&run.text);
        }
        out
    }
}

/// A case-insensitive text search match inside a [`PdfDocument`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PdfSearchMatch {
    /// Zero-based page index.
    pub page_index: usize,
    /// Index of the matching [`PdfTextRun`] on that page.
    pub run_index: usize,
    /// Matching text run snippet.
    pub snippet: String,
}

/// A parsed PDF document ready for rendering and text search.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfDocument {
    /// Major and minor PDF header version (for example, `(1, 4)`).
    pub version: (u8, u8),
    /// Metadata from `/Info`.
    pub metadata: PdfMetadata,
    /// Document pages in reading order.
    pub pages: Vec<PdfPage>,
    /// Document outline (table of contents / bookmarks).
    pub outlines: Vec<PdfOutlineItem>,
}

/// Returns `true` when `bytes` begins with a PDF `%PDF-` signature within the
/// first 1024 bytes (ISO 32000-1 §7.5.2).
#[must_use]
pub fn sniff_pdf(bytes: &[u8]) -> bool {
    find_pdf_header(bytes).is_some()
}

fn find_pdf_header(bytes: &[u8]) -> Option<(usize, u8, u8)> {
    let window = &bytes[..bytes.len().min(1024)];
    for i in 0..window.len().saturating_sub(7) {
        if &window[i..i + 5] == b"%PDF-" {
            let major = window[i + 5];
            let dot = window[i + 6];
            let minor = window[i + 7];
            if major.is_ascii_digit() && dot == b'.' && minor.is_ascii_digit() {
                return Some((i, major - b'0', minor - b'0'));
            }
        }
    }
    None
}

impl PdfDocument {
    /// Parse a PDF byte slice under `limits` and cooperative `cancellation`.
    pub fn parse(
        bytes: &[u8],
        limits: PdfLimits,
        cancellation: &CancellationToken,
    ) -> Result<Self, PdfError> {
        if cancellation.is_cancelled() {
            return Err(PdfError::Cancelled);
        }
        if bytes.len() > limits.max_input_bytes {
            return Err(PdfError::InputLimit);
        }
        let Some((_, major, minor)) = find_pdf_header(bytes) else {
            return Err(PdfError::InvalidHeader);
        };
        if !(1..=2).contains(&major) {
            return Err(PdfError::InvalidHeader);
        }

        let store = ObjectStore::build(bytes, limits, cancellation)?;
        if store
            .trailer
            .get("Encrypt")
            .is_some_and(|v| !matches!(v, PdfObj::Null))
        {
            return Err(PdfError::UnsupportedEncryption);
        }

        let metadata = store.extract_metadata()?;
        let (pages, page_obj_to_index) = store.extract_pages()?;
        let outlines = store.extract_outlines(&page_obj_to_index)?;

        Ok(Self {
            version: (major, minor),
            metadata,
            pages,
            outlines,
        })
    }

    /// Number of pages in the document.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Case-insensitive substring search across every page's extracted text.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<PdfSearchMatch> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for page in &self.pages {
            for (run_index, run) in page.text_runs.iter().enumerate() {
                if run.text.to_ascii_lowercase().contains(&needle) {
                    matches.push(PdfSearchMatch {
                        page_index: page.index,
                        run_index,
                        snippet: run.text.clone(),
                    });
                }
            }
        }
        matches
    }
}

// ---------------------------------------------------------------------------
// Internal PDF object model and parser
// ---------------------------------------------------------------------------

type ObjId = (u32, u16);

#[derive(Clone, Debug)]
enum PdfObj {
    Null,
    Bool,
    Int(i64),
    Real(f64),
    Name(String),
    Bytes(Vec<u8>),
    Array(Vec<PdfObj>),
    Dict(PdfDict),
    Stream { dict: PdfDict, data: Vec<u8> },
    Ref(ObjId),
}

#[derive(Clone, Debug, Default)]
struct PdfDict {
    entries: Vec<(String, PdfObj)>,
}

impl PdfDict {
    fn get(&self, key: &str) -> Option<&PdfObj> {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    fn insert(&mut self, key: String, value: PdfObj) {
        self.entries.push((key, value));
    }
}

impl PdfObj {
    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Real(f) if f.is_finite() => Some(*f as i64),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Real(f) if f.is_finite() => Some(*f),
            _ => None,
        }
    }

    fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    fn as_dict(&self) -> Option<&PdfDict> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[PdfObj]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    fn as_ref(&self) -> Option<ObjId> {
        match self {
            Self::Ref(id) => Some(*id),
            _ => None,
        }
    }
}

fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

struct Lexer<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_whitespace(b) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while self.pos < self.data.len()
                    && self.data[self.pos] != b'\n'
                    && self.data[self.pos] != b'\r'
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn starts_with(&self, needle: &[u8]) -> bool {
        self.data.get(self.pos..self.pos + needle.len()) == Some(needle)
    }

    fn read_word(&mut self) -> &'a [u8] {
        let start = self.pos;
        while self.pos < self.data.len()
            && !is_pdf_whitespace(self.data[self.pos])
            && !is_pdf_delimiter(self.data[self.pos])
        {
            self.pos += 1;
        }
        &self.data[start..self.pos]
    }

    fn parse_object(&mut self, depth: usize, limits: PdfLimits) -> Result<PdfObj, PdfError> {
        if depth > limits.max_depth {
            return Err(PdfError::DepthLimit);
        }
        self.skip_ws_and_comments();
        let Some(b) = self.peek() else {
            return Err(PdfError::InvalidSyntax);
        };
        match b {
            b'/' => self.parse_name(),
            b'(' => self.parse_literal_string(limits),
            b'<' => {
                if self.starts_with(b"<<") {
                    self.parse_dict_or_stream(depth + 1, limits)
                } else {
                    self.parse_hex_string(limits)
                }
            }
            b'[' => self.parse_array(depth + 1, limits),
            _ => {
                let saved = self.pos;
                let word = self.read_word();
                if word.is_empty() {
                    return Err(PdfError::InvalidSyntax);
                }
                match word {
                    b"null" => Ok(PdfObj::Null),
                    b"true" | b"false" => Ok(PdfObj::Bool),
                    _ => {
                        if let Some(num) = parse_number(word) {
                            // Look ahead for indirect reference `N G R`.
                            if let PdfObj::Int(obj_num) = num {
                                if obj_num >= 0 && obj_num <= i64::from(u32::MAX) {
                                    let after_first = self.pos;
                                    self.skip_ws_and_comments();
                                    let gen_word = self.read_word();
                                    if let Some(PdfObj::Int(gen_num)) = parse_number(gen_word) {
                                        if gen_num >= 0 && gen_num <= i64::from(u16::MAX) {
                                            self.skip_ws_and_comments();
                                            let r_word = self.read_word();
                                            if r_word == b"R" {
                                                return Ok(PdfObj::Ref((
                                                    obj_num as u32,
                                                    gen_num as u16,
                                                )));
                                            }
                                        }
                                    }
                                    self.pos = after_first;
                                }
                            }
                            Ok(num)
                        } else {
                            self.pos = saved;
                            Err(PdfError::InvalidSyntax)
                        }
                    }
                }
            }
        }
    }

    fn parse_name(&mut self) -> Result<PdfObj, PdfError> {
        debug_assert_eq!(self.peek(), Some(b'/'));
        self.pos += 1;
        let mut bytes = Vec::new();
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_whitespace(b) || is_pdf_delimiter(b) {
                break;
            }
            if b == b'#' && self.pos + 2 < self.data.len() {
                if let (Some(hi), Some(lo)) = (
                    hex_nibble(self.data[self.pos + 1]),
                    hex_nibble(self.data[self.pos + 2]),
                ) {
                    bytes.push((hi << 4) | lo);
                    self.pos += 3;
                    continue;
                }
            }
            bytes.push(b);
            self.pos += 1;
        }
        Ok(PdfObj::Name(String::from_utf8_lossy(&bytes).into_owned()))
    }

    fn parse_literal_string(&mut self, limits: PdfLimits) -> Result<PdfObj, PdfError> {
        debug_assert_eq!(self.peek(), Some(b'('));
        self.pos += 1;
        let mut out = Vec::new();
        let mut parens = 1usize;
        while self.pos < self.data.len() {
            if out.len() > limits.max_stream_bytes {
                return Err(PdfError::StreamLimit);
            }
            let b = self.data[self.pos];
            self.pos += 1;
            match b {
                b'(' => {
                    parens += 1;
                    out.push(b'(');
                }
                b')' => {
                    parens -= 1;
                    if parens == 0 {
                        return Ok(PdfObj::Bytes(out));
                    }
                    out.push(b')');
                }
                b'\\' => {
                    if self.pos >= self.data.len() {
                        return Err(PdfError::InvalidSyntax);
                    }
                    let esc = self.data[self.pos];
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' | b')' | b'\\' => out.push(esc),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = u16::from(esc - b'0');
                            for _ in 0..2 {
                                if let Some(d @ b'0'..=b'7') = self.peek() {
                                    val = val * 8 + u16::from(d - b'0');
                                    self.pos += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        Err(PdfError::InvalidSyntax)
    }

    fn parse_hex_string(&mut self, limits: PdfLimits) -> Result<PdfObj, PdfError> {
        debug_assert_eq!(self.peek(), Some(b'<'));
        self.pos += 1;
        let mut out = Vec::new();
        let mut high: Option<u8> = None;
        while self.pos < self.data.len() {
            if out.len() > limits.max_stream_bytes {
                return Err(PdfError::StreamLimit);
            }
            let b = self.data[self.pos];
            self.pos += 1;
            if b == b'>' {
                if let Some(hi) = high {
                    out.push(hi << 4);
                }
                return Ok(PdfObj::Bytes(out));
            }
            if is_pdf_whitespace(b) {
                continue;
            }
            let Some(nibble) = hex_nibble(b) else {
                return Err(PdfError::InvalidSyntax);
            };
            match high.take() {
                None => high = Some(nibble),
                Some(hi) => out.push((hi << 4) | nibble),
            }
        }
        Err(PdfError::InvalidSyntax)
    }

    fn parse_array(&mut self, depth: usize, limits: PdfLimits) -> Result<PdfObj, PdfError> {
        debug_assert_eq!(self.peek(), Some(b'['));
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(PdfObj::Array(items));
            }
            if self.pos >= self.data.len() {
                return Err(PdfError::InvalidSyntax);
            }
            if items.len() >= limits.max_objects {
                return Err(PdfError::ObjectLimit);
            }
            items.push(self.parse_object(depth, limits)?);
        }
    }

    fn parse_dict_or_stream(
        &mut self,
        depth: usize,
        limits: PdfLimits,
    ) -> Result<PdfObj, PdfError> {
        debug_assert!(self.starts_with(b"<<"));
        self.pos += 2;
        let mut dict = PdfDict::default();
        loop {
            self.skip_ws_and_comments();
            if self.starts_with(b">>") {
                self.pos += 2;
                break;
            }
            if self.pos >= self.data.len() {
                return Err(PdfError::InvalidSyntax);
            }
            let PdfObj::Name(key) = self.parse_object(depth, limits)? else {
                return Err(PdfError::InvalidSyntax);
            };
            let value = self.parse_object(depth, limits)?;
            dict.insert(key, value);
        }

        // Check for an immediately following `stream` keyword.
        let after_dict = self.pos;
        self.skip_ws_and_comments();
        if self.starts_with(b"stream")
            && self
                .data
                .get(self.pos + 6)
                .is_some_and(|&b| b == b'\r' || b == b'\n')
        {
            self.pos += 6;
            if self.peek() == Some(b'\r') {
                self.pos += 1;
            }
            if self.peek() == Some(b'\n') {
                self.pos += 1;
            }
            let stream_start = self.pos;
            let explicit_len = dict
                .get("Length")
                .and_then(PdfObj::as_i64)
                .and_then(|n| usize::try_from(n).ok());

            let raw_bytes = if let Some(len) = explicit_len {
                if len > limits.max_stream_bytes {
                    return Err(PdfError::StreamLimit);
                }
                let end = stream_start
                    .checked_add(len)
                    .filter(|&e| e <= self.data.len())
                    .ok_or(PdfError::InvalidSyntax)?;
                self.pos = end;
                &self.data[stream_start..end]
            } else {
                let rel_end = find_subslice(&self.data[stream_start..], b"endstream")
                    .ok_or(PdfError::InvalidSyntax)?;
                let mut end = stream_start + rel_end;
                while end > stream_start
                    && (self.data[end - 1] == b'\n' || self.data[end - 1] == b'\r')
                {
                    end -= 1;
                }
                if end - stream_start > limits.max_stream_bytes {
                    return Err(PdfError::StreamLimit);
                }
                self.pos = stream_start + rel_end;
                &self.data[stream_start..end]
            };

            self.skip_ws_and_comments();
            if self.starts_with(b"endstream") {
                self.pos += 9;
            }
            return Ok(PdfObj::Stream {
                dict,
                data: raw_bytes.to_vec(),
            });
        }

        self.pos = after_dict;
        Ok(PdfObj::Dict(dict))
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_number(word: &[u8]) -> Option<PdfObj> {
    let s = std::str::from_utf8(word).ok()?;
    if s.contains('.') {
        let f = s.parse::<f64>().ok()?;
        f.is_finite().then_some(PdfObj::Real(f))
    } else {
        s.parse::<i64>().ok().map(PdfObj::Int)
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

// ---------------------------------------------------------------------------
// Object store, xref parsing, stream filter decoding
// ---------------------------------------------------------------------------

struct ObjectStore<'a> {
    data: &'a [u8],
    limits: PdfLimits,
    cancellation: &'a CancellationToken,
    offsets: HashMap<ObjId, usize>,
    objects: HashMap<ObjId, PdfObj>,
    trailer: PdfDict,
}

impl<'a> ObjectStore<'a> {
    fn build(
        data: &'a [u8],
        limits: PdfLimits,
        cancellation: &'a CancellationToken,
    ) -> Result<Self, PdfError> {
        let mut store = Self {
            data,
            limits,
            cancellation,
            offsets: HashMap::new(),
            objects: HashMap::new(),
            trailer: PdfDict::default(),
        };

        // Try standard xref chain first, then fall back / supplement with
        // an indirect-object scan for incremental or simplified PDFs.
        let mut parsed_xref = false;
        if let Some(xref_offset) = find_startxref(data) {
            if store.parse_xref_chain(xref_offset).is_ok() {
                parsed_xref = true;
            }
        }
        if !parsed_xref || store.trailer.get("Root").is_none() {
            store.scan_indirect_objects()?;
        }
        if store.offsets.is_empty() && store.objects.is_empty() {
            return Err(PdfError::InvalidSyntax);
        }

        // Parse indexed objects up front (bounded by max_objects).
        let ids: Vec<(ObjId, usize)> = store.offsets.iter().map(|(&k, &v)| (k, v)).collect();
        for (id, offset) in ids {
            if store.cancellation.is_cancelled() {
                return Err(PdfError::Cancelled);
            }
            if let Ok(obj) = parse_indirect_object_at(data, offset, limits) {
                store.objects.insert(id, obj);
            }
        }

        // If the trailer had no /Root, search parsed dicts for `/Type /Catalog`.
        if store.trailer.get("Root").is_none() {
            for (&id, obj) in &store.objects {
                if let Some(dict) = obj.as_dict() {
                    if dict.get("Type").and_then(PdfObj::as_name) == Some("Catalog") {
                        store.trailer.insert("Root".to_owned(), PdfObj::Ref(id));
                        break;
                    }
                }
            }
        }

        Ok(store)
    }

    fn parse_xref_chain(&mut self, mut offset: usize) -> Result<(), PdfError> {
        let mut visited = HashSet::new();
        for _ in 0..self.limits.max_depth {
            if self.cancellation.is_cancelled() {
                return Err(PdfError::Cancelled);
            }
            if !visited.insert(offset) {
                return Err(PdfError::CycleDetected);
            }
            if offset >= self.data.len() {
                return Err(PdfError::InvalidSyntax);
            }
            let mut lex = Lexer::new(self.data, offset);
            lex.skip_ws_and_comments();
            if !lex.starts_with(b"xref") {
                return Err(PdfError::InvalidSyntax);
            }
            lex.pos += 4;
            loop {
                lex.skip_ws_and_comments();
                if lex.starts_with(b"trailer") {
                    lex.pos += 7;
                    break;
                }
                let first_obj = match lex.parse_object(0, self.limits)? {
                    PdfObj::Int(n) if n >= 0 && n <= i64::from(u32::MAX) => n as u32,
                    _ => return Err(PdfError::InvalidSyntax),
                };
                let count = match lex.parse_object(0, self.limits)? {
                    PdfObj::Int(n) if n >= 0 => {
                        usize::try_from(n).map_err(|_| PdfError::ObjectLimit)?
                    }
                    _ => return Err(PdfError::InvalidSyntax),
                };
                if self.offsets.len().saturating_add(count) > self.limits.max_objects {
                    return Err(PdfError::ObjectLimit);
                }
                for i in 0..count {
                    lex.skip_ws_and_comments();
                    let off_word = lex.read_word();
                    lex.skip_ws_and_comments();
                    let gen_word = lex.read_word();
                    lex.skip_ws_and_comments();
                    let flag_word = lex.read_word();
                    if flag_word == b"n" {
                        let obj_off = std::str::from_utf8(off_word)
                            .ok()
                            .and_then(|s| s.parse::<usize>().ok())
                            .ok_or(PdfError::InvalidSyntax)?;
                        let gen_num = std::str::from_utf8(gen_word)
                            .ok()
                            .and_then(|s| s.parse::<u16>().ok())
                            .ok_or(PdfError::InvalidSyntax)?;
                        let obj_num = first_obj
                            .checked_add(i as u32)
                            .ok_or(PdfError::ObjectLimit)?;
                        // Newer xref entries take precedence over /Prev entries.
                        self.offsets.entry((obj_num, gen_num)).or_insert(obj_off);
                    }
                }
            }

            let PdfObj::Dict(trailer) = lex.parse_object(0, self.limits)? else {
                return Err(PdfError::InvalidSyntax);
            };
            let prev = trailer
                .get("Prev")
                .and_then(PdfObj::as_i64)
                .and_then(|n| usize::try_from(n).ok());
            // Keep first-seen trailer entries (latest revision wins).
            for (k, v) in trailer.entries {
                if self.trailer.get(&k).is_none() {
                    self.trailer.insert(k, v);
                }
            }
            match prev {
                Some(prev_off) => offset = prev_off,
                None => return Ok(()),
            }
        }
        Err(PdfError::DepthLimit)
    }

    fn scan_indirect_objects(&mut self) -> Result<(), PdfError> {
        let mut pos = 0usize;
        while pos < self.data.len() {
            if self.cancellation.is_cancelled() {
                return Err(PdfError::Cancelled);
            }
            if let Some((id, obj_pos, next_pos)) = match_obj_header(self.data, pos) {
                if self.offsets.len() >= self.limits.max_objects {
                    return Err(PdfError::ObjectLimit);
                }
                self.offsets.insert(id, obj_pos);
                pos = next_pos;
            } else {
                pos += 1;
            }
        }
        // Also scan for the last `trailer << ... >>` dictionary if present.
        if let Some(tpos) = rfind_subslice(self.data, b"trailer") {
            let mut lex = Lexer::new(self.data, tpos + 7);
            if let Ok(PdfObj::Dict(dict)) = lex.parse_object(0, self.limits) {
                for (k, v) in dict.entries {
                    if self.trailer.get(&k).is_none() {
                        self.trailer.insert(k, v);
                    }
                }
            }
        }
        Ok(())
    }

    fn resolve<'b>(&'b self, obj: &'b PdfObj) -> Result<&'b PdfObj, PdfError> {
        let mut current = obj;
        let mut seen = HashSet::new();
        for _ in 0..self.limits.max_depth {
            if let PdfObj::Ref(id) = current {
                if !seen.insert(*id) {
                    return Err(PdfError::CycleDetected);
                }
                current = self.objects.get(id).ok_or(PdfError::InvalidSyntax)?;
            } else {
                return Ok(current);
            }
        }
        Err(PdfError::DepthLimit)
    }

    fn decode_stream(&self, dict: &PdfDict, raw: &[u8]) -> Result<Vec<u8>, PdfError> {
        let mut filters = Vec::new();
        if let Some(filter_obj) = dict.get("Filter") {
            let resolved = self.resolve(filter_obj)?;
            match resolved {
                PdfObj::Name(name) => filters.push(name.as_str()),
                PdfObj::Array(arr) => {
                    for item in arr {
                        if let Some(name) = self.resolve(item)?.as_name() {
                            filters.push(name);
                        }
                    }
                }
                _ => {}
            }
        }

        let mut buf = raw.to_vec();
        for filter in filters {
            if self.cancellation.is_cancelled() {
                return Err(PdfError::Cancelled);
            }
            buf = match filter {
                "FlateDecode" | "Fl" => {
                    zlib_decompress(&buf, self.limits.max_stream_bytes, self.cancellation)
                        .map_err(PdfError::StreamDecode)?
                }
                "ASCIIHexDecode" | "AHx" => decode_ascii_hex(&buf, self.limits.max_stream_bytes)?,
                "ASCII85Decode" | "A85" => decode_ascii85(&buf, self.limits.max_stream_bytes)?,
                _ => return Err(PdfError::InvalidSyntax),
            };
        }
        Ok(buf)
    }

    fn extract_metadata(&self) -> Result<PdfMetadata, PdfError> {
        let Some(info_obj) = self.trailer.get("Info") else {
            return Ok(PdfMetadata::default());
        };
        let Ok(resolved) = self.resolve(info_obj) else {
            return Ok(PdfMetadata::default());
        };
        let Some(dict) = resolved.as_dict() else {
            return Ok(PdfMetadata::default());
        };
        let field = |name: &str| -> Option<String> {
            let val = dict.get(name)?;
            let resolved = self.resolve(val).ok()?;
            resolved.as_bytes().map(decode_pdf_text_string)
        };
        Ok(PdfMetadata {
            title: field("Title"),
            author: field("Author"),
            subject: field("Subject"),
            creator: field("Creator"),
            producer: field("Producer"),
        })
    }

    fn extract_pages(&self) -> Result<(Vec<PdfPage>, HashMap<ObjId, usize>), PdfError> {
        let root_obj = self.trailer.get("Root").ok_or(PdfError::InvalidSyntax)?;
        let catalog = self
            .resolve(root_obj)?
            .as_dict()
            .ok_or(PdfError::InvalidSyntax)?;
        let pages_ref = catalog.get("Pages").ok_or(PdfError::InvalidSyntax)?;

        #[derive(Clone, Copy)]
        struct Inherited {
            media_box: [f64; 4],
            crop_box: Option<[f64; 4]>,
            rotation: u16,
        }

        let default_inherited = Inherited {
            media_box: [0.0, 0.0, 612.0, 792.0],
            crop_box: None,
            rotation: 0,
        };

        enum Frame<'b> {
            Node {
                id: Option<ObjId>,
                obj: &'b PdfObj,
                inherited: Inherited,
                depth: usize,
            },
            Exit(ObjId),
        }

        let mut stack = vec![Frame::Node {
            id: pages_ref.as_ref(),
            obj: pages_ref,
            inherited: default_inherited,
            depth: 0,
        }];
        let mut active_path: HashSet<ObjId> = HashSet::new();
        let mut pages = Vec::new();
        let mut page_map = HashMap::new();

        while let Some(frame) = stack.pop() {
            if self.cancellation.is_cancelled() {
                return Err(PdfError::Cancelled);
            }
            match frame {
                Frame::Exit(id) => {
                    active_path.remove(&id);
                }
                Frame::Node {
                    id,
                    obj,
                    mut inherited,
                    depth,
                } => {
                    if depth > self.limits.max_depth {
                        return Err(PdfError::DepthLimit);
                    }
                    if let Some(obj_id) = id {
                        if !active_path.insert(obj_id) {
                            return Err(PdfError::CycleDetected);
                        }
                        stack.push(Frame::Exit(obj_id));
                    }
                    let dict = self
                        .resolve(obj)?
                        .as_dict()
                        .ok_or(PdfError::InvalidSyntax)?;
                    if let Some(mb) = self.read_rect(dict.get("MediaBox"))? {
                        inherited.media_box = mb;
                    }
                    if let Some(cb) = self.read_rect(dict.get("CropBox"))? {
                        inherited.crop_box = Some(cb);
                    }
                    if let Some(rot_obj) = dict.get("Rotate") {
                        if let Some(deg) = self.resolve(rot_obj)?.as_i64() {
                            inherited.rotation = normalize_rotation(deg);
                        }
                    }

                    let node_type = dict
                        .get("Type")
                        .and_then(|v| self.resolve(v).ok())
                        .and_then(PdfObj::as_name);

                    if node_type == Some("Pages") || dict.get("Kids").is_some() {
                        let kids = dict
                            .get("Kids")
                            .ok_or(PdfError::InvalidSyntax)
                            .and_then(|v| self.resolve(v))?
                            .as_array()
                            .ok_or(PdfError::InvalidSyntax)?;
                        for kid in kids.iter().rev() {
                            stack.push(Frame::Node {
                                id: kid.as_ref(),
                                obj: kid,
                                inherited,
                                depth: depth + 1,
                            });
                        }
                    } else {
                        if pages.len() >= self.limits.max_pages {
                            return Err(PdfError::PageLimit);
                        }
                        let page_index = pages.len();
                        if let Some(obj_id) = id {
                            page_map.insert(obj_id, page_index);
                        }
                        let box_rect = inherited.crop_box.unwrap_or(inherited.media_box);
                        let width = (box_rect[2] - box_rect[0]).abs().max(1.0);
                        let height = (box_rect[3] - box_rect[1]).abs().max(1.0);
                        let stream_bytes = self.collect_page_contents(dict)?;
                        let interpreted = interpret_content_stream(
                            &stream_bytes,
                            box_rect,
                            self.limits,
                            self.cancellation,
                        )?;
                        pages.push(PdfPage {
                            index: page_index,
                            width,
                            height,
                            rotation: inherited.rotation,
                            text_runs: interpreted.text_runs,
                            rects: interpreted.rects,
                            lines: interpreted.lines,
                        });
                    }
                }
            }
        }

        Ok((pages, page_map))
    }

    fn read_rect(&self, obj: Option<&PdfObj>) -> Result<Option<[f64; 4]>, PdfError> {
        let Some(obj) = obj else {
            return Ok(None);
        };
        let resolved = self.resolve(obj)?;
        let Some(arr) = resolved.as_array() else {
            return Ok(None);
        };
        if arr.len() != 4 {
            return Ok(None);
        }
        let mut rect = [0.0; 4];
        for (slot, item) in rect.iter_mut().zip(arr.iter()) {
            let val = self
                .resolve(item)?
                .as_f64()
                .ok_or(PdfError::InvalidSyntax)?;
            *slot = val;
        }
        Ok(Some(rect))
    }

    fn collect_page_contents(&self, page_dict: &PdfDict) -> Result<Vec<u8>, PdfError> {
        let Some(contents_obj) = page_dict.get("Contents") else {
            return Ok(Vec::new());
        };
        let resolved = self.resolve(contents_obj)?;
        let mut combined = Vec::new();
        match resolved {
            PdfObj::Stream { dict, data } => {
                let decoded = self.decode_stream(dict, data)?;
                combined.extend_from_slice(&decoded);
            }
            PdfObj::Array(arr) => {
                for item in arr {
                    let resolved_item = self.resolve(item)?;
                    if let PdfObj::Stream { dict, data } = resolved_item {
                        let decoded = self.decode_stream(dict, data)?;
                        if combined.len().saturating_add(decoded.len() + 1)
                            > self.limits.max_stream_bytes
                        {
                            return Err(PdfError::StreamLimit);
                        }
                        if !combined.is_empty() {
                            combined.push(b'\n');
                        }
                        combined.extend_from_slice(&decoded);
                    }
                }
            }
            _ => {}
        }
        Ok(combined)
    }

    fn extract_outlines(
        &self,
        page_map: &HashMap<ObjId, usize>,
    ) -> Result<Vec<PdfOutlineItem>, PdfError> {
        let Some(root_obj) = self.trailer.get("Root") else {
            return Ok(Vec::new());
        };
        let Some(catalog) = self.resolve(root_obj)?.as_dict() else {
            return Ok(Vec::new());
        };
        let Some(outlines_obj) = catalog.get("Outlines") else {
            return Ok(Vec::new());
        };
        let Ok(outlines_resolved) = self.resolve(outlines_obj) else {
            return Ok(Vec::new());
        };
        let Some(outlines_dict) = outlines_resolved.as_dict() else {
            return Ok(Vec::new());
        };
        let Some(first) = outlines_dict.get("First") else {
            return Ok(Vec::new());
        };

        let mut visited = HashSet::new();
        let mut count = 0usize;
        self.walk_outline_siblings(first, 0, &mut visited, &mut count, page_map)
    }

    fn walk_outline_siblings(
        &self,
        start: &PdfObj,
        depth: usize,
        visited: &mut HashSet<ObjId>,
        count: &mut usize,
        page_map: &HashMap<ObjId, usize>,
    ) -> Result<Vec<PdfOutlineItem>, PdfError> {
        if depth > self.limits.max_depth {
            return Err(PdfError::DepthLimit);
        }
        let mut items = Vec::new();
        let mut cursor = Some(start);
        while let Some(node_ref) = cursor {
            if *count >= self.limits.max_outline_items {
                break;
            }
            if let Some(id) = node_ref.as_ref() {
                if !visited.insert(id) {
                    return Err(PdfError::CycleDetected);
                }
            }
            let Ok(resolved) = self.resolve(node_ref) else {
                break;
            };
            let Some(dict) = resolved.as_dict() else {
                break;
            };
            let title = dict
                .get("Title")
                .and_then(|v| self.resolve(v).ok())
                .and_then(PdfObj::as_bytes)
                .map(decode_pdf_text_string)
                .unwrap_or_default();
            let page_index = self.resolve_outline_page(dict, page_map);
            *count += 1;
            let children = match dict.get("First") {
                Some(child) => {
                    self.walk_outline_siblings(child, depth + 1, visited, count, page_map)?
                }
                None => Vec::new(),
            };
            items.push(PdfOutlineItem {
                title,
                page_index,
                children,
            });
            cursor = dict.get("Next");
        }
        Ok(items)
    }

    fn resolve_outline_page(
        &self,
        dict: &PdfDict,
        page_map: &HashMap<ObjId, usize>,
    ) -> Option<usize> {
        let dest = dict.get("Dest").or_else(|| {
            let action = dict.get("A").and_then(|a| self.resolve(a).ok())?;
            action.as_dict()?.get("D")
        })?;
        let resolved = self.resolve(dest).ok()?;
        let arr = resolved.as_array()?;
        let page_ref = arr.first()?.as_ref()?;
        page_map.get(&page_ref).copied()
    }
}

fn find_startxref(data: &[u8]) -> Option<usize> {
    let tail_start = data.len().saturating_sub(2048);
    let tail = &data[tail_start..];
    let rel = rfind_subslice(tail, b"startxref")?;
    let mut lex = Lexer::new(data, tail_start + rel + 9);
    lex.skip_ws_and_comments();
    let word = lex.read_word();
    std::str::from_utf8(word).ok()?.parse::<usize>().ok()
}

fn match_obj_header(data: &[u8], pos: usize) -> Option<(ObjId, usize, usize)> {
    // Require start-of-file or preceding delimiter/whitespace so we don't match mid-number.
    if pos > 0 && !is_pdf_whitespace(data[pos - 1]) && !is_pdf_delimiter(data[pos - 1]) {
        return None;
    }
    if !data[pos].is_ascii_digit() {
        return None;
    }
    let mut lex = Lexer::new(data, pos);
    let num_word = lex.read_word();
    let obj_num = std::str::from_utf8(num_word).ok()?.parse::<u32>().ok()?;
    lex.skip_ws_and_comments();
    let gen_word = lex.read_word();
    let gen_num = std::str::from_utf8(gen_word).ok()?.parse::<u16>().ok()?;
    lex.skip_ws_and_comments();
    let kw = lex.read_word();
    if kw == b"obj" {
        Some(((obj_num, gen_num), pos, lex.pos))
    } else {
        None
    }
}

fn parse_indirect_object_at(
    data: &[u8],
    offset: usize,
    limits: PdfLimits,
) -> Result<PdfObj, PdfError> {
    if offset >= data.len() {
        return Err(PdfError::InvalidSyntax);
    }
    let mut lex = Lexer::new(data, offset);
    lex.skip_ws_and_comments();
    let _obj_num = lex.read_word();
    lex.skip_ws_and_comments();
    let _gen_num = lex.read_word();
    lex.skip_ws_and_comments();
    if lex.read_word() != b"obj" {
        return Err(PdfError::InvalidSyntax);
    }
    lex.parse_object(0, limits)
}

fn normalize_rotation(deg: i64) -> u16 {
    match deg.rem_euclid(360) {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

fn decode_ascii_hex(input: &[u8], max_bytes: usize) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    let mut high: Option<u8> = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        if is_pdf_whitespace(b) {
            continue;
        }
        let nibble = hex_nibble(b).ok_or(PdfError::InvalidSyntax)?;
        match high.take() {
            None => high = Some(nibble),
            Some(hi) => {
                if out.len() >= max_bytes {
                    return Err(PdfError::StreamLimit);
                }
                out.push((hi << 4) | nibble);
            }
        }
    }
    if let Some(hi) = high {
        if out.len() >= max_bytes {
            return Err(PdfError::StreamLimit);
        }
        out.push(hi << 4);
    }
    Ok(out)
}

fn decode_ascii85(input: &[u8], max_bytes: usize) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    let mut group = [0u8; 5];
    let mut count = 0usize;
    let mut i = 0usize;
    while i < input.len() {
        let b = input[i];
        i += 1;
        if is_pdf_whitespace(b) {
            continue;
        }
        if b == b'~' {
            if i < input.len() && input[i] == b'>' {
                break;
            }
            return Err(PdfError::InvalidSyntax);
        }
        if b == b'z' {
            if count != 0 {
                return Err(PdfError::InvalidSyntax);
            }
            if out.len().saturating_add(4) > max_bytes {
                return Err(PdfError::StreamLimit);
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return Err(PdfError::InvalidSyntax);
        }
        group[count] = b - b'!';
        count += 1;
        if count == 5 {
            let val = decode_a85_group(&group)?;
            if out.len().saturating_add(4) > max_bytes {
                return Err(PdfError::StreamLimit);
            }
            out.extend_from_slice(&val.to_be_bytes());
            count = 0;
        }
    }
    if count == 1 {
        return Err(PdfError::InvalidSyntax);
    }
    if count > 1 {
        for slot in &mut group[count..5] {
            *slot = 84;
        }
        let val = decode_a85_group(&group)?;
        let bytes = val.to_be_bytes();
        let take = count - 1;
        if out.len().saturating_add(take) > max_bytes {
            return Err(PdfError::StreamLimit);
        }
        out.extend_from_slice(&bytes[..take]);
    }
    Ok(out)
}

fn decode_a85_group(group: &[u8; 5]) -> Result<u32, PdfError> {
    let mut acc = 0u64;
    for &digit in group {
        acc = acc * 85 + u64::from(digit);
    }
    u32::try_from(acc).map_err(|_| PdfError::InvalidSyntax)
}

/// Decode a PDF text string (UTF-16BE with BOM `FE FF`, or WinAnsi/Latin-1).
fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    bytes.iter().map(|&b| decode_winansi_byte(b)).collect()
}

fn decode_winansi_byte(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        other => char::from(other),
    }
}

// ---------------------------------------------------------------------------
// Content stream interpreter
// ---------------------------------------------------------------------------

struct InterpretedPage {
    text_runs: Vec<PdfTextRun>,
    rects: Vec<PdfRectOp>,
    lines: Vec<PdfLineOp>,
}

#[derive(Clone, Copy)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn multiply(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            e: self.e * other.a + self.f * other.c + other.e,
            f: self.e * other.b + self.f * other.d + other.f,
        }
    }

    fn transform_point(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn scale_y(self) -> f64 {
        (self.c * self.c + self.d * self.d).sqrt().max(0.01)
    }
}

#[derive(Clone, Copy)]
struct GraphicsState {
    ctm: Matrix,
    fill_color: PdfRgb,
    stroke_color: PdfRgb,
    line_width: f64,
    font_size: f64,
    leading: f64,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            fill_color: PdfRgb::BLACK,
            stroke_color: PdfRgb::BLACK,
            line_width: 1.0,
            font_size: 12.0,
            leading: 0.0,
        }
    }
}

enum PendingPath {
    Rect(f64, f64, f64, f64),
    Line(f64, f64, f64, f64),
}

fn interpret_content_stream(
    stream: &[u8],
    page_box: [f64; 4],
    limits: PdfLimits,
    cancellation: &CancellationToken,
) -> Result<InterpretedPage, PdfError> {
    let box_min_x = page_box[0].min(page_box[2]);
    let box_max_y = page_box[1].max(page_box[3]);

    let to_top_down = |x: f64, y: f64| -> (f64, f64) { (x - box_min_x, box_max_y - y) };

    let mut lex = Lexer::new(stream, 0);
    let mut operands: Vec<PdfObj> = Vec::new();
    let mut state = GraphicsState::default();
    let mut stack: Vec<GraphicsState> = Vec::new();
    let mut text_matrix = Matrix::IDENTITY;
    let mut line_matrix = Matrix::IDENTITY;
    let mut in_text = false;
    let mut pending_paths: Vec<PendingPath> = Vec::new();
    let mut current_point: Option<(f64, f64)> = None;
    let mut subpath_start: Option<(f64, f64)> = None;

    let mut out = InterpretedPage {
        text_runs: Vec::new(),
        rects: Vec::new(),
        lines: Vec::new(),
    };

    let mut ops = 0usize;
    loop {
        if cancellation.is_cancelled() {
            return Err(PdfError::Cancelled);
        }
        lex.skip_ws_and_comments();
        let Some(b) = lex.peek() else {
            break;
        };
        if matches!(b, b'/' | b'(' | b'<' | b'[') {
            if operands.len() < 1024 {
                operands.push(lex.parse_object(0, limits)?);
            } else {
                let _ = lex.parse_object(0, limits)?;
            }
            continue;
        }
        let word = lex.read_word();
        if word.is_empty() {
            lex.pos += 1;
            continue;
        }
        if let Some(num) = parse_number(word) {
            if operands.len() < 1024 {
                operands.push(num);
            }
            continue;
        }
        match word {
            b"true" | b"false" => {
                operands.push(PdfObj::Bool);
                continue;
            }
            b"null" => {
                operands.push(PdfObj::Null);
                continue;
            }
            _ => {}
        }

        ops += 1;
        if ops > limits.max_ops_per_page {
            break;
        }

        let op = std::str::from_utf8(word).unwrap_or("");
        match op {
            "q" => {
                if stack.len() < limits.max_depth {
                    stack.push(state);
                }
            }
            "Q" => {
                if let Some(prev) = stack.pop() {
                    state = prev;
                }
            }
            "cm" => {
                if let Some([a, b, c, d, e, f]) = pop_f64s::<6>(&operands) {
                    let m = Matrix { a, b, c, d, e, f };
                    state.ctm = m.multiply(state.ctm);
                }
            }
            "rg" => {
                if let Some([r, g, b]) = pop_f64s::<3>(&operands) {
                    state.fill_color = PdfRgb::from_unit(r, g, b);
                }
            }
            "RG" => {
                if let Some([r, g, b]) = pop_f64s::<3>(&operands) {
                    state.stroke_color = PdfRgb::from_unit(r, g, b);
                }
            }
            "g" => {
                if let Some([gray]) = pop_f64s::<1>(&operands) {
                    state.fill_color = PdfRgb::from_unit(gray, gray, gray);
                }
            }
            "G" => {
                if let Some([gray]) = pop_f64s::<1>(&operands) {
                    state.stroke_color = PdfRgb::from_unit(gray, gray, gray);
                }
            }
            "k" => {
                if let Some([c, m, y, k]) = pop_f64s::<4>(&operands) {
                    state.fill_color = cmyk_to_rgb(c, m, y, k);
                }
            }
            "K" => {
                if let Some([c, m, y, k]) = pop_f64s::<4>(&operands) {
                    state.stroke_color = cmyk_to_rgb(c, m, y, k);
                }
            }
            "w" => {
                if let Some([w]) = pop_f64s::<1>(&operands) {
                    state.line_width = w.abs().max(0.25);
                }
            }
            "BT" => {
                in_text = true;
                text_matrix = Matrix::IDENTITY;
                line_matrix = Matrix::IDENTITY;
            }
            "ET" => {
                in_text = false;
            }
            "Tf" => {
                if operands.len() >= 2 {
                    if let Some(size) = operands[operands.len() - 1].as_f64() {
                        state.font_size = size.abs().max(1.0);
                    }
                }
            }
            "TL" => {
                if let Some([leading]) = pop_f64s::<1>(&operands) {
                    state.leading = leading;
                }
            }
            "Td" => {
                if let Some([tx, ty]) = pop_f64s::<2>(&operands) {
                    let tr = Matrix {
                        a: 1.0,
                        b: 0.0,
                        c: 0.0,
                        d: 1.0,
                        e: tx,
                        f: ty,
                    };
                    line_matrix = tr.multiply(line_matrix);
                    text_matrix = line_matrix;
                }
            }
            "TD" => {
                if let Some([tx, ty]) = pop_f64s::<2>(&operands) {
                    state.leading = -ty;
                    let tr = Matrix {
                        a: 1.0,
                        b: 0.0,
                        c: 0.0,
                        d: 1.0,
                        e: tx,
                        f: ty,
                    };
                    line_matrix = tr.multiply(line_matrix);
                    text_matrix = line_matrix;
                }
            }
            "Tm" => {
                if let Some([a, b, c, d, e, f]) = pop_f64s::<6>(&operands) {
                    let m = Matrix { a, b, c, d, e, f };
                    text_matrix = m;
                    line_matrix = m;
                }
            }
            "T*" => {
                let tr = Matrix {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: 0.0,
                    f: -state.leading,
                };
                line_matrix = tr.multiply(line_matrix);
                text_matrix = line_matrix;
            }
            "Tj" | "'" | "\"" => {
                if op == "'" || op == "\"" {
                    let tr = Matrix {
                        a: 1.0,
                        b: 0.0,
                        c: 0.0,
                        d: 1.0,
                        e: 0.0,
                        f: -state.leading,
                    };
                    line_matrix = tr.multiply(line_matrix);
                    text_matrix = line_matrix;
                }
                if in_text {
                    if let Some(bytes) = operands.last().and_then(PdfObj::as_bytes) {
                        let text = decode_pdf_text_string(bytes);
                        if !text.is_empty() {
                            let combined = text_matrix.multiply(state.ctm);
                            let (px, py) = combined.transform_point(0.0, 0.0);
                            let (x, y) = to_top_down(px, py);
                            let eff_size = (state.font_size * combined.scale_y()).clamp(4.0, 240.0);
                            out.text_runs.push(PdfTextRun {
                                text,
                                x,
                                y,
                                font_size: eff_size,
                                color: state.fill_color,
                            });
                        }
                    }
                }
            }
            "TJ" => {
                if in_text {
                    if let Some(arr) = operands.last().and_then(PdfObj::as_array) {
                        let mut text = String::new();
                        for item in arr {
                            match item {
                                PdfObj::Bytes(b) => text.push_str(&decode_pdf_text_string(b)),
                                PdfObj::Int(n) if *n <= -180 => text.push(' '),
                                PdfObj::Real(f) if *f <= -180.0 => text.push(' '),
                                _ => {}
                            }
                        }
                        if !text.is_empty() {
                            let combined = text_matrix.multiply(state.ctm);
                            let (px, py) = combined.transform_point(0.0, 0.0);
                            let (x, y) = to_top_down(px, py);
                            let eff_size = (state.font_size * combined.scale_y()).clamp(4.0, 240.0);
                            out.text_runs.push(PdfTextRun {
                                text,
                                x,
                                y,
                                font_size: eff_size,
                                color: state.fill_color,
                            });
                        }
                    }
                }
            }
            "re" => {
                if let Some([rx, ry, rw, rh]) = pop_f64s::<4>(&operands) {
                    let (x0, y0) = state.ctm.transform_point(rx, ry);
                    let (x1, y1) = state.ctm.transform_point(rx + rw, ry + rh);
                    let (tx0, ty0) = to_top_down(x0, y0);
                    let (tx1, ty1) = to_top_down(x1, y1);
                    pending_paths.push(PendingPath::Rect(
                        tx0.min(tx1),
                        ty0.min(ty1),
                        (tx1 - tx0).abs(),
                        (ty1 - ty0).abs(),
                    ));
                }
            }
            "m" => {
                if let Some([mx, my]) = pop_f64s::<2>(&operands) {
                    let (px, py) = state.ctm.transform_point(mx, my);
                    let pt = to_top_down(px, py);
                    current_point = Some(pt);
                    subpath_start = Some(pt);
                }
            }
            "l" => {
                if let Some([lx, ly]) = pop_f64s::<2>(&operands) {
                    let (px, py) = state.ctm.transform_point(lx, ly);
                    let next = to_top_down(px, py);
                    if let Some((x1, y1)) = current_point {
                        pending_paths.push(PendingPath::Line(x1, y1, next.0, next.1));
                    }
                    current_point = Some(next);
                }
            }
            "h" => {
                if let (Some((x1, y1)), Some((sx, sy))) = (current_point, subpath_start) {
                    pending_paths.push(PendingPath::Line(x1, y1, sx, sy));
                    current_point = Some((sx, sy));
                }
            }
            "f" | "F" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*" | "n" => {
                let do_fill = matches!(op, "f" | "F" | "f*" | "B" | "B*" | "b" | "b*");
                let do_stroke = matches!(op, "S" | "s" | "B" | "B*" | "b" | "b*");
                for path in pending_paths.drain(..) {
                    match path {
                        PendingPath::Rect(x, y, width, height) => {
                            if do_fill || do_stroke {
                                out.rects.push(PdfRectOp {
                                    x,
                                    y,
                                    width,
                                    height,
                                    fill: do_fill.then_some(state.fill_color),
                                    stroke: do_stroke.then_some(state.stroke_color),
                                    line_width: state.line_width,
                                });
                            }
                        }
                        PendingPath::Line(x1, y1, x2, y2) => {
                            if do_stroke {
                                out.lines.push(PdfLineOp {
                                    x1,
                                    y1,
                                    x2,
                                    y2,
                                    stroke: state.stroke_color,
                                    line_width: state.line_width,
                                });
                            }
                        }
                    }
                }
                current_point = None;
                subpath_start = None;
            }
            _ => {}
        }

        operands.clear();
    }

    Ok(out)
}

fn pop_f64s<const N: usize>(operands: &[PdfObj]) -> Option<[f64; N]> {
    if operands.len() < N {
        return None;
    }
    let slice = &operands[operands.len() - N..];
    let mut out = [0.0; N];
    for (slot, obj) in out.iter_mut().zip(slice.iter()) {
        *slot = obj.as_f64()?;
    }
    Some(out)
}

fn cmyk_to_rgb(c: f64, m: f64, y: f64, k: f64) -> PdfRgb {
    let r = (1.0 - c) * (1.0 - k);
    let g = (1.0 - m) * (1.0 - k);
    let b = (1.0 - y) * (1.0 - k);
    PdfRgb::from_unit(r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_detects_pdf_magic() {
        assert!(sniff_pdf(b"%PDF-1.7\n"));
        assert!(sniff_pdf(b"   %PDF-2.0\r\n"));
        assert!(!sniff_pdf(b"<!doctype html>"));
        assert!(!sniff_pdf(b"%PDF-"));
    }

    #[test]
    fn ascii_hex_and_ascii85_decode() {
        assert_eq!(decode_ascii_hex(b"48 65 6C 6C 6F>", 64).unwrap(), b"Hello");
        // "Man " in ASCII85 is "9jqo^".
        assert_eq!(decode_ascii85(b"9jqo^~>", 64).unwrap(), b"Man ");
        assert_eq!(decode_ascii85(b"z~>", 64).unwrap(), &[0, 0, 0, 0]);
    }
}
