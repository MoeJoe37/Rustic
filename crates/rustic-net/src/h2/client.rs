//! The client side of one HTTP/2 connection as a state machine without I/O
//! (RFC 9113). The connection thread feeds it socket bytes and takes its
//! output; it reports response heads, body bytes and stream outcomes as
//! [`Event`]s.
//!
//! Flow control is the backpressure mechanism: a stream's receive window
//! is only reopened when its consumer has taken the bytes
//! ([`ClientConnection::release`]), so a stalled consumer stops the peer
//! after one window instead of growing memory.

use std::collections::BTreeMap;

use super::frame::{self, ErrorCode, Frame, FrameReader};
use super::hpack::{self, Decoder, HpackError};
use crate::response::{HttpVersion, ProtocolError, ResponseHead};
use crate::{Headers, Request, TransportLimits};

/// The header table size we advertise (the protocol default).
const HEADER_TABLE_SIZE: usize = 4096;
/// Streams we open at most at once, whatever the server allows.
const MAX_OPEN_STREAMS: usize = 100;

/// Fields that are meaningful only to one HTTP/1.1 connection and must not
/// appear in HTTP/2 messages (RFC 9113 §8.2.2).
fn is_connection_specific(name: &str) -> bool {
    matches!(
        name,
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
    )
}

/// The field list of `request` for HTTP/2 and HTTP/3: pseudo-header
/// fields first, then the request's own fields lower-cased without
/// connection-specific ones (RFC 9113 §8.2.2, RFC 9114 §4.2).
pub(crate) fn request_fields(request: &Request) -> Vec<(String, Vec<u8>)> {
    let mut fields = vec![
        (":method".to_owned(), request.method().as_bytes().to_vec()),
        (
            ":scheme".to_owned(),
            request.url().scheme().as_bytes().to_vec(),
        ),
        (":authority".to_owned(), request.host_field().into_bytes()),
        (":path".to_owned(), request.target().into_bytes()),
    ];
    for (name, value) in request.headers().iter() {
        let name = name.to_ascii_lowercase();
        if is_connection_specific(&name) || name == "host" {
            continue;
        }
        if name == "te" && !value.eq_ignore_ascii_case(b"trailers") {
            continue;
        }
        fields.push((name, value.to_vec()));
    }
    let body = request.body();
    if !body.is_empty() || matches!(request.method(), "POST" | "PUT" | "PATCH") {
        fields.push((
            "content-length".to_owned(),
            body.len().to_string().into_bytes(),
        ));
    }
    if !request.headers().contains("accept-encoding") && !request.headers().contains("range") {
        fields.push((
            "accept-encoding".to_owned(),
            crate::coding::ACCEPT_ENCODING.to_vec(),
        ));
    }
    fields
}

/// How a stream ended, other than normally.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StreamFailure {
    /// The server did not process the request (`REFUSED_STREAM`, or a
    /// `GOAWAY` below the stream): it is safe to retry on a new connection.
    Refused,
    /// The response broke HTTP/2 message rules.
    Malformed(ProtocolError),
    /// The server reset the stream.
    Reset,
}

/// What the connection reports, per stream, in order.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Event {
    /// The final response head.
    Head(u32, ResponseHead),
    /// Body bytes as received (still content-coded). The caller must
    /// [`ClientConnection::release`] them once delivered.
    Data(u32, Vec<u8>),
    /// The response ended normally.
    End(u32),
    /// The stream ended without a complete response.
    Failed(u32, StreamFailure),
}

#[derive(Debug)]
struct Stream {
    body: Vec<u8>,
    sent: usize,
    end_sent: bool,
    send_window: i64,
    recv_window: i64,
    unreleased: i64,
    head: bool,
    interim: usize,
    end_received: bool,
    head_request: bool,
    content_length: Option<u64>,
    received: u64,
}

/// A field block being collected across CONTINUATION frames.
#[derive(Debug)]
struct Continuation {
    stream: u32,
    block: Vec<u8>,
    end_stream: bool,
}

/// One client connection. See the module documentation.
#[derive(Debug)]
pub(crate) struct ClientConnection {
    reader: FrameReader,
    decoder: Decoder,
    output: Vec<u8>,
    streams: BTreeMap<u32, Stream>,
    next_stream: u32,
    // Peer settings.
    peer_max_frame: usize,
    peer_initial_window: i64,
    peer_max_streams: usize,
    peer_settings_seen: bool,
    // Our settings.
    stream_window: i64,
    connection_window: i64,
    max_list: usize,
    max_fields: usize,
    max_interim: usize,
    max_block: usize,
    // Connection flow control.
    send_window: i64,
    recv_window: i64,
    unreleased: i64,
    continuation: Option<Continuation>,
    /// The last stream id of a received GOAWAY.
    goaway: Option<u32>,
    /// A connection error has been sent; nothing more is processed.
    failed: bool,
}

