//! HTTP/2 frame layer (RFC 9113 §4 and §6): an incremental frame reader
//! that never depends on how input is split, and frame writers.

/// The connection preface a client sends first (RFC 9113 §3.4).
pub(crate) const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The default and minimum `SETTINGS_MAX_FRAME_SIZE`.
pub(crate) const DEFAULT_MAX_FRAME: usize = 16_384;
/// The largest allowed `SETTINGS_MAX_FRAME_SIZE`.
pub(crate) const LARGEST_MAX_FRAME: u32 = (1 << 24) - 1;
/// The largest flow-control window (RFC 9113 §6.9.1).
pub(crate) const MAX_WINDOW: i64 = (1 << 31) - 1;
/// The initial flow-control window of every stream and the connection.
pub(crate) const DEFAULT_WINDOW: i64 = 65_535;

pub(crate) const DATA: u8 = 0x0;
pub(crate) const HEADERS: u8 = 0x1;
pub(crate) const PRIORITY: u8 = 0x2;
pub(crate) const RST_STREAM: u8 = 0x3;
pub(crate) const SETTINGS: u8 = 0x4;
pub(crate) const PUSH_PROMISE: u8 = 0x5;
pub(crate) const PING: u8 = 0x6;
pub(crate) const GOAWAY: u8 = 0x7;
pub(crate) const WINDOW_UPDATE: u8 = 0x8;
pub(crate) const CONTINUATION: u8 = 0x9;

pub(crate) const END_STREAM: u8 = 0x1;
pub(crate) const ACK: u8 = 0x1;
pub(crate) const END_HEADERS: u8 = 0x4;
pub(crate) const PADDED: u8 = 0x8;
pub(crate) const PRIORITY_FLAG: u8 = 0x20;

pub(crate) const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x1;
pub(crate) const SETTINGS_ENABLE_PUSH: u16 = 0x2;
pub(crate) const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x3;
pub(crate) const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x4;
pub(crate) const SETTINGS_MAX_FRAME_SIZE: u16 = 0x5;
pub(crate) const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x6;

/// HTTP/2 error codes (RFC 9113 §7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ErrorCode {
    NoError,
    Protocol,
    Internal,
    FlowControl,
    SettingsTimeout,
    StreamClosed,
    FrameSize,
    RefusedStream,
    Cancel,
    Compression,
    Connect,
    EnhanceYourCalm,
    InadequateSecurity,
    Http11Required,
    /// A code this implementation does not know (treated as `Internal`).
    Unknown(u32),
}

impl ErrorCode {
    pub(crate) fn from_u32(code: u32) -> Self {
        match code {
            0x0 => Self::NoError,
            0x1 => Self::Protocol,
            0x2 => Self::Internal,
            0x3 => Self::FlowControl,
            0x4 => Self::SettingsTimeout,
            0x5 => Self::StreamClosed,
            0x6 => Self::FrameSize,
            0x7 => Self::RefusedStream,
            0x8 => Self::Cancel,
            0x9 => Self::Compression,
            0xa => Self::Connect,
            0xb => Self::EnhanceYourCalm,
            0xc => Self::InadequateSecurity,
            0xd => Self::Http11Required,
            other => Self::Unknown(other),
        }
    }

    pub(crate) fn to_u32(self) -> u32 {
        match self {
            Self::NoError => 0x0,
            Self::Protocol => 0x1,
            Self::Internal => 0x2,
            Self::FlowControl => 0x3,
            Self::SettingsTimeout => 0x4,
            Self::StreamClosed => 0x5,
            Self::FrameSize => 0x6,
            Self::RefusedStream => 0x7,
            Self::Cancel => 0x8,
            Self::Compression => 0x9,
            Self::Connect => 0xa,
            Self::EnhanceYourCalm => 0xb,
            Self::InadequateSecurity => 0xc,
            Self::Http11Required => 0xd,
            Self::Unknown(code) => code,
        }
    }
}

/// One frame as read: header fields and the whole payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Frame {
    pub(crate) kind: u8,
    pub(crate) flags: u8,
    pub(crate) stream: u32,
    pub(crate) payload: Vec<u8>,
}

