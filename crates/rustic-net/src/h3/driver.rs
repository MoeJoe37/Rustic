//! The thread that drives one HTTP/3 connection (ADR 0106).
//!
//! QUIC itself is `quinn-proto`, a state machine without I/O: this
//! thread owns a connected UDP socket, feeds datagrams and timers to it
//! and sends what it produces, exactly as the HTTP/2 thread owns a TLS
//! socket (ADR 0052: blocking sockets with short timeouts, no async
//! runtime). HTTP/3 framing and QPACK above it are Rustic code.
//!
//! The first job connects. If the handshake does not complete (UDP
//! blocked, nothing listening, a certificate QUIC refuses, a timeout),
//! the alternative is marked broken and every job falls back to TCP,
//! where the normal HTTP/2 or HTTP/1.1 path reports any real error. Once
//! connected, the thread registers in the [`Pool`] like an HTTP/2
//! connection and serves every job for its key as a request stream.
//!
//! Backpressure: a request stream is only read while its delivery queue
//! is short, and QUIC only extends the stream's flow-control window as
//! bytes are read, so a slow consumer stops its own stream.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn_proto::crypto::rustls::QuicClientConfig;
use quinn_proto::{
    ClientConfig, Connection, ConnectionError, ConnectionHandle, DatagramEvent, Dir, Endpoint,
    EndpointConfig, Event, IdleTimeout, ReadError, ReadableError, StreamId, TransportConfig,
    VarInt, WriteError,
};

use super::alt_svc::AltKey;
use super::frame::{self, ErrorCode, Frame, FrameReader};
use super::qpack;
use crate::coding::ContentDecoder;
use crate::h2::client::{parse_head, request_fields};
use crate::h2::pool::{Entry, Job, Pool, PoolKey, Spawn, deliver_events};
use crate::response::{HttpVersion, ProtocolError};
use crate::transport::{TimeoutKind, TransportError};
use crate::{NetEvent, TransportLimits};

/// Events queued per stream before the stream stops being read.
const MAX_PENDING: usize = 4;
/// Server-initiated unidirectional streams we allow at once (control,
/// QPACK encoder and decoder, and room for grease).
const MAX_PEER_UNI_STREAMS: u32 = 8;
/// Control-stream frames larger than this are refused.
const MAX_CONTROL_FRAME: usize = 16 * 1024;
/// Bytes read at most from a stream whose contents we discard.
const MAX_DISCARDED: usize = 64 * 1024;
/// Datagrams processed per wake before the loop runs again.
const MAX_DATAGRAMS_PER_WAKE: usize = 64;
/// The largest UDP payload we receive.
const MAX_DATAGRAM: usize = 65_535;

/// What a new HTTP/3 connection needs.
pub(crate) struct Start {
    pub(crate) limits: TransportLimits,
    pub(crate) pool: Arc<Pool>,
    /// The pool key: the UDP address and the QUIC configuration.
    pub(crate) key: PoolKey,
    /// Where the alternative was learned.
    pub(crate) alt_key: AltKey,
    pub(crate) server_name: String,
    pub(crate) crypto: Arc<QuicClientConfig>,
    /// Runs a job over TCP instead.
    pub(crate) fallback: Spawn,
}

/// Connect on a new thread and serve `first`, then whatever the pool
/// hands the connection.
pub(crate) fn start(first: Job, start: Start) -> Result<(), TransportError> {
    std::thread::Builder::new()
        .name("rustic-net h3".to_owned())
        .spawn(move || run(first, &start))
        .map(|_| ())
        .map_err(|error| TransportError::Io(error.kind()))
}

fn transport_config(limits: &TransportLimits) -> TransportConfig {
    let window = u32::try_from(limits.buffer_window)
        .unwrap_or(u32::MAX)
        .max(1024);
    let mut config = TransportConfig::default();
    config
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(MAX_PEER_UNI_STREAMS))
        .stream_receive_window(VarInt::from_u32(window))
        .receive_window(VarInt::from_u32(window.saturating_mul(16).max(1 << 20)))
        .max_idle_timeout(IdleTimeout::try_from(limits.idle_timeout).ok())
        .keep_alive_interval(Some(limits.idle_timeout / 3).filter(|every| !every.is_zero()));
    config
}

