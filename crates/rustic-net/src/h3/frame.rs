//! HTTP/3 framing (RFC 9114 §7) and QUIC variable-length integers
//! (RFC 9000 §16).
//!
//! The reader is incremental: it takes stream bytes in arbitrary pieces
//! and reports frames without depending on where the input was split.
//! `DATA` payloads stream through without being buffered; every other
//! known frame is buffered whole, up to a caller-given cap.

/// Frame types (RFC 9114 §7.2).
pub(crate) const DATA: u64 = 0x00;
pub(crate) const HEADERS: u64 = 0x01;
pub(crate) const CANCEL_PUSH: u64 = 0x03;
pub(crate) const SETTINGS: u64 = 0x04;
pub(crate) const PUSH_PROMISE: u64 = 0x05;
pub(crate) const GOAWAY: u64 = 0x07;
pub(crate) const MAX_PUSH_ID: u64 = 0x0d;

/// Unidirectional stream types (RFC 9114 §6.2, RFC 9204 §4.2).
pub(crate) const CONTROL_STREAM: u64 = 0x00;
pub(crate) const PUSH_STREAM: u64 = 0x01;
pub(crate) const ENCODER_STREAM: u64 = 0x02;
pub(crate) const DECODER_STREAM: u64 = 0x03;

/// Settings identifiers (RFC 9114 §7.2.4.1, RFC 9204 §5).
pub(crate) const SETTINGS_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
pub(crate) const SETTINGS_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
pub(crate) const SETTINGS_QPACK_BLOCKED_STREAMS: u64 = 0x07;

/// Application error codes (RFC 9114 §8.1, RFC 9204 §6).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ErrorCode {
    NoError = 0x100,
    Internal = 0x102,
    StreamCreation = 0x103,
    ClosedCriticalStream = 0x104,
    FrameUnexpected = 0x105,
    Frame = 0x106,
    ExcessiveLoad = 0x107,
    Id = 0x108,
    Settings = 0x109,
    MissingSettings = 0x10a,
    RequestRejected = 0x10b,
    RequestCancelled = 0x10c,
    QpackDecompressionFailed = 0x200,
    QpackEncoderStream = 0x201,
}

impl ErrorCode {
    pub(crate) fn code(self) -> u64 {
        self as u64
    }
}

/// The largest value a variable-length integer holds.
pub(crate) const MAX_VARINT: u64 = (1 << 62) - 1;

/// Append `value` as a variable-length integer in its shortest form.
/// Values above [`MAX_VARINT`] are a caller bug and are clamped.
pub(crate) fn put_varint(value: u64, output: &mut Vec<u8>) {
    let value = value.min(MAX_VARINT);
    if value < 1 << 6 {
        output.push(value as u8);
    } else if value < 1 << 14 {
        output.extend_from_slice(&((value as u16) | 0x4000).to_be_bytes());
    } else if value < 1 << 30 {
        output.extend_from_slice(&((value as u32) | 0x8000_0000).to_be_bytes());
    } else {
        output.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes());
    }
}

/// Read a variable-length integer at `*position`, or `None` when the
/// input ends first (the position is then unchanged).
pub(crate) fn get_varint(input: &[u8], position: &mut usize) -> Option<u64> {
    let first = *input.get(*position)?;
    let length = 1usize << (first >> 6);
    let bytes = input.get(*position..*position + length)?;
    let mut value = u64::from(first & 0x3f);
    for &byte in &bytes[1..] {
        value = (value << 8) | u64::from(byte);
    }
    *position += length;
    Some(value)
}

/// Append a frame with a complete payload.
pub(crate) fn put_frame(kind: u64, payload: &[u8], output: &mut Vec<u8>) {
    put_varint(kind, output);
    put_varint(payload.len() as u64, output);
    output.extend_from_slice(payload);
}

/// Append a SETTINGS frame.
pub(crate) fn put_settings(settings: &[(u64, u64)], output: &mut Vec<u8>) {
    let mut payload = Vec::new();
    for &(id, value) in settings {
        put_varint(id, &mut payload);
        put_varint(value, &mut payload);
    }
    put_frame(SETTINGS, &payload, output);
}