/// Splits a byte stream into frames, refusing any frame longer than the
/// `SETTINGS_MAX_FRAME_SIZE` we advertised (a connection `FRAME_SIZE_ERROR`).
#[derive(Debug)]
pub(crate) struct FrameReader {
    buffer: Vec<u8>,
    max_frame: usize,
}

impl FrameReader {
    pub(crate) fn new(max_frame: usize) -> Self {
        Self {
            buffer: Vec::new(),
            max_frame,
        }
    }

    pub(crate) fn feed(&mut self, input: &[u8]) {
        self.buffer.extend_from_slice(input);
    }

    /// The next complete frame, `Ok(None)` when more input is needed.
    pub(crate) fn next(&mut self) -> Result<Option<Frame>, ErrorCode> {
        if self.buffer.len() < 9 {
            return Ok(None);
        }
        let length = (usize::from(self.buffer[0]) << 16)
            | (usize::from(self.buffer[1]) << 8)
            | usize::from(self.buffer[2]);
        if length > self.max_frame {
            return Err(ErrorCode::FrameSize);
        }
        if self.buffer.len() < 9 + length {
            return Ok(None);
        }
        let stream = u32::from_be_bytes([
            self.buffer[5],
            self.buffer[6],
            self.buffer[7],
            self.buffer[8],
        ]) & 0x7fff_ffff;
        let frame = Frame {
            kind: self.buffer[3],
            flags: self.buffer[4],
            stream,
            payload: self.buffer[9..9 + length].to_vec(),
        };
        self.buffer.drain(..9 + length);
        Ok(Some(frame))
    }
}

/// Append one frame. `payload` must fit the peer's maximum frame size.
pub(crate) fn write_frame(output: &mut Vec<u8>, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    let length = payload.len();
    debug_assert!(length <= LARGEST_MAX_FRAME as usize);
    output.extend_from_slice(&[
        (length >> 16) as u8,
        (length >> 8) as u8,
        length as u8,
        kind,
        flags,
    ]);
    output.extend_from_slice(&(stream & 0x7fff_ffff).to_be_bytes());
    output.extend_from_slice(payload);
}

/// Append a SETTINGS frame with the given parameters.
pub(crate) fn write_settings(output: &mut Vec<u8>, settings: &[(u16, u32)]) {
    let mut payload = Vec::with_capacity(settings.len() * 6);
    for (id, value) in settings {
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&value.to_be_bytes());
    }
    write_frame(output, SETTINGS, 0, 0, &payload);
}

/// Append a field block as HEADERS plus CONTINUATION frames.
pub(crate) fn write_headers(
    output: &mut Vec<u8>,
    stream: u32,
    block: &[u8],
    end_stream: bool,
    max_frame: usize,
) {
    let mut pieces = block.chunks(max_frame.max(1));
    let first = pieces.next().unwrap_or(&[]);
    let last_piece = block.len() <= max_frame;
    let mut flags = if end_stream { END_STREAM } else { 0 };
    if last_piece {
        flags |= END_HEADERS;
    }
    write_frame(output, HEADERS, flags, stream, first);
    let rest: Vec<&[u8]> = pieces.collect();
    for (index, piece) in rest.iter().enumerate() {
        let flags = if index + 1 == rest.len() {
            END_HEADERS
        } else {
            0
        };
        write_frame(output, CONTINUATION, flags, stream, piece);
    }
}

/// Append a RST_STREAM frame.
pub(crate) fn write_reset(output: &mut Vec<u8>, stream: u32, code: ErrorCode) {
    write_frame(output, RST_STREAM, 0, stream, &code.to_u32().to_be_bytes());
}

/// Append a WINDOW_UPDATE frame.
pub(crate) fn write_window_update(output: &mut Vec<u8>, stream: u32, increment: u32) {
    write_frame(output, WINDOW_UPDATE, 0, stream, &increment.to_be_bytes());
}

/// Append a GOAWAY frame.
pub(crate) fn write_goaway(output: &mut Vec<u8>, last_stream: u32, code: ErrorCode) {
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&last_stream.to_be_bytes());
    payload.extend_from_slice(&code.to_u32().to_be_bytes());
    write_frame(output, GOAWAY, 0, 0, &payload);
}