/// The UDP socket and QUIC state of one connection.
struct Quic {
    socket: UdpSocket,
    remote: SocketAddr,
    endpoint: Endpoint,
    handle: ConnectionHandle,
    connection: Connection,
    send_buffer: Vec<u8>,
    receive_buffer: Vec<u8>,
}

impl Quic {
    fn open(start: &Start) -> io::Result<Self> {
        let remote = start.key.address;
        let local: SocketAddr = if remote.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let socket = UdpSocket::bind(local)?;
        socket.connect(remote)?;
        let mut endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, true, None);
        let mut config = ClientConfig::new(Arc::clone(&start.crypto) as Arc<_>);
        config.transport_config(Arc::new(transport_config(&start.limits)));
        let (handle, connection) = endpoint
            .connect(Instant::now(), config, remote, &start.server_name)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(Self {
            socket,
            remote,
            endpoint,
            handle,
            connection,
            send_buffer: Vec::new(),
            receive_buffer: vec![0; MAX_DATAGRAM],
        })
    }

    /// Send every datagram QUIC has queued. A full socket buffer drops
    /// the datagram: QUIC recovers it like any loss.
    fn flush(&mut self) -> io::Result<()> {
        let now = Instant::now();
        loop {
            self.send_buffer.clear();
            let Some(transmit) = self.connection.poll_transmit(now, 1, &mut self.send_buffer)
            else {
                return Ok(());
            };
            match self.socket.send(&self.send_buffer[..transmit.size]) {
                Ok(_) => {}
                Err(error) if waits(&error) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    /// Wait at most `wait` for datagrams, feed them to QUIC, and fire
    /// due timers. A refused port (ICMP unreachable) is an error.
    fn receive(&mut self, wait: Duration) -> io::Result<()> {
        let now = Instant::now();
        let wait = match self.connection.poll_timeout() {
            Some(timer) => wait.min(timer.saturating_duration_since(now)),
            None => wait,
        }
        .max(Duration::from_millis(1));
        self.socket.set_read_timeout(Some(wait))?;
        let mut received = 0;
        loop {
            match self.socket.recv(&mut self.receive_buffer) {
                Ok(length) => self.datagram(length),
                Err(error) if waits(&error) => break,
                Err(error) => return Err(error),
            }
            received += 1;
            if received == 1 {
                self.socket.set_nonblocking(true)?;
            }
            if received >= MAX_DATAGRAMS_PER_WAKE {
                break;
            }
        }
        if received > 0 {
            self.socket.set_nonblocking(false)?;
        }
        let now = Instant::now();
        if self
            .connection
            .poll_timeout()
            .is_some_and(|timer| timer <= now)
        {
            self.connection.handle_timeout(now);
        }
        self.endpoint_events();
        Ok(())
    }

    fn datagram(&mut self, length: usize) {
        let data = BytesMut::from(&self.receive_buffer[..length]);
        let mut response = Vec::new();
        match self
            .endpoint
            .handle(Instant::now(), self.remote, None, None, data, &mut response)
        {
            Some(DatagramEvent::ConnectionEvent(handle, event)) if handle == self.handle => {
                self.connection.handle_event(event);
            }
            Some(DatagramEvent::Response(transmit)) => {
                let _ = self.socket.send(&response[..transmit.size]);
            }
            _ => {}
        }
        self.endpoint_events();
    }

    fn endpoint_events(&mut self) {
        while let Some(event) = self.connection.poll_endpoint_events() {
            if let Some(event) = self.endpoint.handle_event(self.handle, event) {
                self.connection.handle_event(event);
            }
        }
    }

    fn close(&mut self, code: ErrorCode) {
        self.connection.close(
            Instant::now(),
            VarInt::from_u64(code.code()).unwrap_or(VarInt::from_u32(0)),
            Bytes::new(),
        );
        let _ = self.flush();
    }
}

fn waits(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

fn code(error: ErrorCode) -> VarInt {
    VarInt::from_u64(error.code()).unwrap_or(VarInt::from_u32(0))
}

/// How a stream read ended.
enum ReadEnd {
    /// More may follow.
    Open,
    /// The peer finished the stream.
    Finished,
    /// The peer reset the stream with this code.
    Reset(u64),
    /// The stream is gone (already finished or stopped).
    Closed,
}

/// Read at most `max` bytes of `id`.
fn read(connection: &mut Connection, id: StreamId, max: usize) -> (Vec<u8>, ReadEnd) {
    let mut bytes = Vec::new();
    let mut stream = connection.recv_stream(id);
    let mut chunks = match stream.read(true) {
        Ok(chunks) => chunks,
        Err(ReadableError::ClosedStream | ReadableError::IllegalOrderedRead) => {
            return (bytes, ReadEnd::Closed);
        }
    };
    let end = loop {
        let room = max.saturating_sub(bytes.len());
        if room == 0 {
            break ReadEnd::Open;
        }
        match chunks.next(room) {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk.bytes),
            Ok(None) => break ReadEnd::Finished,
            Err(ReadError::Blocked) => break ReadEnd::Open,
            Err(ReadError::Reset(code)) => break ReadEnd::Reset(code.into_inner()),
        }
    };
    let _ = chunks.finalize();
    (bytes, end)
}

fn run(first: Job, start: &Start) {
    let mut waiting = VecDeque::from([first]);
    let port = start.key.address.port();
    let fall_back = |waiting: VecDeque<Job>| {
        start
            .pool
            .alternatives
            .mark_broken(&start.alt_key, port, Instant::now());
        for job in waiting {
            (start.fallback)(job);
        }
    };
    let Ok(mut quic) = Quic::open(start) else {
        return fall_back(waiting);
    };
    let deadline = Instant::now() + start.limits.connect_timeout;
    loop {
        if quic.flush().is_err() {
            return fall_back(waiting);
        }
        let mut connected = false;
        while let Some(event) = quic.connection.poll() {
            match event {
                Event::Connected => {
                    connected = true;
                    break;
                }
                Event::ConnectionLost { .. } => return fall_back(waiting),
                _ => {}
            }
        }
        if connected {
            break;
        }
        // Jobs cancelled while connecting end here; the rest wait.
        waiting.retain(|job| {
            let stopped = job.sink.stopped();
            if stopped {
                let _ = job
                    .sink
                    .producer
                    .try_push(NetEvent::Failed(TransportError::Cancelled));
            }
            !stopped
        });
        if waiting.is_empty() {
            quic.close(ErrorCode::NoError);
            return;
        }
        if Instant::now() >= deadline || quic.receive(start.limits.poll_interval).is_err() {
            quic.close(ErrorCode::NoError);
            return fall_back(waiting);
        }
    }
    start.pool.alternatives.mark_working(&start.alt_key, port);
    let entry = Arc::new(Entry::default());
    start.pool.register(start.key.clone(), Arc::clone(&entry));
    let mut driver = Driver::new(start, waiting);
    let ending = driver.run(&mut quic, &entry);
    let mut leftovers = entry.close();
    start.pool.remove(&start.key, &entry);
    leftovers.extend(driver.waiting.drain(..));
    for (_, mut stream) in driver.streams.drain() {
        if !stream.done {
            stream.fail(ending.unwrap_or(TransportError::Protocol(ProtocolError::Truncated)));
        }
        deliver_events(&stream.job, stream.pending.drain(..));
    }
    if !quic.connection.is_closed() {
        quic.close(ErrorCode::NoError);
    }
    for job in leftovers {
        (start.fallback)(job);
    }
}

/// One request stream.
struct Request {
    job: Job,
    /// HEADERS and DATA frames of the request, and how much was written.
    output: Vec<u8>,
    written: usize,
    /// FIN sent, or the peer stopped the send side.
    send_done: bool,
    reader: FrameReader,
    pending: VecDeque<NetEvent>,
    content: Option<ContentDecoder>,
    head: bool,
    interim: usize,
    trailers: bool,
    /// The response has no content (HEAD, 204, 304).
    no_content: bool,
    content_length: Option<u64>,
    received: u64,
    /// The final event is queued.
    done: bool,
    last_progress: Instant,
}

impl Request {
    fn fail(&mut self, error: TransportError) {
        self.pending.push_back(NetEvent::Failed(error));
        self.done = true;
    }
}

/// What a server-initiated unidirectional stream carries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UniKind {
    Control,
    Encoder,
    Decoder,
}

struct Uni {
    kind: Option<UniKind>,
    prefix: Vec<u8>,
    reader: FrameReader,
    discarded: usize,
}

/// A connection-level failure: close with this code.
type ConnectionFailure = ErrorCode;

struct Driver<'a> {
    start: &'a Start,
    streams: HashMap<StreamId, Request>,
    waiting: VecDeque<Job>,
    control: Option<StreamId>,
    control_output: Vec<u8>,
    control_written: usize,
    uni: HashMap<StreamId, Uni>,
    seen: Vec<UniKind>,
    settings: bool,
    goaway: Option<u64>,
    idle_since: Instant,
}