impl ClientConnection {
    /// A connection under `limits`; the preface and our settings are
    /// queued as output.
    pub(crate) fn new(limits: &TransportLimits) -> Self {
        let stream_window = i64::try_from(limits.buffer_window)
            .unwrap_or(frame::MAX_WINDOW)
            .clamp(1, frame::MAX_WINDOW);
        // The connection window only needs to cover the streams' windows;
        // at least 1 MiB keeps many small streams moving.
        let connection_window =
            (stream_window.saturating_mul(16)).clamp(1 << 20, frame::MAX_WINDOW);
        let max_list = limits.max_head_bytes;
        let mut output = frame::PREFACE.to_vec();
        frame::write_settings(
            &mut output,
            &[
                (frame::SETTINGS_HEADER_TABLE_SIZE, HEADER_TABLE_SIZE as u32),
                (frame::SETTINGS_ENABLE_PUSH, 0),
                (frame::SETTINGS_MAX_CONCURRENT_STREAMS, 0),
                (frame::SETTINGS_INITIAL_WINDOW_SIZE, stream_window as u32),
                (
                    frame::SETTINGS_MAX_HEADER_LIST_SIZE,
                    u32::try_from(max_list).unwrap_or(u32::MAX),
                ),
            ],
        );
        if connection_window > frame::DEFAULT_WINDOW {
            frame::write_window_update(
                &mut output,
                0,
                (connection_window - frame::DEFAULT_WINDOW) as u32,
            );
        }
        Self {
            reader: FrameReader::new(frame::DEFAULT_MAX_FRAME),
            decoder: Decoder::new(HEADER_TABLE_SIZE),
            output,
            streams: BTreeMap::new(),
            next_stream: 1,
            peer_max_frame: frame::DEFAULT_MAX_FRAME,
            peer_initial_window: frame::DEFAULT_WINDOW,
            peer_max_streams: MAX_OPEN_STREAMS,
            peer_settings_seen: false,
            stream_window,
            connection_window,
            max_list,
            max_fields: limits.max_header_count,
            max_interim: limits.max_interim_responses,
            // A compressed block is never larger than a generous multiple
            // of the decoded limit.
            max_block: max_list.saturating_add(frame::DEFAULT_MAX_FRAME),
            send_window: frame::DEFAULT_WINDOW,
            recv_window: connection_window,
            unreleased: 0,
            continuation: None,
            goaway: None,
            failed: false,
        }
    }

    /// Bytes to write to the socket.
    pub(crate) fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Whether another stream may be opened now.
    pub(crate) fn can_open(&self) -> bool {
        !self.failed
            && self.goaway.is_none()
            && self.streams.len() < self.peer_max_streams.min(MAX_OPEN_STREAMS)
            && self.next_stream < (1 << 31)
    }

    /// Whether the connection will never open another stream.
    pub(crate) fn is_draining(&self) -> bool {
        self.failed || self.goaway.is_some() || self.next_stream >= (1 << 31)
    }

    /// Open streams.
    #[cfg(test)]
    pub(crate) fn active(&self) -> usize {
        self.streams.len()
    }