/// Remove padding (and the priority fields of HEADERS) from a payload,
/// returning the content. Padding longer than the payload is a
/// connection `PROTOCOL_ERROR` (RFC 9113 §6.1).
pub(crate) fn unpad(frame: &Frame) -> Result<&[u8], ErrorCode> {
    let mut payload = frame.payload.as_slice();
    let mut padding = 0;
    if frame.flags & PADDED != 0 {
        let (&length, rest) = payload.split_first().ok_or(ErrorCode::FrameSize)?;
        padding = usize::from(length);
        payload = rest;
    }
    if frame.kind == HEADERS && frame.flags & PRIORITY_FLAG != 0 {
        payload = payload.get(5..).ok_or(ErrorCode::FrameSize)?;
    }
    if padding > payload.len() {
        return Err(ErrorCode::Protocol);
    }
    Ok(&payload[..payload.len() - padding])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_parse_at_every_split_and_oversized_frames_are_refused() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, DATA, END_STREAM, 3, b"hello");
        write_settings(&mut bytes, &[(SETTINGS_ENABLE_PUSH, 0)]);
        for split in 0..=bytes.len() {
            let mut reader = FrameReader::new(DEFAULT_MAX_FRAME);
            let mut frames = Vec::new();
            for piece in [&bytes[..split], &bytes[split..]] {
                reader.feed(piece);
                while let Some(frame) = reader.next().unwrap() {
                    frames.push(frame);
                }
            }
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0].payload, b"hello");
            assert_eq!((frames[0].stream, frames[0].flags), (3, END_STREAM));
            assert_eq!(frames[1].payload, [0, 2, 0, 0, 0, 0]);
        }
        let mut reader = FrameReader::new(DEFAULT_MAX_FRAME);
        reader.feed(&[0, 0x40, 0x01, DATA, 0, 0, 0, 0, 1]);
        assert_eq!(reader.next(), Err(ErrorCode::FrameSize));
        // The reserved bit is ignored.
        let mut reader = FrameReader::new(DEFAULT_MAX_FRAME);
        reader.feed(&[0, 0, 0, PING, 0, 0x80, 0, 0, 5]);
        assert_eq!(reader.next().unwrap().unwrap().stream, 5);
    }

    #[test]
    fn padding_and_priority_fields_are_removed() {
        let frame = Frame {
            kind: HEADERS,
            flags: PADDED | PRIORITY_FLAG,
            stream: 1,
            payload: vec![2, 0, 0, 0, 0, 16, 0xaa, 0xbb, 0, 0],
        };
        assert_eq!(unpad(&frame), Ok(&[0xaa, 0xbb][..]));
        let bad = Frame {
            kind: DATA,
            flags: PADDED,
            stream: 1,
            payload: vec![5, 1, 2],
        };
        assert_eq!(unpad(&bad), Err(ErrorCode::Protocol));
        let empty = Frame {
            kind: DATA,
            flags: PADDED,
            stream: 1,
            payload: Vec::new(),
        };
        assert_eq!(unpad(&empty), Err(ErrorCode::FrameSize));
    }

    #[test]
    fn large_field_blocks_continue_in_continuation_frames() {
        let block = vec![7u8; 40];
        let mut bytes = Vec::new();
        write_headers(&mut bytes, 1, &block, true, 16);
        let mut reader = FrameReader::new(DEFAULT_MAX_FRAME);
        reader.feed(&bytes);
        let frames: Vec<Frame> = std::iter::from_fn(|| reader.next().unwrap()).collect();
        assert_eq!(
            frames
                .iter()
                .map(|frame| (frame.kind, frame.flags))
                .collect::<Vec<_>>(),
            [
                (HEADERS, END_STREAM),
                (CONTINUATION, 0),
                (CONTINUATION, END_HEADERS)
            ]
        );
        assert_eq!(
            frames
                .iter()
                .map(|frame| frame.payload.len())
                .sum::<usize>(),
            40
        );
        for code in 0..=0xe {
            assert_eq!(ErrorCode::from_u32(code).to_u32(), code);
        }
    }
}