/// Parse a SETTINGS payload. HTTP/2 setting identifiers and repeated
/// identifiers are errors (RFC 9114 §7.2.4.1); unknown ones are ignored.
pub(crate) fn parse_settings(payload: &[u8]) -> Result<Vec<(u64, u64)>, ErrorCode> {
    let mut position = 0;
    let mut settings: Vec<(u64, u64)> = Vec::new();
    while position < payload.len() {
        let id = get_varint(payload, &mut position).ok_or(ErrorCode::Frame)?;
        let value = get_varint(payload, &mut position).ok_or(ErrorCode::Frame)?;
        if matches!(id, 0x00 | 0x02..=0x05) || settings.iter().any(|&(seen, _)| seen == id) {
            return Err(ErrorCode::Settings);
        }
        settings.push((id, value));
    }
    Ok(settings)
}

/// What the reader produced.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Frame {
    /// A piece of a DATA payload (never empty).
    Data(Vec<u8>),
    /// A complete frame other than DATA, with its payload. Unknown and
    /// reserved types are skipped and never reported.
    Other(u64, Vec<u8>),
}

#[derive(Debug)]
enum State {
    /// Reading a frame header.
    Header,
    /// Inside a DATA payload with this many bytes left.
    Data(u64),
    /// Buffering a known frame's payload.
    Buffer(u64, u64),
    /// Skipping an unknown frame's payload.
    Skip(u64),
}

/// An incremental frame reader for one stream.
#[derive(Debug)]
pub(crate) struct FrameReader {
    pending: Vec<u8>,
    state: State,
    buffered: Vec<u8>,
    max_frame: u64,
}

impl FrameReader {
    /// A reader that refuses non-DATA frames larger than `max_frame`.
    pub(crate) fn new(max_frame: usize) -> Self {
        Self {
            pending: Vec::new(),
            state: State::Header,
            buffered: Vec::new(),
            max_frame: max_frame as u64,
        }
    }

    /// Whether the input so far ends exactly between frames.
    pub(crate) fn at_boundary(&self) -> bool {
        matches!(self.state, State::Header) && self.pending.is_empty()
    }