    /// Send `request` on a new stream and return its id. The caller checks
    /// [`Self::can_open`] first.
    pub(crate) fn open(&mut self, request: &Request) -> u32 {
        let id = self.next_stream;
        self.next_stream += 2;
        let fields = request_fields(request);
        let block = hpack::encode(
            fields
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_slice())),
        );
        let body = request.body();
        let end_stream = body.is_empty();
        frame::write_headers(
            &mut self.output,
            id,
            &block,
            end_stream,
            self.peer_max_frame,
        );
        self.streams.insert(
            id,
            Stream {
                body: body.to_vec(),
                sent: 0,
                end_sent: end_stream,
                send_window: self.peer_initial_window,
                recv_window: self.stream_window,
                unreleased: 0,
                head: false,
                interim: 0,
                end_received: false,
                head_request: request.is_head(),
                content_length: None,
                received: 0,
            },
        );
        self.pump();
        id
    }

    /// The consumer took `bytes` of stream `id`'s data: reopen its window.
    pub(crate) fn release(&mut self, id: u32, bytes: usize) {
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        stream.unreleased += i64::try_from(bytes).unwrap_or(i64::MAX);
        if stream.unreleased >= self.stream_window / 2 && !stream.end_received {
            let increment = stream.unreleased;
            stream.unreleased = 0;
            stream.recv_window += increment;
            frame::write_window_update(&mut self.output, id, increment as u32);
        }
    }

    /// Stop stream `id` locally (cancellation, a timeout or a local limit).
    pub(crate) fn reset(&mut self, id: u32, code: ErrorCode) {
        if self.streams.remove(&id).is_some() {
            frame::write_reset(&mut self.output, id, code);
        }
    }

    /// Forget a stream that delivered its final event.
    fn finish(&mut self, id: u32) {
        self.streams.remove(&id);
    }

    /// Send GOAWAY and stop opening streams (graceful close).
    pub(crate) fn close(&mut self) {
        if !self.failed {
            frame::write_goaway(&mut self.output, 0, ErrorCode::NoError);
            self.failed = true;
        }
    }

    /// Process socket input. A connection error is returned once, after a
    /// GOAWAY with its code has been queued; every open stream has then
    /// failed.
    pub(crate) fn receive(&mut self, input: &[u8]) -> Result<Vec<Event>, ErrorCode> {
        if self.failed {
            return Ok(Vec::new());
        }
        self.reader.feed(input);
        let mut events = Vec::new();
        loop {
            let next = match self.reader.next() {
                Ok(Some(frame)) => self.frame(frame, &mut events),
                Ok(None) => break,
                Err(code) => Err(code),
            };
            if let Err(code) = next {
                let last = self.next_stream.saturating_sub(2);
                frame::write_goaway(&mut self.output, last, code);
                self.failed = true;
                return Err(code);
            }
        }
        self.pump();
        Ok(events)
    }

    fn frame(&mut self, frame: Frame, events: &mut Vec<Event>) -> Result<(), ErrorCode> {
        if self.continuation.as_ref().is_some_and(|continuation| {
            frame.kind != frame::CONTINUATION || frame.stream != continuation.stream
        }) {
            return Err(ErrorCode::Protocol);
        }
        if !self.peer_settings_seen
            && (frame.kind != frame::SETTINGS || frame.flags & frame::ACK != 0)
        {
            return Err(ErrorCode::Protocol);
        }
        match frame.kind {
            frame::DATA => self.data(&frame, events),
            frame::HEADERS => {
                self.check_stream_frame(&frame)?;
                let content = frame::unpad(&frame)?.to_vec();
                self.collect_block(frame.stream, content, frame.flags, events)
            }
            frame::CONTINUATION => {
                let Some(mut continuation) = self.continuation.take() else {
                    return Err(ErrorCode::Protocol);
                };
                continuation.block.extend_from_slice(&frame.payload);
                if continuation.block.len() > self.max_block {
                    return Err(ErrorCode::EnhanceYourCalm);
                }
                if frame.flags & frame::END_HEADERS != 0 {
                    self.block(
                        continuation.stream,
                        &continuation.block,
                        continuation.end_stream,
                        events,
                    )
                } else {
                    self.continuation = Some(continuation);
                    Ok(())
                }
            }
            frame::PRIORITY => {
                if frame.stream == 0 {
                    return Err(ErrorCode::Protocol);
                }
                if frame.payload.len() != 5 {
                    // A stream error; the stream (if ours) cannot continue.
                    self.stream_error(frame.stream, ErrorCode::FrameSize, events);
                }
                Ok(())
            }
            frame::RST_STREAM => {
                self.check_stream_frame(&frame)?;
                if frame.payload.len() != 4 {
                    return Err(ErrorCode::FrameSize);
                }
                let code = ErrorCode::from_u32(u32::from_be_bytes([
                    frame.payload[0],
                    frame.payload[1],
                    frame.payload[2],
                    frame.payload[3],
                ]));
                if self.streams.remove(&frame.stream).is_some() {
                    events.push(Event::Failed(
                        frame.stream,
                        if code == ErrorCode::RefusedStream {
                            StreamFailure::Refused
                        } else {
                            StreamFailure::Reset
                        },
                    ));
                }
                Ok(())
            }
            frame::SETTINGS => self.settings(&frame),
            frame::PUSH_PROMISE => Err(ErrorCode::Protocol),
            frame::PING => {
                if frame.stream != 0 {
                    return Err(ErrorCode::Protocol);
                }
                if frame.payload.len() != 8 {
                    return Err(ErrorCode::FrameSize);
                }
                if frame.flags & frame::ACK == 0 {
                    frame::write_frame(
                        &mut self.output,
                        frame::PING,
                        frame::ACK,
                        0,
                        &frame.payload,
                    );
                }
                Ok(())
            }
            frame::GOAWAY => {
                if frame.stream != 0 {
                    return Err(ErrorCode::Protocol);
                }
                if frame.payload.len() < 8 {
                    return Err(ErrorCode::FrameSize);
                }
                let last = u32::from_be_bytes([
                    frame.payload[0],
                    frame.payload[1],
                    frame.payload[2],
                    frame.payload[3],
                ]) & 0x7fff_ffff;
                let last = self.goaway.map_or(last, |earlier| earlier.min(last));
                self.goaway = Some(last);
                let refused: Vec<u32> = self.streams.range(last + 1..).map(|(&id, _)| id).collect();
                for id in refused {
                    self.streams.remove(&id);
                    events.push(Event::Failed(id, StreamFailure::Refused));
                }
                Ok(())
            }
            frame::WINDOW_UPDATE => self.window_update(&frame, events),
            // Unknown frame types are ignored (RFC 9113 §4.1).
            _ => Ok(()),
        }
    }

    /// Frames that must name a stream we opened (or one that is closed).
    fn check_stream_frame(&self, frame: &Frame) -> Result<(), ErrorCode> {
        if frame.stream == 0 || frame.stream % 2 == 0 || frame.stream >= self.next_stream {
            // Stream 0, server-initiated streams (push is disabled) and
            // idle streams.
            return Err(ErrorCode::Protocol);
        }
        Ok(())
    }

    fn data(&mut self, frame: &Frame, events: &mut Vec<Event>) -> Result<(), ErrorCode> {
        self.check_stream_frame(frame)?;
        let length = frame.payload.len() as i64;
        self.recv_window -= length;
        if self.recv_window < 0 {
            return Err(ErrorCode::FlowControl);
        }
        // Connection-level credit is returned at once: per-stream windows
        // bound what is buffered.
        self.unreleased += length;
        if self.unreleased >= self.connection_window / 2 {
            frame::write_window_update(&mut self.output, 0, self.unreleased as u32);
            self.recv_window += self.unreleased;
            self.unreleased = 0;
        }
        let content = frame::unpad(frame)?;
        let padding = frame.payload.len() - content.len();
        let id = frame.stream;
        let Some(stream) = self.streams.get_mut(&id) else {
            // A stream we reset or finished: frames in flight are dropped.
            return Ok(());
        };
        stream.recv_window -= length;
        if stream.recv_window < 0 {
            self.stream_error(id, ErrorCode::FlowControl, events);
            return Ok(());
        }
        if !stream.head || stream.end_received {
            self.stream_error(id, ErrorCode::Protocol, events);
            return Ok(());
        }
        // Padding is never delivered, so it is released now.
        stream.unreleased += padding as i64;
        stream.received += content.len() as u64;
        if stream.head_request && !content.is_empty()
            || stream
                .content_length
                .is_some_and(|length| stream.received > length)
        {
            self.malformed(id, ProtocolError::InvalidContentLength, events);
            return Ok(());
        }
        if !content.is_empty() {
            events.push(Event::Data(id, content.to_vec()));
        }
        if frame.flags & frame::END_STREAM != 0 {
            self.end(id, events);
        }
        Ok(())
    }

    fn end(&mut self, id: u32, events: &mut Vec<Event>) {
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        stream.end_received = true;
        if !stream.head_request
            && stream
                .content_length
                .is_some_and(|length| length != stream.received)
        {
            self.malformed(id, ProtocolError::InvalidContentLength, events);
            return;
        }
        events.push(Event::End(id));
        if stream.end_sent {
            self.finish(id);
        } else {
            // The server answered before reading the whole body; it is
            // done with the stream (RFC 9113 §8.1).
            self.reset(id, ErrorCode::NoError);
        }
    }

    fn collect_block(
        &mut self,
        stream: u32,
        content: Vec<u8>,
        flags: u8,
        events: &mut Vec<Event>,
    ) -> Result<(), ErrorCode> {
        let end_stream = flags & frame::END_STREAM != 0;
        if content.len() > self.max_block {
            return Err(ErrorCode::EnhanceYourCalm);
        }
        if flags & frame::END_HEADERS != 0 {
            self.block(stream, &content, end_stream, events)
        } else {
            self.continuation = Some(Continuation {
                stream,
                block: content,
                end_stream,
            });
            Ok(())
        }
    }

    /// A complete field block. HPACK state must be updated even for
    /// streams we already reset.
    fn block(
        &mut self,
        id: u32,
        block: &[u8],
        end_stream: bool,
        events: &mut Vec<Event>,
    ) -> Result<(), ErrorCode> {
        let fields = match self.decoder.decode(block, self.max_list, self.max_fields) {
            Ok(fields) => fields,
            Err(HpackError::Compression) => return Err(ErrorCode::Compression),
            Err(HpackError::TooLarge) => {
                // The table stayed consistent only if decoding finished;
                // a partial decode leaves it unknown.
                return Err(ErrorCode::Compression);
            }
        };
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        if stream.head {
            // Trailers: must end the stream and carry no pseudo-fields.
            if !end_stream || fields.iter().any(|(name, _)| name.first() == Some(&b':')) {
                self.malformed(id, ProtocolError::InvalidTrailer, events);
                return Ok(());
            }
            self.end(id, events);
            return Ok(());
        }
        let head = match parse_head(&fields, HttpVersion::Http2) {
            Ok(head) => head,
            Err(error) => {
                self.malformed(id, error, events);
                return Ok(());
            }
        };
        let Some(head) = head else {
            // An interim response.
            stream.interim += 1;
            if stream.interim > self.max_interim || end_stream {
                self.malformed(id, ProtocolError::TooManyInterimResponses, events);
            }
            return Ok(());
        };
        let content_length = match head.headers().get("content-length") {
            None => None,
            Some(value) => match std::str::from_utf8(value)
                .ok()
                .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|text| text.parse::<u64>().ok())
            {
                Some(length) if head.headers().get_all("content-length").count() == 1 => {
                    Some(length)
                }
                _ => {
                    self.malformed(id, ProtocolError::InvalidContentLength, events);
                    return Ok(());
                }
            },
        };
        stream.head = true;
        stream.content_length = content_length;
        // 204 and 304 responses never have content.
        if matches!(head.status(), 204 | 304) {
            stream.content_length = Some(0);
            stream.head_request = true;
        }
        events.push(Event::Head(id, head));
        if end_stream {
            self.end(id, events);
        }
        Ok(())
    }

    fn settings(&mut self, frame: &Frame) -> Result<(), ErrorCode> {
        if frame.stream != 0 {
            return Err(ErrorCode::Protocol);
        }
        if frame.flags & frame::ACK != 0 {
            if !frame.payload.is_empty() {
                return Err(ErrorCode::FrameSize);
            }
            return Ok(());
        }
        if frame.payload.len() % 6 != 0 {
            return Err(ErrorCode::FrameSize);
        }
        self.peer_settings_seen = true;
        for setting in frame.payload.chunks(6) {
            let id = u16::from_be_bytes([setting[0], setting[1]]);
            let value = u32::from_be_bytes([setting[2], setting[3], setting[4], setting[5]]);
            match id {
                frame::SETTINGS_ENABLE_PUSH if value > 1 => return Err(ErrorCode::Protocol),
                frame::SETTINGS_MAX_CONCURRENT_STREAMS => {
                    self.peer_max_streams = usize::try_from(value).unwrap_or(usize::MAX);
                }
                frame::SETTINGS_INITIAL_WINDOW_SIZE => {
                    let value = i64::from(value);
                    if value > frame::MAX_WINDOW {
                        return Err(ErrorCode::FlowControl);
                    }
                    let delta = value - self.peer_initial_window;
                    self.peer_initial_window = value;
                    for stream in self.streams.values_mut() {
                        stream.send_window += delta;
                        if stream.send_window > frame::MAX_WINDOW {
                            return Err(ErrorCode::FlowControl);
                        }
                    }
                }
                frame::SETTINGS_MAX_FRAME_SIZE => {
                    if !(frame::DEFAULT_MAX_FRAME as u32..=frame::LARGEST_MAX_FRAME)
                        .contains(&value)
                    {
                        return Err(ErrorCode::Protocol);
                    }
                    self.peer_max_frame = value as usize;
                }
                // The header table size only limits our encoder, which
                // never indexes; the list size is advisory.
                _ => {}
            }
        }
        frame::write_frame(&mut self.output, frame::SETTINGS, frame::ACK, 0, &[]);
        Ok(())
    }

    fn window_update(&mut self, frame: &Frame, events: &mut Vec<Event>) -> Result<(), ErrorCode> {
        if frame.payload.len() != 4 {
            return Err(ErrorCode::FrameSize);
        }
        let increment = i64::from(
            u32::from_be_bytes([
                frame.payload[0],
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]) & 0x7fff_ffff,
        );
        if frame.stream == 0 {
            if increment == 0 {
                return Err(ErrorCode::Protocol);
            }
            self.send_window += increment;
            if self.send_window > frame::MAX_WINDOW {
                return Err(ErrorCode::FlowControl);
            }
            return Ok(());
        }
        self.check_stream_frame(frame)?;
        let id = frame.stream;
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        if increment == 0 {
            self.stream_error(id, ErrorCode::Protocol, events);
            return Ok(());
        }
        stream.send_window += increment;
        if stream.send_window > frame::MAX_WINDOW {
            self.stream_error(id, ErrorCode::FlowControl, events);
        }
        Ok(())
    }

    /// Send as much request body as the windows allow.
    fn pump(&mut self) {
        for (&id, stream) in &mut self.streams {
            while !stream.end_sent {
                let remaining = stream.body.len() - stream.sent;
                let allowed = stream
                    .send_window
                    .min(self.send_window)
                    .min(self.peer_max_frame as i64);
                if allowed <= 0 && remaining > 0 {
                    break;
                }
                let count = remaining.min(usize::try_from(allowed.max(0)).unwrap_or(0));
                let end = stream.sent + count == stream.body.len();
                frame::write_frame(
                    &mut self.output,
                    frame::DATA,
                    if end { frame::END_STREAM } else { 0 },
                    id,
                    &stream.body[stream.sent..stream.sent + count],
                );
                stream.sent += count;
                stream.send_window -= count as i64;
                self.send_window -= count as i64;
                if end {
                    stream.end_sent = true;
                    stream.body = Vec::new();
                }
            }
        }
    }

    fn stream_error(&mut self, id: u32, code: ErrorCode, events: &mut Vec<Event>) {
        if self.streams.contains_key(&id) {
            self.reset(id, code);
            events.push(Event::Failed(
                id,
                StreamFailure::Malformed(ProtocolError::Http2),
            ));
        }
    }

    fn malformed(&mut self, id: u32, error: ProtocolError, events: &mut Vec<Event>) {
        if self.streams.contains_key(&id) {
            self.reset(id, ErrorCode::Protocol);
            events.push(Event::Failed(id, StreamFailure::Malformed(error)));
        }
    }
}