impl<'a> Driver<'a> {
    fn new(start: &'a Start, waiting: VecDeque<Job>) -> Self {
        let mut control_output = Vec::new();
        frame::put_varint(frame::CONTROL_STREAM, &mut control_output);
        frame::put_settings(
            &[
                (frame::SETTINGS_QPACK_MAX_TABLE_CAPACITY, 0),
                (frame::SETTINGS_QPACK_BLOCKED_STREAMS, 0),
                (
                    frame::SETTINGS_MAX_FIELD_SECTION_SIZE,
                    start.limits.max_head_bytes as u64,
                ),
            ],
            &mut control_output,
        );
        Self {
            start,
            streams: HashMap::new(),
            waiting,
            control: None,
            control_output,
            control_written: 0,
            uni: HashMap::new(),
            seen: Vec::new(),
            settings: false,
            goaway: None,
            idle_since: Instant::now(),
        }
    }

    /// The connection loop: the error that ended it, or `None` for a
    /// graceful end.
    fn run(&mut self, quic: &mut Quic, entry: &Entry) -> Option<TransportError> {
        let limits = self.start.limits.clone();
        self.control = quic.connection.streams().open(Dir::Uni);
        loop {
            if self.goaway.is_none() {
                self.waiting.extend(entry.take());
            }
            self.open_waiting(quic);
            self.write(quic);
            if let Err(failure) = self.read(quic) {
                quic.close(failure);
                return Some(TransportError::Protocol(ProtocolError::Http2));
            }
            self.maintain(quic);
            while let Some(event) = quic.connection.poll() {
                if let Event::ConnectionLost { reason } = event {
                    return Some(match reason {
                        ConnectionError::TimedOut => TransportError::Timeout(TimeoutKind::Idle),
                        ConnectionError::ApplicationClosed(close)
                            if close.error_code.into_inner() == ErrorCode::NoError.code() =>
                        {
                            TransportError::Protocol(ProtocolError::Truncated)
                        }
                        _ => TransportError::Protocol(ProtocolError::Http2),
                    });
                }
            }
            if self.goaway.is_some() {
                // Stop taking jobs; the ones not started go over TCP.
                self.waiting.extend(entry.close());
                for job in self.waiting.drain(..) {
                    (self.start.fallback)(job);
                }
                if self.streams.is_empty() {
                    quic.close(ErrorCode::NoError);
                    return None;
                }
            }
            if self.streams.is_empty() && self.waiting.is_empty() {
                if self.idle_since.elapsed() >= limits.idle_timeout {
                    quic.close(ErrorCode::NoError);
                    return None;
                }
            } else {
                self.idle_since = Instant::now();
            }
            if quic.flush().is_err() {
                return Some(TransportError::Io(io::ErrorKind::ConnectionReset));
            }
            if let Err(error) = quic.receive(limits.poll_interval) {
                return Some(TransportError::Io(error.kind()));
            }
        }
    }

