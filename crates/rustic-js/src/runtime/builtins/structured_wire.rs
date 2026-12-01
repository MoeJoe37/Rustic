//! Canonical, bounded, endian-safe binary wire codec for [`Serialized`].
//!
//! Used by persistent storage (IndexedDB) and cross-agent messaging (Workers)
//! to serialize and reconstruct structured-clone trees without recursion and
//! under an explicit byte budget.
//!
//! Wire format (version 1):
//! - 4-byte magic: `b"RSCL"`
//! - 1-byte version: `1`
//! - One value encoded in depth-first pre-order, with all multi-byte integers
//!   and IEEE-754 floats in little-endian byte order.

use std::fmt;
use std::sync::Arc;

use super::buffer::ElementKind;
use super::structured::{ErrorName, HostRecord, MAX_CLONE_DEPTH, Serialized, SerializedObject};
use super::web_host::WebViewKind;
use crate::runtime::bigint::BigInt;

const MAGIC: [u8; 4] = *b"RSCL";
const VERSION: u8 = 1;

const NODE_BYTES: usize = 32;
const ENTRY_BYTES: usize = 16;

const TAG_UNDEFINED: u8 = 0x00;
const TAG_NULL: u8 = 0x01;
const TAG_FALSE: u8 = 0x02;
const TAG_TRUE: u8 = 0x03;
const TAG_NUMBER: u8 = 0x04;
const TAG_BIGINT: u8 = 0x05;
const TAG_STRING: u8 = 0x06;
const TAG_REFERENCE: u8 = 0x07;

const TAG_OBJ_BOOLEAN: u8 = 0x10;
const TAG_OBJ_NUMBER: u8 = 0x11;
const TAG_OBJ_BIGINT: u8 = 0x12;
const TAG_OBJ_STRING: u8 = 0x13;
const TAG_OBJ_DATE: u8 = 0x14;
const TAG_OBJ_REGEXP: u8 = 0x15;
const TAG_OBJ_ARRAY_BUFFER: u8 = 0x16;
const TAG_OBJ_VIEW: u8 = 0x17;
const TAG_OBJ_MAP: u8 = 0x18;
const TAG_OBJ_SET: u8 = 0x19;
const TAG_OBJ_ERROR: u8 = 0x1A;
const TAG_OBJ_ARRAY: u8 = 0x1B;
const TAG_OBJ_OBJECT: u8 = 0x1C;
const TAG_OBJ_HOST: u8 = 0x1D;

const VIEW_KIND_DATA_VIEW: u8 = 0xFF;