/// Check a response field list (RFC 9113 §8.3.2): the final head, or
/// `None` for an interim 1xx response.
pub(crate) fn parse_head(
    fields: &[hpack::Field],
    version: HttpVersion,
) -> Result<Option<ResponseHead>, ProtocolError> {
    let mut status = None;
    let mut headers = Headers::new();
    let mut regular = false;
    for (name, value) in fields {
        if name.first() == Some(&b':') {
            if regular || name.as_slice() != b":status" || status.is_some() {
                return Err(ProtocolError::InvalidHeader);
            }
            if value.len() != 3 || !value.iter().all(u8::is_ascii_digit) {
                return Err(ProtocolError::InvalidStatusLine);
            }
            status = Some(
                u16::from(value[0] - b'0') * 100
                    + u16::from(value[1] - b'0') * 10
                    + u16::from(value[2] - b'0'),
            );
            continue;
        }
        regular = true;
        let name = std::str::from_utf8(name).map_err(|_| ProtocolError::InvalidHeader)?;
        if name.bytes().any(|byte| byte.is_ascii_uppercase()) || is_connection_specific(name) {
            return Err(ProtocolError::InvalidHeader);
        }
        if name == "te" {
            return Err(ProtocolError::InvalidHeader);
        }
        headers
            .append(name, value)
            .map_err(|_| ProtocolError::InvalidHeader)?;
    }
    let status = status.ok_or(ProtocolError::InvalidStatusLine)?;
    match status {
        101 => Err(ProtocolError::UnexpectedUpgrade),
        100..=199 => Ok(None),
        _ => ResponseHead::from_parts(version, status, Vec::new(), headers).map(Some),
    }
}

#[cfg(test)]
mod tests;