    fn open_waiting(&mut self, quic: &mut Quic) {
        while self.goaway.is_none() {
            let Some(job) = self.waiting.pop_front() else {
                return;
            };
            if job.sink.stopped() {
                let _ = job
                    .sink
                    .producer
                    .try_push(NetEvent::Failed(TransportError::Cancelled));
                continue;
            }
            let Some(id) = quic.connection.streams().open(Dir::Bi) else {
                // The server's stream limit: wait for it to grow.
                self.waiting.push_front(job);
                return;
            };
            let fields = request_fields(&job.request);
            let block = qpack::encode(
                fields
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_slice())),
            );
            let mut output = Vec::new();
            frame::put_frame(frame::HEADERS, &block, &mut output);
            let body = job.request.body();
            if !body.is_empty() {
                frame::put_frame(frame::DATA, body, &mut output);
            }
            let head_request = job.request.is_head();
            self.streams.insert(
                id,
                Request {
                    job,
                    output,
                    written: 0,
                    send_done: false,
                    reader: FrameReader::new(self.start.limits.max_head_bytes.saturating_add(1024)),
                    pending: VecDeque::new(),
                    content: None,
                    head: false,
                    interim: 0,
                    trailers: false,
                    no_content: head_request,
                    content_length: None,
                    received: 0,
                    done: false,
                    last_progress: Instant::now(),
                },
            );
        }
    }

    /// Write what streams still owe the peer.
    fn write(&mut self, quic: &mut Quic) {
        if let Some(id) = self.control {
            if self.control_written < self.control_output.len() {
                if let Ok(count) = quic
                    .connection
                    .send_stream(id)
                    .write(&self.control_output[self.control_written..])
                {
                    self.control_written += count;
                }
            }
        }
        for (&id, stream) in &mut self.streams {
            if stream.send_done {
                continue;
            }
            let mut send = quic.connection.send_stream(id);
            if stream.written < stream.output.len() {
                match send.write(&stream.output[stream.written..]) {
                    Ok(count) => stream.written += count,
                    Err(WriteError::Blocked) => {}
                    Err(WriteError::Stopped(_) | WriteError::ClosedStream) => {
                        // The server stopped reading the request; it may
                        // still answer (RFC 9114 §4.1.1).
                        stream.send_done = true;
                        continue;
                    }
                }
            }
            if stream.written == stream.output.len() {
                let _ = send.finish();
                stream.send_done = true;
            }
        }
    }

    /// Read every stream that has room.
    fn read(&mut self, quic: &mut Quic) -> Result<(), ConnectionFailure> {
        while let Some(id) = quic.connection.streams().accept(Dir::Uni) {
            self.uni.insert(
                id,
                Uni {
                    kind: None,
                    prefix: Vec::new(),
                    reader: FrameReader::new(MAX_CONTROL_FRAME),
                    discarded: 0,
                },
            );
        }
        let ids: Vec<StreamId> = self.uni.keys().copied().collect();
        for id in ids {
            self.read_uni(quic, id)?;
        }
        let ids: Vec<StreamId> = self
            .streams
            .iter()
            .filter(|(_, stream)| !stream.done && stream.pending.len() < MAX_PENDING)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.read_request(quic, id)?;
        }
        Ok(())
    }

    fn read_uni(&mut self, quic: &mut Quic, id: StreamId) -> Result<(), ConnectionFailure> {
        let (bytes, end) = read(&mut quic.connection, id, MAX_CONTROL_FRAME);
        let Some(uni) = self.uni.get_mut(&id) else {
            return Ok(());
        };
        let mut input = bytes.as_slice();
        let mut owned;
        if uni.kind.is_none() {
            uni.prefix.extend_from_slice(input);
            let mut position = 0;
            let Some(kind) = frame::get_varint(&uni.prefix, &mut position) else {
                if !matches!(end, ReadEnd::Open) {
                    self.uni.remove(&id);
                }
                return Ok(());
            };
            let kind = match kind {
                frame::CONTROL_STREAM => UniKind::Control,
                frame::ENCODER_STREAM => UniKind::Encoder,
                frame::DECODER_STREAM => UniKind::Decoder,
                // We never sent MAX_PUSH_ID (RFC 9114 §4.6).
                frame::PUSH_STREAM => return Err(ErrorCode::Id),
                _ => {
                    // Unknown or reserved types are ignored (§6.2.3).
                    let _ = quic
                        .connection
                        .recv_stream(id)
                        .stop(code(ErrorCode::StreamCreation));
                    self.uni.remove(&id);
                    return Ok(());
                }
            };
            if self.seen.contains(&kind) {
                return Err(ErrorCode::StreamCreation);
            }
            self.seen.push(kind);
            uni.kind = Some(kind);
            owned = std::mem::take(&mut uni.prefix);
            owned.drain(..position);
            input = owned.as_slice();
        }
        match uni.kind {
            Some(UniKind::Control) => {
                let mut frames = Vec::new();
                uni.reader.feed(input, &mut frames)?;
                for frame in frames {
                    self.control_frame(quic, frame)?;
                }
            }
            Some(UniKind::Encoder) => {
                // With capacity 0 the only valid instruction is "Set
                // Dynamic Table Capacity" to 0 (RFC 9204 §4.3.1).
                if input.iter().any(|&byte| byte != 0x20) {
                    return Err(ErrorCode::QpackEncoderStream);
                }
            }
            Some(UniKind::Decoder) => {
                uni.discarded += input.len();
                if uni.discarded > MAX_DISCARDED {
                    return Err(ErrorCode::ExcessiveLoad);
                }
            }
            None => {}
        }
        if !matches!(end, ReadEnd::Open) {
            return Err(ErrorCode::ClosedCriticalStream);
        }
        Ok(())
    }

    fn control_frame(&mut self, quic: &mut Quic, frame: Frame) -> Result<(), ConnectionFailure> {
        let (kind, payload) = match frame {
            Frame::Data(_) => return Err(ErrorCode::FrameUnexpected),
            Frame::Other(kind, payload) => (kind, payload),
        };
        if !self.settings {
            if kind != frame::SETTINGS {
                return Err(ErrorCode::MissingSettings);
            }
            frame::parse_settings(&payload)?;
            self.settings = true;
            return Ok(());
        }
        match kind {
            frame::GOAWAY => {
                let mut position = 0;
                let id = frame::get_varint(&payload, &mut position)
                    .filter(|_| position == payload.len())
                    .ok_or(ErrorCode::Frame)?;
                // A client-initiated bidirectional id that never grows.
                if id % 4 != 0 || self.goaway.is_some_and(|previous| id > previous) {
                    return Err(ErrorCode::Id);
                }
                self.goaway = Some(id);
                self.retry_unprocessed(quic, id);
                Ok(())
            }
            frame::CANCEL_PUSH => Err(ErrorCode::Id),
            _ => Err(ErrorCode::FrameUnexpected),
        }
    }

    /// Requests at or above a GOAWAY id were not processed: run them over
    /// TCP (RFC 9114 §5.2).
    fn retry_unprocessed(&mut self, quic: &mut Quic, goaway: u64) {
        let unprocessed: Vec<StreamId> = self
            .streams
            .iter()
            .filter(|(id, stream)| u64::from(**id) >= goaway && !stream.head && !stream.done)
            .map(|(&id, _)| id)
            .collect();
        for id in unprocessed {
            let Some(stream) = self.streams.remove(&id) else {
                continue;
            };
            let _ = quic
                .connection
                .send_stream(id)
                .reset(code(ErrorCode::RequestCancelled));
            let _ = quic
                .connection
                .recv_stream(id)
                .stop(code(ErrorCode::RequestCancelled));
            (self.start.fallback)(stream.job);
        }
    }

    fn read_request(&mut self, quic: &mut Quic, id: StreamId) -> Result<(), ConnectionFailure> {
        let (bytes, end) = read(
            &mut quic.connection,
            id,
            self.start.limits.read_chunk.max(1),
        );
        let limits = &self.start.limits;
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        if !bytes.is_empty() {
            stream.last_progress = Instant::now();
        }
        let mut frames = Vec::new();
        stream.reader.feed(&bytes, &mut frames)?;
        for frame in frames {
            if stream.done {
                break;
            }
            match frame {
                Frame::Other(frame::HEADERS, block) => {
                    let fields =
                        qpack::decode(&block, limits.max_head_bytes, limits.max_header_count)
                            .map_err(|error| error.code())?;
                    if stream.head {
                        // Trailers end the message; their content is not
                        // exposed (as over HTTP/2).
                        stream.trailers = true;
                        continue;
                    }
                    match parse_head(&fields, HttpVersion::Http3) {
                        Ok(None) => {
                            stream.interim += 1;
                            if stream.interim > limits.max_interim_responses {
                                stream.fail(TransportError::Protocol(
                                    ProtocolError::TooManyInterimResponses,
                                ));
                            }
                        }
                        Ok(Some(head)) => {
                            stream.head = true;
                            if matches!(head.status(), 204 | 304) {
                                stream.no_content = true;
                            }
                            let lengths: Vec<&[u8]> =
                                head.headers().get_all("content-length").collect();
                            let parsed = lengths
                                .iter()
                                .map(|value| {
                                    std::str::from_utf8(value)
                                        .ok()
                                        .filter(|text| text.bytes().all(|b| b.is_ascii_digit()))
                                        .and_then(|text| text.parse::<u64>().ok())
                                })
                                .collect::<Option<Vec<u64>>>();
                            match parsed {
                                Some(values)
                                    if values.windows(2).all(|pair| pair[0] == pair[1]) =>
                                {
                                    stream.content_length = values.first().copied();
                                }
                                _ => {
                                    stream.fail(TransportError::Protocol(
                                        ProtocolError::InvalidContentLength,
                                    ));
                                    continue;
                                }
                            }
                            stream.content =
                                ContentDecoder::for_response(head.headers(), limits.max_body_bytes);
                            self.start.pool.note_alt_svc(
                                &self.start.key,
                                stream.job.request.url(),
                                head.headers(),
                            );
                            stream.pending.push_back(NetEvent::Response(head));
                        }
                        Err(error) => stream.fail(TransportError::Protocol(error)),
                    }
                }
                Frame::Data(piece) => {
                    if !stream.head || stream.trailers {
                        return Err(ErrorCode::FrameUnexpected);
                    }
                    stream.received += piece.len() as u64;
                    if stream.no_content
                        || stream
                            .content_length
                            .is_some_and(|length| stream.received > length)
                    {
                        stream.fail(TransportError::Protocol(
                            ProtocolError::InvalidContentLength,
                        ));
                        continue;
                    }
                    let decoded = match &mut stream.content {
                        Some(content) => {
                            let mut output = Vec::new();
                            content.feed(&piece, &mut output).map(|()| output)
                        }
                        None if stream.received > limits.max_body_bytes => {
                            Err(ProtocolError::BodyTooLarge)
                        }
                        None => Ok(piece),
                    };
                    match decoded {
                        Ok(decoded) if decoded.is_empty() => {}
                        Ok(decoded) => stream.pending.push_back(NetEvent::Body(decoded)),
                        Err(error) => stream.fail(TransportError::Protocol(error)),
                    }
                }
                // We never sent MAX_PUSH_ID.
                Frame::Other(frame::PUSH_PROMISE, _) => return Err(ErrorCode::Id),
                Frame::Other(_, _) => return Err(ErrorCode::FrameUnexpected),
            }
        }
        if stream.done {
            if !matches!(end, ReadEnd::Finished | ReadEnd::Closed) {
                let _ = quic
                    .connection
                    .recv_stream(id)
                    .stop(code(ErrorCode::RequestCancelled));
            }
            return Ok(());
        }
        match end {
            ReadEnd::Open => {}
            ReadEnd::Finished | ReadEnd::Closed => {
                if !stream.reader.at_boundary() {
                    return Err(ErrorCode::Frame);
                }
                let short = !stream.no_content
                    && stream
                        .content_length
                        .is_some_and(|length| length != stream.received);
                if !stream.head || short {
                    stream.fail(TransportError::Protocol(ProtocolError::Truncated));
                } else {
                    if let Some(content) = &mut stream.content {
                        let mut rest = Vec::new();
                        if let Err(error) = content.finish(&mut rest) {
                            stream.fail(TransportError::Protocol(error));
                            return Ok(());
                        }
                        for piece in rest.chunks(limits.read_chunk.max(1)) {
                            stream.pending.push_back(NetEvent::Body(piece.to_vec()));
                        }
                    }
                    stream.pending.push_back(NetEvent::Finished);
                    stream.done = true;
                }
            }
            ReadEnd::Reset(reset) => {
                if !stream.head && reset == ErrorCode::RequestRejected.code() && !stream.job.retried
                {
                    // Not processed: safe to retry (RFC 9114 §4.1.1).
                    if let Some(mut stream) = self.streams.remove(&id) {
                        stream.job.retried = true;
                        (self.start.fallback)(stream.job);
                    }
                    return Ok(());
                }
                stream.fail(TransportError::Protocol(ProtocolError::StreamReset));
            }
        }
        Ok(())
    }

    /// Deliver queued events, and stop streams that were cancelled or ran
    /// out of time.
    fn maintain(&mut self, quic: &mut Quic) {
        let idle = self.start.limits.idle_timeout;
        let mut finished = Vec::new();
        for (&id, stream) in &mut self.streams {
            if !stream.done {
                let stopped = if stream.job.sink.stopped() {
                    Some(TransportError::Cancelled)
                } else if stream.job.sink.past_deadline() {
                    Some(TransportError::Timeout(TimeoutKind::Total))
                } else if stream.pending.is_empty() && stream.last_progress.elapsed() >= idle {
                    Some(TransportError::Timeout(TimeoutKind::Idle))
                } else {
                    None
                };
                if let Some(error) = stopped {
                    cancel(quic, id);
                    stream.pending.clear();
                    stream.fail(error);
                }
            }
            while let Some(event) = stream.pending.pop_front() {
                match stream.job.sink.producer.try_push(event) {
                    Ok(()) => stream.last_progress = Instant::now(),
                    Err(Some(event)) => {
                        stream.pending.push_front(event);
                        break;
                    }
                    Err(None) => {
                        stream.pending.clear();
                        if !stream.done {
                            cancel(quic, id);
                            stream.done = true;
                        }
                    }
                }
            }
            if stream.done && stream.pending.is_empty() {
                finished.push(id);
            }
        }
        for id in finished {
            self.streams.remove(&id);
        }
    }
}

/// Abandon a request stream in both directions.
fn cancel(quic: &mut Quic, id: StreamId) {
    let _ = quic
        .connection
        .send_stream(id)
        .reset(code(ErrorCode::RequestCancelled));
    let _ = quic
        .connection
        .recv_stream(id)
        .stop(code(ErrorCode::RequestCancelled));
}