/// Why encoding or decoding a [`Serialized`] binary payload failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The encoded output or decoded allocation exceeded `max_bytes`.
    BudgetExceeded,
    /// Nesting exceeded [`MAX_CLONE_DEPTH`].
    DepthExceeded,
    /// Missing/invalid magic bytes or unsupported format version.
    InvalidHeader,
    /// The input ended before the value was complete.
    UnexpectedEof,
    /// Extra bytes followed the root value.
    TrailingBytes,
    /// An unrecognized value or object tag byte.
    InvalidTag(u8),
    /// A field value violated the wire format invariants.
    InvalidValue(&'static str),
    /// A [`HostRecord`] was encountered without a supporting [`WireHostCodec`].
    UnsupportedHost(String),
    /// A [`WireHostCodec`] rejected a host record or payload.
    HostCodec(String),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::BudgetExceeded => f.write_str("wire codec byte budget exceeded"),
            WireError::DepthExceeded => f.write_str("wire codec maximum nesting depth exceeded"),
            WireError::InvalidHeader => f.write_str("invalid structured wire header"),
            WireError::UnexpectedEof => f.write_str("unexpected end of structured wire payload"),
            WireError::TrailingBytes => f.write_str("trailing bytes in structured wire payload"),
            WireError::InvalidTag(tag) => write!(f, "invalid structured wire tag 0x{tag:02x}"),
            WireError::InvalidValue(reason) => write!(f, "invalid structured wire value: {reason}"),
            WireError::UnsupportedHost(name) => {
                write!(f, "host record '{name}' cannot be wire-encoded")
            }
            WireError::HostCodec(reason) => write!(f, "host wire codec failed: {reason}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Host hook for wire-encoding and decoding opaque [`HostRecord`] payloads
/// (such as platform Blobs or DOMExceptions) as `(tag, bytes)` pairs.
pub trait WireHostCodec {
    /// Encode a [`HostRecord`] into an interface tag string and opaque bytes.
    fn encode_host(&mut self, record: &HostRecord) -> Result<(String, Vec<u8>), WireError> {
        Err(WireError::UnsupportedHost(record.interface.to_owned()))
    }

    /// Reconstruct a [`HostRecord`] from its tag string and opaque bytes.
    fn decode_host(&mut self, tag: &str, bytes: &[u8]) -> Result<HostRecord, WireError> {
        let _ = bytes;
        Err(WireError::UnsupportedHost(tag.to_owned()))
    }
}

/// A default codec that rejects all [`HostRecord`] values.
impl WireHostCodec for () {}

impl Serialized {
    /// Encode this serialized value into the canonical little-endian binary
    /// wire format, bounded by `max_bytes` and [`MAX_CLONE_DEPTH`].
    ///
    /// Returns [`WireError::UnsupportedHost`] if the value contains a
    /// [`SerializedObject::Host`]; use [`Self::encode_binary_with`] to supply
    /// a [`WireHostCodec`].
    pub fn encode_binary(&self, max_bytes: usize) -> Result<Vec<u8>, WireError> {
        self.encode_binary_with(max_bytes, &mut ())
    }

    /// Encode this serialized value using `host` for [`SerializedObject::Host`]
    /// entries, bounded by `max_bytes` and [`MAX_CLONE_DEPTH`].
    pub fn encode_binary_with(
        &self,
        max_bytes: usize,
        host: &mut dyn WireHostCodec,
    ) -> Result<Vec<u8>, WireError> {
        let mut encoder = Encoder::new(max_bytes, host);
        encoder.encode(self)?;
        Ok(encoder.out)
    }

    /// Decode a canonical little-endian binary wire payload into a
    /// [`Serialized`] value, bounded by `max_bytes` and [`MAX_CLONE_DEPTH`].
    ///
    /// Returns [`WireError::UnsupportedHost`] if the payload contains a host
    /// record; use [`Self::decode_binary_with`] to supply a [`WireHostCodec`].
    pub fn decode_binary(bytes: &[u8], max_bytes: usize) -> Result<Self, WireError> {
        Self::decode_binary_with(bytes, max_bytes, &mut ())
    }

    /// Decode a canonical binary wire payload using `host` for host records,
    /// bounded by `max_bytes` and [`MAX_CLONE_DEPTH`].
    pub fn decode_binary_with(
        bytes: &[u8],
        max_bytes: usize,
        host: &mut dyn WireHostCodec,
    ) -> Result<Self, WireError> {
        let mut decoder = Decoder::new(bytes, max_bytes, host);
        decoder.decode()
    }
}

fn error_name_to_byte(name: ErrorName) -> u8 {
    match name {
        ErrorName::Error => 0,
        ErrorName::EvalError => 1,
        ErrorName::RangeError => 2,
        ErrorName::ReferenceError => 3,
        ErrorName::SyntaxError => 4,
        ErrorName::TypeError => 5,
        ErrorName::UriError => 6,
    }
}

fn byte_to_error_name(byte: u8) -> Result<ErrorName, WireError> {
    match byte {
        0 => Ok(ErrorName::Error),
        1 => Ok(ErrorName::EvalError),
        2 => Ok(ErrorName::RangeError),
        3 => Ok(ErrorName::ReferenceError),
        4 => Ok(ErrorName::SyntaxError),
        5 => Ok(ErrorName::TypeError),
        6 => Ok(ErrorName::UriError),
        _ => Err(WireError::InvalidValue("unknown ErrorName")),
    }
}

fn view_kind_to_byte(kind: WebViewKind) -> Result<u8, WireError> {
    match kind {
        WebViewKind::DataView => Ok(VIEW_KIND_DATA_VIEW),
        WebViewKind::Typed(index) => {
            if usize::from(index) < ElementKind::ALL.len() {
                Ok(index)
            } else {
                Err(WireError::InvalidValue("unknown typed array kind"))
            }
        }
    }
}

fn byte_to_view_kind(byte: u8) -> Result<WebViewKind, WireError> {
    if byte == VIEW_KIND_DATA_VIEW {
        Ok(WebViewKind::DataView)
    } else if usize::from(byte) < ElementKind::ALL.len() {
        Ok(WebViewKind::Typed(byte))
    } else {
        Err(WireError::InvalidValue("unknown WebViewKind"))
    }
}

// ---- iterative encoder ----------------------------------------------------

enum EncodeFrame<'a> {
    Single(Option<&'a Serialized>),
    Slice {
        items: &'a [Serialized],
        next: usize,
    },
    Map {
        entries: &'a [(Serialized, Serialized)],
        next: usize,
        emit_value: bool,
    },
    Properties {
        props: &'a [(Arc<[u16]>, Serialized)],
        next: usize,
    },
}

struct Encoder<'h> {
    out: Vec<u8>,
    max_bytes: usize,
    host: &'h mut dyn WireHostCodec,
}

impl<'h> Encoder<'h> {
    fn new(max_bytes: usize, host: &'h mut dyn WireHostCodec) -> Self {
        Self {
            out: Vec::new(),
            max_bytes,
            host,
        }
    }

    fn reserve(&mut self, add: usize) -> Result<(), WireError> {
        let total = self
            .out
            .len()
            .checked_add(add)
            .ok_or(WireError::BudgetExceeded)?;
        if total > self.max_bytes {
            return Err(WireError::BudgetExceeded);
        }
        Ok(())
    }

    fn write_u8(&mut self, value: u8) -> Result<(), WireError> {
        self.reserve(1)?;
        self.out.push(value);
        Ok(())
    }

    fn write_u16(&mut self, value: u16) -> Result<(), WireError> {
        self.reserve(2)?;
        self.out.extend_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn write_u32(&mut self, value: u32) -> Result<(), WireError> {
        self.reserve(4)?;
        self.out.extend_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn write_u64(&mut self, value: u64) -> Result<(), WireError> {
        self.reserve(8)?;
        self.out.extend_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn write_f64(&mut self, value: f64) -> Result<(), WireError> {
        self.write_u64(value.to_bits())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), WireError> {
        self.reserve(bytes.len())?;
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn write_len(&mut self, len: usize) -> Result<(), WireError> {
        let len = u32::try_from(len).map_err(|_| WireError::BudgetExceeded)?;
        self.write_u32(len)
    }

    fn write_usize(&mut self, value: usize) -> Result<(), WireError> {
        let value =
            u64::try_from(value).map_err(|_| WireError::InvalidValue("usize out of range"))?;
        self.write_u64(value)
    }

    fn write_utf16(&mut self, units: &[u16]) -> Result<(), WireError> {
        let byte_len = units
            .len()
            .checked_mul(2)
            .ok_or(WireError::BudgetExceeded)?;
        self.reserve(4usize.saturating_add(byte_len))?;
        self.write_len(units.len())?;
        for &unit in units {
            self.write_u16(unit)?;
        }
        Ok(())
    }

    fn write_bigint(&mut self, bigint: &BigInt) -> Result<(), WireError> {
        let limbs = bigint.limbs();
        let byte_len = limbs
            .len()
            .checked_mul(4)
            .ok_or(WireError::BudgetExceeded)?;
        self.reserve(5usize.saturating_add(byte_len))?;
        self.write_u8(u8::from(bigint.is_negative()))?;
        self.write_len(limbs.len())?;
        for &limb in limbs {
            self.write_u32(limb)?;
        }
        Ok(())
    }

    fn push_frame<'a>(
        stack: &mut Vec<EncodeFrame<'a>>,
        frame: EncodeFrame<'a>,
    ) -> Result<(), WireError> {
        if stack.len() >= MAX_CLONE_DEPTH {
            return Err(WireError::DepthExceeded);
        }
        stack.push(frame);
        Ok(())
    }

    fn encode(&mut self, root: &Serialized) -> Result<(), WireError> {
        self.write_bytes(&MAGIC)?;
        self.write_u8(VERSION)?;

        let mut stack: Vec<EncodeFrame<'_>> = Vec::new();
        let mut current: Option<&Serialized> = Some(root);

        loop {
            if let Some(value) = current.take() {
                match value {
                    Serialized::Undefined => self.write_u8(TAG_UNDEFINED)?,
                    Serialized::Null => self.write_u8(TAG_NULL)?,
                    Serialized::Boolean(false) => self.write_u8(TAG_FALSE)?,
                    Serialized::Boolean(true) => self.write_u8(TAG_TRUE)?,
                    Serialized::Number(n) => {
                        self.write_u8(TAG_NUMBER)?;
                        self.write_f64(*n)?;
                    }
                    Serialized::BigInt(b) => {
                        self.write_u8(TAG_BIGINT)?;
                        self.write_bigint(b)?;
                    }
                    Serialized::String(units) => {
                        self.write_u8(TAG_STRING)?;
                        self.write_utf16(units)?;
                    }
                    Serialized::Reference(index) => {
                        self.write_u8(TAG_REFERENCE)?;
                        self.write_u32(*index)?;
                    }
                    Serialized::Object(object) => match object.as_ref() {
                        SerializedObject::Boolean(b) => {
                            self.write_u8(TAG_OBJ_BOOLEAN)?;
                            self.write_u8(u8::from(*b))?;
                        }
                        SerializedObject::Number(n) => {
                            self.write_u8(TAG_OBJ_NUMBER)?;
                            self.write_f64(*n)?;
                        }
                        SerializedObject::BigInt(b) => {
                            self.write_u8(TAG_OBJ_BIGINT)?;
                            self.write_bigint(b)?;
                        }
                        SerializedObject::String(units) => {
                            self.write_u8(TAG_OBJ_STRING)?;
                            self.write_utf16(units)?;
                        }
                        SerializedObject::Date(time) => {
                            self.write_u8(TAG_OBJ_DATE)?;
                            self.write_f64(*time)?;
                        }
                        SerializedObject::RegExp { source, flags } => {
                            self.write_u8(TAG_OBJ_REGEXP)?;
                            self.write_utf16(source)?;
                            self.write_utf16(flags)?;
                        }
                        SerializedObject::ArrayBuffer { bytes, max } => {
                            if let Some(m) = max {
                                if *m < bytes.len() {
                                    return Err(WireError::InvalidValue(
                                        "ArrayBuffer max length smaller than byte length",
                                    ));
                                }
                            }
                            self.write_u8(TAG_OBJ_ARRAY_BUFFER)?;
                            self.write_len(bytes.len())?;
                            self.write_bytes(bytes)?;
                            match max {
                                Some(m) => {
                                    self.write_u8(1)?;
                                    self.write_usize(*m)?;
                                }
                                None => self.write_u8(0)?,
                            }
                        }
                        SerializedObject::View {
                            kind,
                            buffer,
                            offset,
                            length,
                        } => {
                            self.write_u8(TAG_OBJ_VIEW)?;
                            self.write_u8(view_kind_to_byte(*kind)?)?;
                            self.write_usize(*offset)?;
                            match length {
                                Some(len) => {
                                    self.write_u8(1)?;
                                    self.write_usize(*len)?;
                                }
                                None => self.write_u8(0)?,
                            }
                            Self::push_frame(&mut stack, EncodeFrame::Single(Some(buffer)))?;
                        }
                        SerializedObject::Map(entries) => {
                            self.write_u8(TAG_OBJ_MAP)?;
                            self.write_len(entries.len())?;
                            if !entries.is_empty() {
                                Self::push_frame(
                                    &mut stack,
                                    EncodeFrame::Map {
                                        entries,
                                        next: 0,
                                        emit_value: false,
                                    },
                                )?;
                            }
                        }
                        SerializedObject::Set(items) => {
                            self.write_u8(TAG_OBJ_SET)?;
                            self.write_len(items.len())?;
                            if !items.is_empty() {
                                Self::push_frame(
                                    &mut stack,
                                    EncodeFrame::Slice { items, next: 0 },
                                )?;
                            }
                        }
                        SerializedObject::Error {
                            name,
                            message,
                            cause,
                        } => {
                            self.write_u8(TAG_OBJ_ERROR)?;
                            self.write_u8(error_name_to_byte(*name))?;
                            match message {
                                Some(msg) => {
                                    self.write_u8(1)?;
                                    self.write_utf16(msg)?;
                                }
                                None => self.write_u8(0)?,
                            }
                            match cause {
                                Some(c) => {
                                    self.write_u8(1)?;
                                    Self::push_frame(&mut stack, EncodeFrame::Single(Some(c)))?;
                                }
                                None => self.write_u8(0)?,
                            }
                        }
                        SerializedObject::Array { length, properties } => {
                            self.write_u8(TAG_OBJ_ARRAY)?;
                            self.write_u32(*length)?;
                            self.write_len(properties.len())?;
                            if !properties.is_empty() {
                                Self::push_frame(
                                    &mut stack,
                                    EncodeFrame::Properties {
                                        props: properties,
                                        next: 0,
                                    },
                                )?;
                            }
                        }
                        SerializedObject::Object(properties) => {
                            self.write_u8(TAG_OBJ_OBJECT)?;
                            self.write_len(properties.len())?;
                            if !properties.is_empty() {
                                Self::push_frame(
                                    &mut stack,
                                    EncodeFrame::Properties {
                                        props: properties,
                                        next: 0,
                                    },
                                )?;
                            }
                        }
                        SerializedObject::Host(record) => {
                            let (tag, payload) = self.host.encode_host(record)?;
                            self.write_u8(TAG_OBJ_HOST)?;
                            self.write_len(tag.len())?;
                            self.write_bytes(tag.as_bytes())?;
                            self.write_len(payload.len())?;
                            self.write_bytes(&payload)?;
                        }
                    },
                }
                continue;
            }

            let Some(top) = stack.last_mut() else {
                break;
            };
            match top {
                EncodeFrame::Single(slot) => {
                    if let Some(child) = slot.take() {
                        current = Some(child);
                    } else {
                        stack.pop();
                    }
                }
                EncodeFrame::Slice { items, next } => {
                    if *next < items.len() {
                        current = Some(&items[*next]);
                        *next += 1;
                    } else {
                        stack.pop();
                    }
                }
                EncodeFrame::Map {
                    entries,
                    next,
                    emit_value,
                } => {
                    if *next < entries.len() {
                        if !*emit_value {
                            current = Some(&entries[*next].0);
                            *emit_value = true;
                        } else {
                            current = Some(&entries[*next].1);
                            *emit_value = false;
                            *next += 1;
                        }
                    } else {
                        stack.pop();
                    }
                }
                EncodeFrame::Properties { props, next } => {
                    if *next < props.len() {
                        let (key, val) = &props[*next];
                        *next += 1;
                        self.write_utf16(key)?;
                        current = Some(val);
                    } else {
                        stack.pop();
                    }
                }
            }
        }

        Ok(())
    }
}

// ---- iterative decoder ----------------------------------------------------

enum DecodeFrame {
    View {
        kind: WebViewKind,
        offset: usize,
        length: Option<usize>,
    },
    Error {
        name: ErrorName,
        message: Option<Arc<[u16]>>,
    },
    Set {
        items: Vec<Serialized>,
        remaining: usize,
    },
    Map {
        entries: Vec<(Serialized, Serialized)>,
        pending_key: Option<Serialized>,
        remaining: usize,
    },
    Array {
        length: u32,
        props: Vec<(Arc<[u16]>, Serialized)>,
        pending_key: Option<Arc<[u16]>>,
        remaining: usize,
    },
    Object {
        props: Vec<(Arc<[u16]>, Serialized)>,
        pending_key: Option<Arc<[u16]>>,
        remaining: usize,
    },
}

struct Decoder<'a, 'h> {
    bytes: &'a [u8],
    cursor: usize,
    used_bytes: usize,
    max_bytes: usize,
    host: &'h mut dyn WireHostCodec,
}

impl<'a, 'h> Decoder<'a, 'h> {
    fn new(bytes: &'a [u8], max_bytes: usize, host: &'h mut dyn WireHostCodec) -> Self {
        Self {
            bytes,
            cursor: 0,
            used_bytes: 0,
            max_bytes,
            host,
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), WireError> {
        let next = self
            .used_bytes
            .checked_add(bytes)
            .ok_or(WireError::BudgetExceeded)?;
        if next > self.max_bytes {
            return Err(WireError::BudgetExceeded);
        }
        self.used_bytes = next;
        Ok(())
    }

    fn remaining_input(&self) -> usize {
        self.bytes.len().saturating_sub(self.cursor)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let end = self
            .cursor
            .checked_add(len)
            .ok_or(WireError::UnexpectedEof)?;
        if end > self.bytes.len() {
            return Err(WireError::UnexpectedEof);
        }
        let slice = &self.bytes[self.cursor..end];
        self.cursor = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, WireError> {
        Ok(self.read_slice(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, WireError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::InvalidValue("non-boolean flag byte")),
        }
    }

    fn read_u16(&mut self) -> Result<u16, WireError> {
        let raw = self.read_slice(2)?;
        Ok(u16::from_le_bytes([raw[0], raw[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, WireError> {
        let raw = self.read_slice(4)?;
        Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, WireError> {
        let raw = self.read_slice(8)?;
        Ok(u64::from_le_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]))
    }

    fn read_usize(&mut self) -> Result<usize, WireError> {
        let raw = self.read_u64()?;
        usize::try_from(raw).map_err(|_| WireError::InvalidValue("usize exceeds target width"))
    }

    fn read_f64(&mut self) -> Result<f64, WireError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    fn read_len(&mut self) -> Result<usize, WireError> {
        let raw = self.read_u32()?;
        usize::try_from(raw).map_err(|_| WireError::BudgetExceeded)
    }

    fn read_utf16(&mut self) -> Result<Arc<[u16]>, WireError> {
        let count = self.read_len()?;
        let byte_len = count.checked_mul(2).ok_or(WireError::BudgetExceeded)?;
        if byte_len > self.remaining_input() {
            return Err(WireError::UnexpectedEof);
        }
        self.charge(byte_len)?;
        let mut units = Vec::with_capacity(count);
        for _ in 0..count {
            units.push(self.read_u16()?);
        }
        Ok(Arc::from(units))
    }

    fn read_bigint(&mut self) -> Result<BigInt, WireError> {
        let negative = self.read_bool()?;
        let count = self.read_len()?;
        let byte_len = count.checked_mul(4).ok_or(WireError::BudgetExceeded)?;
        if byte_len > self.remaining_input() {
            return Err(WireError::UnexpectedEof);
        }
        self.charge(byte_len)?;
        let mut limbs = Vec::with_capacity(count);
        for _ in 0..count {
            limbs.push(self.read_u32()?);
        }
        BigInt::from_limbs(negative, limbs).map_err(|_| WireError::InvalidValue("BigInt too large"))
    }

    fn push_frame(stack: &mut Vec<DecodeFrame>, frame: DecodeFrame) -> Result<(), WireError> {
        if stack.len() >= MAX_CLONE_DEPTH {
            return Err(WireError::DepthExceeded);
        }
        stack.push(frame);
        Ok(())
    }

    fn decode(&mut self) -> Result<Serialized, WireError> {
        let header = self.read_slice(5).map_err(|_| WireError::InvalidHeader)?;
        if header[..4] != MAGIC || header[4] != VERSION {
            return Err(WireError::InvalidHeader);
        }

        let mut stack: Vec<DecodeFrame> = Vec::new();

        loop {
            self.charge(NODE_BYTES)?;
            let tag = self.read_u8()?;
            let mut completed = match tag {
                TAG_UNDEFINED => Serialized::Undefined,
                TAG_NULL => Serialized::Null,
                TAG_FALSE => Serialized::Boolean(false),
                TAG_TRUE => Serialized::Boolean(true),
                TAG_NUMBER => Serialized::Number(self.read_f64()?),
                TAG_BIGINT => Serialized::BigInt(self.read_bigint()?),
                TAG_STRING => Serialized::String(self.read_utf16()?),
                TAG_REFERENCE => Serialized::Reference(self.read_u32()?),
                TAG_OBJ_BOOLEAN => {
                    Serialized::Object(Box::new(SerializedObject::Boolean(self.read_bool()?)))
                }
                TAG_OBJ_NUMBER => {
                    Serialized::Object(Box::new(SerializedObject::Number(self.read_f64()?)))
                }
                TAG_OBJ_BIGINT => {
                    Serialized::Object(Box::new(SerializedObject::BigInt(self.read_bigint()?)))
                }
                TAG_OBJ_STRING => {
                    Serialized::Object(Box::new(SerializedObject::String(self.read_utf16()?)))
                }
                TAG_OBJ_DATE => {
                    Serialized::Object(Box::new(SerializedObject::Date(self.read_f64()?)))
                }
                TAG_OBJ_REGEXP => {
                    let source = self.read_utf16()?;
                    let flags = self.read_utf16()?;
                    Serialized::Object(Box::new(SerializedObject::RegExp { source, flags }))
                }
                TAG_OBJ_ARRAY_BUFFER => {
                    let len = self.read_len()?;
                    if len > self.remaining_input() {
                        return Err(WireError::UnexpectedEof);
                    }
                    self.charge(len)?;
                    let bytes = self.read_slice(len)?.to_vec();
                    let has_max = self.read_bool()?;
                    let max = if has_max {
                        let m = self.read_usize()?;
                        if m < bytes.len() {
                            return Err(WireError::InvalidValue(
                                "ArrayBuffer max length smaller than byte length",
                            ));
                        }
                        Some(m)
                    } else {
                        None
                    };
                    Serialized::Object(Box::new(SerializedObject::ArrayBuffer { bytes, max }))
                }
                TAG_OBJ_VIEW => {
                    let kind = byte_to_view_kind(self.read_u8()?)?;
                    let offset = self.read_usize()?;
                    let has_length = self.read_bool()?;
                    let length = if has_length {
                        Some(self.read_usize()?)
                    } else {
                        None
                    };
                    Self::push_frame(
                        &mut stack,
                        DecodeFrame::View {
                            kind,
                            offset,
                            length,
                        },
                    )?;
                    continue;
                }
                TAG_OBJ_MAP => {
                    let count = self.read_len()?;
                    if count == 0 {
                        Serialized::Object(Box::new(SerializedObject::Map(Vec::new())))
                    } else {
                        let min_bytes = count.checked_mul(2).ok_or(WireError::UnexpectedEof)?;
                        if min_bytes > self.remaining_input() {
                            return Err(WireError::UnexpectedEof);
                        }
                        let cost = count
                            .checked_mul(ENTRY_BYTES)
                            .ok_or(WireError::BudgetExceeded)?;
                        self.charge(cost)?;
                        Self::push_frame(
                            &mut stack,
                            DecodeFrame::Map {
                                entries: Vec::with_capacity(count),
                                pending_key: None,
                                remaining: count,
                            },
                        )?;
                        continue;
                    }
                }
                TAG_OBJ_SET => {
                    let count = self.read_len()?;
                    if count == 0 {
                        Serialized::Object(Box::new(SerializedObject::Set(Vec::new())))
                    } else {
                        if count > self.remaining_input() {
                            return Err(WireError::UnexpectedEof);
                        }
                        let cost = count
                            .checked_mul(ENTRY_BYTES)
                            .ok_or(WireError::BudgetExceeded)?;
                        self.charge(cost)?;
                        Self::push_frame(
                            &mut stack,
                            DecodeFrame::Set {
                                items: Vec::with_capacity(count),
                                remaining: count,
                            },
                        )?;
                        continue;
                    }
                }
                TAG_OBJ_ERROR => {
                    let name = byte_to_error_name(self.read_u8()?)?;
                    let message = if self.read_bool()? {
                        Some(self.read_utf16()?)
                    } else {
                        None
                    };
                    let has_cause = self.read_bool()?;
                    if has_cause {
                        Self::push_frame(&mut stack, DecodeFrame::Error { name, message })?;
                        continue;
                    }
                    Serialized::Object(Box::new(SerializedObject::Error {
                        name,
                        message,
                        cause: None,
                    }))
                }
                TAG_OBJ_ARRAY => {
                    let length = self.read_u32()?;
                    let count = self.read_len()?;
                    if count == 0 {
                        Serialized::Object(Box::new(SerializedObject::Array {
                            length,
                            properties: Vec::new(),
                        }))
                    } else {
                        let min_bytes = count.checked_mul(5).ok_or(WireError::UnexpectedEof)?;
                        if min_bytes > self.remaining_input() {
                            return Err(WireError::UnexpectedEof);
                        }
                        let cost = count
                            .checked_mul(ENTRY_BYTES)
                            .ok_or(WireError::BudgetExceeded)?;
                        self.charge(cost)?;
                        let first_key = self.read_utf16()?;
                        Self::push_frame(
                            &mut stack,
                            DecodeFrame::Array {
                                length,
                                props: Vec::with_capacity(count),
                                pending_key: Some(first_key),
                                remaining: count,
                            },
                        )?;
                        continue;
                    }
                }
                TAG_OBJ_OBJECT => {
                    let count = self.read_len()?;
                    if count == 0 {
                        Serialized::Object(Box::new(SerializedObject::Object(Vec::new())))
                    } else {
                        let min_bytes = count.checked_mul(5).ok_or(WireError::UnexpectedEof)?;
                        if min_bytes > self.remaining_input() {
                            return Err(WireError::UnexpectedEof);
                        }
                        let cost = count
                            .checked_mul(ENTRY_BYTES)
                            .ok_or(WireError::BudgetExceeded)?;
                        self.charge(cost)?;
                        let first_key = self.read_utf16()?;
                        Self::push_frame(
                            &mut stack,
                            DecodeFrame::Object {
                                props: Vec::with_capacity(count),
                                pending_key: Some(first_key),
                                remaining: count,
                            },
                        )?;
                        continue;
                    }
                }
                TAG_OBJ_HOST => {
                    let tag_len = self.read_len()?;
                    if tag_len > self.remaining_input() {
                        return Err(WireError::UnexpectedEof);
                    }
                    self.charge(tag_len)?;
                    let tag_bytes = self.read_slice(tag_len)?;
                    let host_tag = std::str::from_utf8(tag_bytes)
                        .map_err(|_| WireError::InvalidValue("host tag is not valid UTF-8"))?;
                    let payload_len = self.read_len()?;
                    if payload_len > self.remaining_input() {
                        return Err(WireError::UnexpectedEof);
                    }
                    self.charge(payload_len)?;
                    let payload = self.read_slice(payload_len)?;
                    let record = self.host.decode_host(host_tag, payload)?;
                    Serialized::Object(Box::new(SerializedObject::Host(record)))
                }
                other => return Err(WireError::InvalidTag(other)),
            };

            loop {
                let Some(top) = stack.last_mut() else {
                    if self.cursor != self.bytes.len() {
                        return Err(WireError::TrailingBytes);
                    }
                    return Ok(completed);
                };

                match top {
                    DecodeFrame::View { .. } => {
                        let Some(DecodeFrame::View {
                            kind,
                            offset,
                            length,
                        }) = stack.pop()
                        else {
                            unreachable!("matched View frame on top of stack");
                        };
                        completed = Serialized::Object(Box::new(SerializedObject::View {
                            kind,
                            buffer: completed,
                            offset,
                            length,
                        }));
                    }
                    DecodeFrame::Error { .. } => {
                        let Some(DecodeFrame::Error { name, message }) = stack.pop() else {
                            unreachable!("matched Error frame on top of stack");
                        };
                        completed = Serialized::Object(Box::new(SerializedObject::Error {
                            name,
                            message,
                            cause: Some(completed),
                        }));
                    }
                    DecodeFrame::Set { items, remaining } => {
                        items.push(completed);
                        *remaining -= 1;
                        if *remaining == 0 {
                            let Some(DecodeFrame::Set { items, .. }) = stack.pop() else {
                                unreachable!("matched Set frame on top of stack");
                            };
                            completed = Serialized::Object(Box::new(SerializedObject::Set(items)));
                        } else {
                            break;
                        }
                    }
                    DecodeFrame::Map {
                        entries,
                        pending_key,
                        remaining,
                    } => {
                        if let Some(key) = pending_key.take() {
                            entries.push((key, completed));
                            *remaining -= 1;
                            if *remaining == 0 {
                                let Some(DecodeFrame::Map { entries, .. }) = stack.pop() else {
                                    unreachable!("matched Map frame on top of stack");
                                };
                                completed =
                                    Serialized::Object(Box::new(SerializedObject::Map(entries)));
                            } else {
                                break;
                            }
                        } else {
                            *pending_key = Some(completed);
                            break;
                        }
                    }
                    DecodeFrame::Array {
                        props,
                        pending_key,
                        remaining,
                        ..
                    } => {
                        let key = pending_key.take().expect("array property key");
                        props.push((key, completed));
                        *remaining -= 1;
                        if *remaining == 0 {
                            let Some(DecodeFrame::Array { length, props, .. }) = stack.pop() else {
                                unreachable!("matched Array frame on top of stack");
                            };
                            completed = Serialized::Object(Box::new(SerializedObject::Array {
                                length,
                                properties: props,
                            }));
                        } else {
                            *pending_key = Some(self.read_utf16()?);
                            break;
                        }
                    }
                    DecodeFrame::Object {
                        props,
                        pending_key,
                        remaining,
                    } => {
                        let key = pending_key.take().expect("object property key");
                        props.push((key, completed));
                        *remaining -= 1;
                        if *remaining == 0 {
                            let Some(DecodeFrame::Object { props, .. }) = stack.pop() else {
                                unreachable!("matched Object frame on top of stack");
                            };
                            completed =
                                Serialized::Object(Box::new(SerializedObject::Object(props)));
                        } else {
                            *pending_key = Some(self.read_utf16()?);
                            break;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Agent;

    fn assert_serialized_eq(a: &Serialized, b: &Serialized) {
        match (a, b) {
            (Serialized::Undefined, Serialized::Undefined)
            | (Serialized::Null, Serialized::Null) => {}
            (Serialized::Boolean(x), Serialized::Boolean(y)) => assert_eq!(x, y),
            (Serialized::Number(x), Serialized::Number(y)) => {
                assert_eq!(x.to_bits(), y.to_bits());
            }
            (Serialized::BigInt(x), Serialized::BigInt(y)) => assert_eq!(x, y),
            (Serialized::String(x), Serialized::String(y)) => assert_eq!(x, y),
            (Serialized::Reference(x), Serialized::Reference(y)) => assert_eq!(x, y),
            (Serialized::Object(x), Serialized::Object(y)) => match (x.as_ref(), y.as_ref()) {
                (SerializedObject::Boolean(a), SerializedObject::Boolean(b)) => assert_eq!(a, b),
                (SerializedObject::Number(a), SerializedObject::Number(b)) => {
                    assert_eq!(a.to_bits(), b.to_bits());
                }
                (SerializedObject::BigInt(a), SerializedObject::BigInt(b)) => assert_eq!(a, b),
                (SerializedObject::String(a), SerializedObject::String(b)) => assert_eq!(a, b),
                (SerializedObject::Date(a), SerializedObject::Date(b)) => {
                    assert_eq!(a.to_bits(), b.to_bits());
                }
                (
                    SerializedObject::RegExp {
                        source: s1,
                        flags: f1,
                    },
                    SerializedObject::RegExp {
                        source: s2,
                        flags: f2,
                    },
                ) => {
                    assert_eq!(s1, s2);
                    assert_eq!(f1, f2);
                }
                (
                    SerializedObject::ArrayBuffer { bytes: b1, max: m1 },
                    SerializedObject::ArrayBuffer { bytes: b2, max: m2 },
                ) => {
                    assert_eq!(b1, b2);
                    assert_eq!(m1, m2);
                }
                (
                    SerializedObject::View {
                        kind: k1,
                        buffer: b1,
                        offset: o1,
                        length: l1,
                    },
                    SerializedObject::View {
                        kind: k2,
                        buffer: b2,
                        offset: o2,
                        length: l2,
                    },
                ) => {
                    assert_eq!(k1, k2);
                    assert_eq!(o1, o2);
                    assert_eq!(l1, l2);
                    assert_serialized_eq(b1, b2);
                }
                (SerializedObject::Map(m1), SerializedObject::Map(m2)) => {
                    assert_eq!(m1.len(), m2.len());
                    for ((k1, v1), (k2, v2)) in m1.iter().zip(m2.iter()) {
                        assert_serialized_eq(k1, k2);
                        assert_serialized_eq(v1, v2);
                    }
                }
                (SerializedObject::Set(s1), SerializedObject::Set(s2)) => {
                    assert_eq!(s1.len(), s2.len());
                    for (v1, v2) in s1.iter().zip(s2.iter()) {
                        assert_serialized_eq(v1, v2);
                    }
                }
                (
                    SerializedObject::Error {
                        name: n1,
                        message: m1,
                        cause: c1,
                    },
                    SerializedObject::Error {
                        name: n2,
                        message: m2,
                        cause: c2,
                    },
                ) => {
                    assert_eq!(n1, n2);
                    assert_eq!(m1, m2);
                    match (c1, c2) {
                        (Some(x), Some(y)) => assert_serialized_eq(x, y),
                        (None, None) => {}
                        _ => panic!("error cause mismatch"),
                    }
                }
                (
                    SerializedObject::Array {
                        length: l1,
                        properties: p1,
                    },
                    SerializedObject::Array {
                        length: l2,
                        properties: p2,
                    },
                ) => {
                    assert_eq!(l1, l2);
                    assert_eq!(p1.len(), p2.len());
                    for ((k1, v1), (k2, v2)) in p1.iter().zip(p2.iter()) {
                        assert_eq!(k1, k2);
                        assert_serialized_eq(v1, v2);
                    }
                }
                (SerializedObject::Object(p1), SerializedObject::Object(p2)) => {
                    assert_eq!(p1.len(), p2.len());
                    for ((k1, v1), (k2, v2)) in p1.iter().zip(p2.iter()) {
                        assert_eq!(k1, k2);
                        assert_serialized_eq(v1, v2);
                    }
                }
                (SerializedObject::Host(h1), SerializedObject::Host(h2)) => {
                    assert_eq!(h1.interface, h2.interface);
                    assert_eq!(
                        h1.data.downcast_ref::<Vec<u8>>(),
                        h2.data.downcast_ref::<Vec<u8>>()
                    );
                }
                _ => panic!("serialized object variant mismatch: {x:?} vs {y:?}"),
            },
            _ => panic!("serialized variant mismatch: {a:?} vs {b:?}"),
        }
    }

    struct BlobCodec;

    impl WireHostCodec for BlobCodec {
        fn encode_host(&mut self, record: &HostRecord) -> Result<(String, Vec<u8>), WireError> {
            if record.interface != "Blob" {
                return Err(WireError::UnsupportedHost(record.interface.to_owned()));
            }
            let payload = record
                .data
                .downcast_ref::<Vec<u8>>()
                .ok_or_else(|| WireError::HostCodec("expected Vec<u8>".into()))?;
            Ok(("Blob".into(), payload.clone()))
        }

        fn decode_host(&mut self, tag: &str, bytes: &[u8]) -> Result<HostRecord, WireError> {
            if tag != "Blob" {
                return Err(WireError::UnsupportedHost(tag.to_owned()));
            }
            Ok(HostRecord {
                interface: "Blob",
                data: Arc::new(bytes.to_vec()),
            })
        }
    }

    #[test]
    fn round_trips_all_variants_cycles_and_lone_surrogates() {
        let mut agent = Agent::new().expect("agent");
        let value = agent
            .evaluate(
                r#"
                const buf = new ArrayBuffer(16, { maxByteLength: 32 });
                const u8 = new Uint8Array(buf, 4, 8);
                u8[0] = 0xAA;
                u8[7] = 0x55;
                const dv = new DataView(buf, 2);
                const lone = String.fromCharCode(0xD800, 0x0041, 0xDC00);
                const big = -123456789012345678901234567890123456789n;
                const err = new TypeError("boom", { cause: new RangeError("inner") });
                const map = new Map([[lone, big], [42, -0]]);
                const set = new Set([NaN, Infinity, -Infinity, true, false, null, undefined]);
                const arr = [1, , 3];
                arr.extra = "yes";
                const root = {
                    u: undefined,
                    n: null,
                    b: true,
                    negZero: -0,
                    nan: NaN,
                    big,
                    lone,
                    boxBool: new Boolean(false),
                    boxNum: new Number(3.5),
                    boxBig: Object(99999999999999999999n),
                    boxStr: new String(lone),
                    date: new Date(1700000000000),
                    re: /ab+c/gi,
                    buf,
                    u8,
                    dv,
                    map,
                    set,
                    err,
                    arr,
                };
                root.self = root;
                map.set(root, set);
                root
                "#,
            )
            .expect("script");

        let serialized = agent
            .structured_serialize(value, false, &mut ())
            .expect("structured serialize");
        let wire = serialized.encode_binary(1 << 20).expect("encode binary");
        let decoded = Serialized::decode_binary(&wire, 1 << 20).expect("decode binary");
        assert_serialized_eq(&serialized, &decoded);

        // Full JS round-trip after binary wire decode.
        let restored = agent
            .structured_deserialize(&decoded, &mut ())
            .expect("structured deserialize");
        let key = agent.heap.key("restored").expect("key");
        let global = agent.intrinsics.global;
        agent
            .create_data_property_or_throw(global, key, restored)
            .expect("set global");
        let ok = agent
            .evaluate(
                r#"
                restored.self === restored
                && Object.is(restored.negZero, -0)
                && Number.isNaN(restored.nan)
                && restored.big === -123456789012345678901234567890123456789n
                && restored.lone.charCodeAt(0) === 0xD800
                && restored.lone.charCodeAt(2) === 0xDC00
                && restored.u8.buffer === restored.buf
                && restored.dv.buffer === restored.buf
                && restored.buf.resizable === true
                && restored.buf.maxByteLength === 32
                && restored.u8[0] === 0xAA
                && restored.u8[7] === 0x55
                && restored.err instanceof TypeError
                && restored.err.cause instanceof RangeError
                && restored.err.cause.message === "inner"
                && restored.map.get(restored) === restored.set
                && restored.arr.length === 3
                && !(1 in restored.arr)
                && restored.arr.extra === "yes"
                && restored.re.source === "ab+c"
                && restored.re.flags === "gi"
                && restored.date.getTime() === 1700000000000
                "#,
            )
            .expect("check");
        assert_eq!(ok, crate::runtime::Value::TRUE);
    }

    #[test]
    fn host_record_round_trips_with_codec_and_rejects_without() {
        let host_value = Serialized::Object(Box::new(SerializedObject::Host(HostRecord {
            interface: "Blob",
            data: Arc::new(vec![1u8, 2, 3, 4]),
        })));
        assert_eq!(
            host_value.encode_binary(1024),
            Err(WireError::UnsupportedHost("Blob".into()))
        );
        let wire = host_value
            .encode_binary_with(1024, &mut BlobCodec)
            .expect("encode with codec");
        assert_eq!(
            Serialized::decode_binary(&wire, 1024).unwrap_err(),
            WireError::UnsupportedHost("Blob".into())
        );
        let decoded =
            Serialized::decode_binary_with(&wire, 1024, &mut BlobCodec).expect("decode with codec");
        assert_serialized_eq(&host_value, &decoded);
    }

    #[test]
    fn hostile_inputs_budgets_and_depth_bounds_fail_safely() {
        // Invalid headers.
        assert_eq!(
            Serialized::decode_binary(b"", 1024).unwrap_err(),
            WireError::InvalidHeader
        );
        assert_eq!(
            Serialized::decode_binary(b"NOPE\x01\x00", 1024).unwrap_err(),
            WireError::InvalidHeader
        );
        assert_eq!(
            Serialized::decode_binary(b"RSCL\x02\x00", 1024).unwrap_err(),
            WireError::InvalidHeader
        );

        // Trailing bytes & invalid tag & truncated payload.
        assert_eq!(
            Serialized::decode_binary(b"RSCL\x01\x00\x00", 1024).unwrap_err(),
            WireError::TrailingBytes
        );
        assert_eq!(
            Serialized::decode_binary(b"RSCL\x01\xFE", 1024).unwrap_err(),
            WireError::InvalidTag(0xFE)
        );
        assert_eq!(
            Serialized::decode_binary(b"RSCL\x01\x04\x01\x02", 1024).unwrap_err(),
            WireError::UnexpectedEof
        );

        // Hostile huge claimed lengths fail immediately without allocating.
        let mut huge_array = b"RSCL\x01".to_vec();
        huge_array.push(TAG_OBJ_SET);
        huge_array.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            Serialized::decode_binary(&huge_array, 1024).unwrap_err(),
            WireError::UnexpectedEof
        );

        // Budget exceeded during encode & decode.
        let big_buf = Serialized::Object(Box::new(SerializedObject::ArrayBuffer {
            bytes: vec![0x42; 256],
            max: None,
        }));
        assert_eq!(big_buf.encode_binary(64), Err(WireError::BudgetExceeded));
        let wire = big_buf.encode_binary(1024).expect("encode");
        assert_eq!(
            Serialized::decode_binary(&wire, 128).unwrap_err(),
            WireError::BudgetExceeded
        );

        // Depth limit: 512 nested Sets succeed, 513 fail (both encode and decode).
        let mut deep = Serialized::Undefined;
        for _ in 0..MAX_CLONE_DEPTH {
            deep = Serialized::Object(Box::new(SerializedObject::Set(vec![deep])));
        }
        let wire = deep.encode_binary(1 << 20).expect("depth 512 encodes");
        let decoded = Serialized::decode_binary(&wire, 1 << 20).expect("depth 512 decodes");
        assert_serialized_eq(&deep, &decoded);

        let too_deep = Serialized::Object(Box::new(SerializedObject::Set(vec![deep])));
        assert_eq!(
            too_deep.encode_binary(1 << 20),
            Err(WireError::DepthExceeded)
        );
        // Craft a 513-deep payload directly to verify decoder depth check.
        let mut raw_deep = b"RSCL\x01".to_vec();
        for _ in 0..=MAX_CLONE_DEPTH {
            raw_deep.push(TAG_OBJ_SET);
            raw_deep.extend_from_slice(&1u32.to_le_bytes());
        }
        raw_deep.push(TAG_UNDEFINED);
        assert_eq!(
            Serialized::decode_binary(&raw_deep, 1 << 20).unwrap_err(),
            WireError::DepthExceeded
        );
    }
}
