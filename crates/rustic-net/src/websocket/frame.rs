//! The WebSocket framing layer (RFC 6455 §5): an incremental frame reader
//! that does not depend on input splits, and frame writers. Used by the
//! client (which masks what it sends and refuses masked input) and by the
//! fixture server (the reverse).

pub(crate) const CONTINUATION: u8 = 0x0;
pub(crate) const TEXT: u8 = 0x1;
pub(crate) const BINARY: u8 = 0x2;
pub(crate) const CLOSE: u8 = 0x8;
pub(crate) const PING: u8 = 0x9;
pub(crate) const PONG: u8 = 0xa;

/// Why input could not be framed; each maps to a close code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameError {
    /// Reserved bits, an unknown opcode, a fragmented or oversized control
    /// frame, a non-minimal or 63-bit length, or masking in the wrong
    /// direction (close code 1002).
    Protocol,
    /// A frame larger than the message limit (close code 1009).
    TooBig,
}

/// One frame with its payload unmasked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Frame {
    pub(crate) fin: bool,
    pub(crate) opcode: u8,
    pub(crate) payload: Vec<u8>,
}

/// Splits a byte stream into frames.
#[derive(Debug)]
pub(crate) struct FrameReader {
    buffer: Vec<u8>,
    /// Whether frames must be masked (server side) or must not be (client).
    expect_masked: bool,
    max_payload: u64,
}

impl FrameReader {
    pub(crate) fn new(expect_masked: bool, max_payload: u64) -> Self {
        Self {
            buffer: Vec::new(),
            expect_masked,
            max_payload,
        }
    }

    pub(crate) fn feed(&mut self, input: &[u8]) {
        self.buffer.extend_from_slice(input);
    }

    /// The next complete frame, `Ok(None)` when more input is needed.
    pub(crate) fn next(&mut self) -> Result<Option<Frame>, FrameError> {
        let buffer = &self.buffer;
        if buffer.len() < 2 {
            return Ok(None);
        }
        let fin = buffer[0] & 0x80 != 0;
        if buffer[0] & 0x70 != 0 {
            return Err(FrameError::Protocol);
        }
        let opcode = buffer[0] & 0x0f;
        if !matches!(opcode, CONTINUATION | TEXT | BINARY | CLOSE | PING | PONG) {
            return Err(FrameError::Protocol);
        }
        let masked = buffer[1] & 0x80 != 0;
        if masked != self.expect_masked {
            return Err(FrameError::Protocol);
        }
        let short = u64::from(buffer[1] & 0x7f);
        let control = opcode >= CLOSE;
        if control && (!fin || short > 125) {
            return Err(FrameError::Protocol);
        }
        let (length, mut offset) = match short {
            126 => {
                if buffer.len() < 4 {
                    return Ok(None);
                }
                let length = u64::from(u16::from_be_bytes([buffer[2], buffer[3]]));
                if length < 126 {
                    return Err(FrameError::Protocol);
                }
                (length, 4)
            }
            127 => {
                if buffer.len() < 10 {
                    return Ok(None);
                }
                let mut bytes = [0; 8];
                bytes.copy_from_slice(&buffer[2..10]);
                let length = u64::from_be_bytes(bytes);
                if length >> 63 != 0 || length <= 0xffff {
                    return Err(FrameError::Protocol);
                }
                (length, 10)
            }
            length => (length, 2),
        };
        if length > self.max_payload {
            return Err(FrameError::TooBig);
        }
        let mask = if masked {
            if buffer.len() < offset + 4 {
                return Ok(None);
            }
            let key = [
                buffer[offset],
                buffer[offset + 1],
                buffer[offset + 2],
                buffer[offset + 3],
            ];
            offset += 4;
            Some(key)
        } else {
            None
        };
        // `length` is at most `max_payload`, which fits memory by contract.
        let Ok(length) = usize::try_from(length) else {
            return Err(FrameError::TooBig);
        };
        let Some(end) = offset.checked_add(length) else {
            return Err(FrameError::TooBig);
        };
        if buffer.len() < end {
            return Ok(None);
        }
        let mut payload = buffer[offset..end].to_vec();
        if let Some(key) = mask {
            apply_mask(&mut payload, key);
        }
        self.buffer.drain(..end);
        Ok(Some(Frame {
            fin,
            opcode,
            payload,
        }))
    }
}