    /// Feed stream bytes, appending complete frames (and DATA pieces) to
    /// `frames`.
    pub(crate) fn feed(
        &mut self,
        mut input: &[u8],
        frames: &mut Vec<Frame>,
    ) -> Result<(), ErrorCode> {
        loop {
            match self.state {
                State::Header => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    // A frame header is at most 16 bytes.
                    let take = input.len().min(16 - self.pending.len().min(16));
                    self.pending.extend_from_slice(&input[..take]);
                    let mut position = 0;
                    let header = get_varint(&self.pending, &mut position).and_then(|kind| {
                        get_varint(&self.pending, &mut position).map(|length| (kind, length))
                    });
                    let Some((kind, length)) = header else {
                        if self.pending.len() >= 16 {
                            return Err(ErrorCode::Frame);
                        }
                        input = &input[take..];
                        continue;
                    };
                    // Give back what the header did not use.
                    let unused = self.pending.len() - position;
                    input = &input[take - unused..];
                    self.pending.clear();
                    self.state = match kind {
                        DATA => State::Data(length),
                        // Reserved HTTP/2 frame types (RFC 9114 §7.2.8).
                        0x02 | 0x06 | 0x08 | 0x09 => return Err(ErrorCode::FrameUnexpected),
                        HEADERS | CANCEL_PUSH | SETTINGS | PUSH_PROMISE | GOAWAY | MAX_PUSH_ID => {
                            if length > self.max_frame {
                                return Err(ErrorCode::ExcessiveLoad);
                            }
                            self.buffered.clear();
                            State::Buffer(kind, length)
                        }
                        _ => State::Skip(length),
                    };
                    self.finish_empty(frames);
                }
                State::Data(left) => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    let take = input.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    frames.push(Frame::Data(input[..take].to_vec()));
                    input = &input[take..];
                    let left = left - take as u64;
                    self.state = if left == 0 {
                        State::Header
                    } else {
                        State::Data(left)
                    };
                }
                State::Buffer(kind, left) => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    let take = input.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    self.buffered.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    let left = left - take as u64;
                    if left == 0 {
                        frames.push(Frame::Other(kind, std::mem::take(&mut self.buffered)));
                        self.state = State::Header;
                    } else {
                        self.state = State::Buffer(kind, left);
                    }
                }
                State::Skip(left) => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    let take = input.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    input = &input[take..];
                    let left = left - take as u64;
                    self.state = if left == 0 {
                        State::Header
                    } else {
                        State::Skip(left)
                    };
                }
            }
        }
    }

    /// Report frames whose payload is empty as soon as their header ends.
    fn finish_empty(&mut self, frames: &mut Vec<Frame>) {
        match self.state {
            State::Data(0) | State::Skip(0) => self.state = State::Header,
            State::Buffer(kind, 0) => {
                frames.push(Frame::Other(kind, Vec::new()));
                self.state = State::Header;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip_in_their_shortest_form() {
        for (value, length) in [
            (0, 1),
            (63, 1),
            (64, 2),
            (16383, 2),
            (16384, 4),
            ((1 << 30) - 1, 4),
            (1 << 30, 8),
            (MAX_VARINT, 8),
        ] {
            let mut output = Vec::new();
            put_varint(value, &mut output);
            assert_eq!(output.len(), length, "{value}");
            let mut position = 0;
            assert_eq!(get_varint(&output, &mut position), Some(value));
            assert_eq!(position, length);
        }
        // RFC 9000 Appendix A.1 examples.
        let mut position = 0;
        assert_eq!(
            get_varint(
                &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c],
                &mut position
            ),
            Some(151_288_809_941_952_652)
        );
        let mut position = 0;
        assert_eq!(
            get_varint(&[0x9d, 0x7f, 0x3e, 0x7d], &mut position),
            Some(494_878_333)
        );
        let mut position = 0;
        assert_eq!(get_varint(&[0x7b, 0xbd], &mut position), Some(15_293));
        let mut position = 0;
        assert_eq!(get_varint(&[0x9d, 0x7f], &mut position), None);
        assert_eq!(position, 0);
    }

    fn frames_of(input: &[u8], split: usize) -> Result<Vec<Frame>, ErrorCode> {
        let mut reader = FrameReader::new(1024);
        let mut frames = Vec::new();
        for piece in input.chunks(split.max(1)) {
            reader.feed(piece, &mut frames)?;
        }
        // Merge DATA pieces so splits compare equal.
        let mut merged: Vec<Frame> = Vec::new();
        for frame in frames {
            match (merged.last_mut(), frame) {
                (Some(Frame::Data(previous)), Frame::Data(more)) => previous.extend(more),
                (_, frame) => merged.push(frame),
            }
        }
        Ok(merged)
    }

    #[test]
    fn frames_parse_the_same_at_every_split() {
        let mut input = Vec::new();
        put_frame(HEADERS, b"head", &mut input);
        put_frame(0x21, b"unknown is skipped", &mut input);
        put_frame(DATA, &[7; 300], &mut input);
        put_frame(DATA, b"", &mut input);
        put_settings(&[(SETTINGS_MAX_FIELD_SECTION_SIZE, 1000)], &mut input);
        let whole = frames_of(&input, input.len()).unwrap();
        assert_eq!(
            whole,
            vec![
                Frame::Other(HEADERS, b"head".to_vec()),
                Frame::Data(vec![7; 300]),
                Frame::Other(SETTINGS, vec![0x06, 0x43, 0xe8]),
            ]
        );
        for split in 1..input.len() {
            assert_eq!(frames_of(&input, split).unwrap(), whole, "{split}");
        }
    }

    #[test]
    fn reserved_and_oversized_frames_are_errors() {
        let mut input = Vec::new();
        put_frame(0x06, b"", &mut input);
        assert_eq!(frames_of(&input, 1), Err(ErrorCode::FrameUnexpected));
        let mut input = Vec::new();
        put_frame(HEADERS, &[0; 2000], &mut input);
        assert_eq!(frames_of(&input, 7), Err(ErrorCode::ExcessiveLoad));
        // A large unknown frame is skipped, not buffered.
        let mut input = Vec::new();
        put_frame(0x1f * 7 + 0x21, &[0; 5000], &mut input);
        assert_eq!(frames_of(&input, 100), Ok(Vec::new()));
    }

    #[test]
    fn settings_refuse_http2_identifiers_and_repeats() {
        let mut payload = Vec::new();
        put_varint(SETTINGS_QPACK_MAX_TABLE_CAPACITY, &mut payload);
        put_varint(0, &mut payload);
        put_varint(0x4242, &mut payload);
        put_varint(9, &mut payload);
        assert_eq!(parse_settings(&payload), Ok(vec![(1, 0), (0x4242, 9)]));
        assert_eq!(parse_settings(&[0x02, 0x00]), Err(ErrorCode::Settings));
        assert_eq!(
            parse_settings(&[0x06, 0x01, 0x06, 0x02]),
            Err(ErrorCode::Settings)
        );
        assert_eq!(parse_settings(&[0x06]), Err(ErrorCode::Frame));
    }
}