/// XOR `bytes` with the masking key (RFC 6455 §5.3).
pub(crate) fn apply_mask(bytes: &mut [u8], key: [u8; 4]) {
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte ^= key[index % 4];
    }
}

/// Append one frame, masked with `mask` when given.
pub(crate) fn write_frame(
    output: &mut Vec<u8>,
    fin: bool,
    opcode: u8,
    payload: &[u8],
    mask: Option<[u8; 4]>,
) {
    output.push(if fin { 0x80 } else { 0 } | opcode);
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    let length = payload.len();
    if length < 126 {
        output.push(mask_bit | length as u8);
    } else if let Ok(short) = u16::try_from(length) {
        output.push(mask_bit | 126);
        output.extend_from_slice(&short.to_be_bytes());
    } else {
        output.push(mask_bit | 127);
        output.extend_from_slice(&(length as u64).to_be_bytes());
    }
    match mask {
        Some(key) => {
            output.extend_from_slice(&key);
            let start = output.len();
            output.extend_from_slice(payload);
            apply_mask(&mut output[start..], key);
        }
        None => output.extend_from_slice(payload),
    }
}

/// Whether `code` may appear in a received Close frame (RFC 6455 §7.4).
pub(crate) fn is_valid_close_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_at_every_split_with_all_length_forms() {
        for size in [0usize, 5, 125, 126, 65_535, 65_536] {
            let payload: Vec<u8> = (0..size).map(|index| index as u8).collect();
            let mut bytes = Vec::new();
            write_frame(&mut bytes, true, BINARY, &payload, Some([1, 2, 3, 4]));
            write_frame(&mut bytes, true, PING, b"p", Some([9, 9, 9, 9]));
            let splits: Vec<usize> = if size < 200 {
                (0..=bytes.len()).collect()
            } else {
                vec![0, 1, 3, 9, bytes.len() / 2, bytes.len()]
            };
            for split in splits {
                let mut reader = FrameReader::new(true, 1 << 20);
                let mut frames = Vec::new();
                for piece in [&bytes[..split], &bytes[split..]] {
                    reader.feed(piece);
                    while let Some(frame) = reader.next().unwrap() {
                        frames.push(frame);
                    }
                }
                assert_eq!(frames.len(), 2, "size {size} split {split}");
                assert_eq!(frames[0].payload, payload);
                assert_eq!(
                    (frames[1].opcode, frames[1].payload.as_slice()),
                    (PING, &b"p"[..])
                );
            }
        }
    }

    #[test]
    fn malformed_frames_are_refused() {
        let cases: [(&[u8], bool, FrameError); 7] = [
            // Reserved bit.
            (&[0xc1, 0x00], false, FrameError::Protocol),
            // Unknown opcode.
            (&[0x83, 0x00], false, FrameError::Protocol),
            // A masked frame to the client.
            (&[0x81, 0x80, 0, 0, 0, 0], false, FrameError::Protocol),
            // An unmasked frame to the server.
            (&[0x81, 0x00], true, FrameError::Protocol),
            // A fragmented control frame.
            (&[0x09, 0x00], false, FrameError::Protocol),
            // A control frame over 125 bytes.
            (&[0x89, 0x7e, 0x00, 0x7e], false, FrameError::Protocol),
            // A non-minimal 16-bit length.
            (&[0x82, 0x7e, 0x00, 0x05], false, FrameError::Protocol),
        ];
        for (bytes, server, error) in cases {
            let mut reader = FrameReader::new(server, 1 << 20);
            reader.feed(bytes);
            assert_eq!(reader.next(), Err(error), "{bytes:?}");
        }
        let mut reader = FrameReader::new(false, 100);
        reader.feed(&[0x82, 0x7e, 0x01, 0x00]);
        assert_eq!(reader.next(), Err(FrameError::TooBig));
        assert!(is_valid_close_code(1000) && is_valid_close_code(4999));
        assert!(
            !is_valid_close_code(1005) && !is_valid_close_code(1006) && !is_valid_close_code(999)
        );
    }
}
