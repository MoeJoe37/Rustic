//! The HTTP/3 side of the fixture server (ADR 0053, ADR 0106): one thread
//! serving QUIC on a loopback UDP socket with `quinn-proto`, answering
//! each request stream from the same [`Reply`](crate::fixture::Reply)
//! routes as HTTP/1.1 and HTTP/2. It is a scripted test instrument, not a
//! server implementation.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use quinn_proto::crypto::rustls::QuicServerConfig;
use quinn_proto::{
    Connection, ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig, ReadError,
    ServerConfig, StreamId, VarInt,
};

use crate::fixture::{RecordedRequest, Shared};
use crate::fixture_h2::{Step, steps};
use crate::h3::frame::{self, ErrorCode, Frame, FrameReader};
use crate::h3::qpack;

const TICK: Duration = Duration::from_millis(5);

/// How the HTTP/3 fixture behaves, for protocol tests.
#[derive(Clone, Debug)]
pub struct H3Options {
    /// Advertise the UDP port with `Alt-Svc` on every reply (default).
    pub advertise: bool,
    /// The advertised `ma`, in seconds.
    pub max_age: Option<u64>,
    /// Advertise this `Alt-Svc` value instead.
    pub alt_svc: Option<String>,
    /// Never answer a datagram (UDP blackholed).
    pub silent: bool,
    /// Reset this many first requests (over all connections) with
    /// `H3_REQUEST_REJECTED`.
    pub refuse_streams: usize,
    /// After answering this many requests on a connection, send GOAWAY.
    pub goaway_after: Option<usize>,
    /// Allow this many concurrent request streams per connection.
    pub max_streams: u32,
}

impl Default for H3Options {
    fn default() -> Self {
        Self {
            advertise: true,
            max_age: None,
            alt_svc: None,
            silent: false,
            refuse_streams: 0,
            goaway_after: None,
            max_streams: 100,
        }
    }
}

/// A request stream being read or answered.
struct ServerStream {
    reader: FrameReader,
    fields: Vec<(String, String)>,
    body: Vec<u8>,
    /// Answer bytes not yet written, and the remaining scripted steps.
    output: Vec<u8>,
    steps: VecDeque<Step>,
    paused_until: Option<Instant>,
    /// Finish the stream once `output` is written.
    finish: bool,
    answered: bool,
}

struct ServerConnection {
    connection: Connection,
    streams: HashMap<StreamId, ServerStream>,
    control: Option<StreamId>,
    control_output: Vec<u8>,
    answered: usize,
    goaway: bool,
}

/// Serve QUIC on `socket` until the server stops.
pub(crate) fn serve(
    socket: &UdpSocket,
    crypto: Arc<rustls::ServerConfig>,
    shared: &Shared,
    options: &H3Options,
) {
    let Ok(crypto) = QuicServerConfig::try_from(crypto) else {
        return;
    };
    let mut config = ServerConfig::with_crypto(Arc::new(crypto));
    let mut transport = quinn_proto::TransportConfig::default();
    transport.max_concurrent_bidi_streams(VarInt::from_u32(options.max_streams));
    config.transport_config(Arc::new(transport));
    let mut endpoint = Endpoint::new(
        Arc::new(EndpointConfig::default()),
        Some(Arc::new(config)),
        true,
        None,
    );
    let mut connections: HashMap<ConnectionHandle, (SocketAddr, ServerConnection)> = HashMap::new();
    let mut buffer = vec![0; 65_535];
    let mut response = Vec::new();
    if socket.set_read_timeout(Some(TICK)).is_err() {
        return;
    }
    while !shared.stop.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buffer) {
            Ok((length, from)) if !options.silent => {
                response.clear();
                let data = BytesMut::from(&buffer[..length]);
                match endpoint.handle(Instant::now(), from, None, None, data, &mut response) {
                    Some(DatagramEvent::NewConnection(incoming)) => {
                        response.clear();
                        match endpoint.accept(incoming, Instant::now(), &mut response, None) {
                            Ok((handle, connection)) => {
                                shared.h3_connections.fetch_add(1, Ordering::SeqCst);
                                connections.insert(
                                    handle,
                                    (
                                        from,
                                        ServerConnection {
                                            connection,
                                            streams: HashMap::new(),
                                            control: None,
                                            control_output: Vec::new(),
                                            answered: 0,
                                            goaway: false,
                                        },
                                    ),
                                );
                            }
                            Err(error) => {
                                if let Some(transmit) = error.response {
                                    let _ = socket.send_to(&response[..transmit.size], from);
                                }
                            }
                        }
                    }
                    Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                        if let Some((_, server)) = connections.get_mut(&handle) {
                            server.connection.handle_event(event);
                        }
                    }
                    Some(DatagramEvent::Response(transmit)) => {
                        let _ = socket.send_to(&response[..transmit.size], from);
                    }
                    None => {}
                }
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => {}
        }
        let now = Instant::now();
        let mut drained = Vec::new();
        for (&handle, (remote, server)) in &mut connections {
            if server
                .connection
                .poll_timeout()
                .is_some_and(|timer| timer <= now)
            {
                server.connection.handle_timeout(now);
            }
            while let Some(event) = server.connection.poll_endpoint_events() {
                if let Some(event) = endpoint.handle_event(handle, event) {
                    server.connection.handle_event(event);
                }
            }
            while server.connection.poll().is_some() {}
            if !server.connection.is_handshaking() && !server.connection.is_closed() {
                server.step(shared, options);
            }
            loop {
                response.clear();
                let Some(transmit) = server.connection.poll_transmit(now, 1, &mut response) else {
                    break;
                };
                let _ = socket.send_to(&response[..transmit.size], *remote);
            }
            if server.connection.is_drained() {
                drained.push(handle);
            }
        }
        for handle in drained {
            connections.remove(&handle);
        }
    }
}

fn code(error: ErrorCode) -> VarInt {
    VarInt::from_u64(error.code()).unwrap_or(VarInt::from_u32(0))
}

impl ServerConnection {
    /// Read requests, answer them and write what is owed.
    fn step(&mut self, shared: &Shared, options: &H3Options) {
        if self.control.is_none() {
            self.control = self.connection.streams().open(Dir::Uni);
            frame::put_varint(frame::CONTROL_STREAM, &mut self.control_output);
            frame::put_settings(&[(0x21, 7)], &mut self.control_output);
            // Exercise the client's QPACK stream handling.
            if let Some(id) = self.connection.streams().open(Dir::Uni) {
                let _ = self
                    .connection
                    .send_stream(id)
                    .write(&[frame::ENCODER_STREAM as u8, 0x20]);
            }
            if let Some(id) = self.connection.streams().open(Dir::Uni) {
                let _ = self
                    .connection
                    .send_stream(id)
                    .write(&[frame::DECODER_STREAM as u8]);
            }
        }
        if let Some(id) = self.control {
            if !self.control_output.is_empty() {
                if let Ok(count) = self.connection.send_stream(id).write(&self.control_output) {
                    self.control_output.drain(..count);
                }
            }
        }
        // The client's control stream and any others: read and discard.
        while let Some(id) = self.connection.streams().accept(Dir::Uni) {
            let _ = id;
        }
        while let Some(id) = self.connection.streams().accept(Dir::Bi) {
            self.streams.insert(
                id,
                ServerStream {
                    reader: FrameReader::new(1 << 20),
                    fields: Vec::new(),
                    body: Vec::new(),
                    output: Vec::new(),
                    steps: VecDeque::new(),
                    paused_until: None,
                    finish: false,
                    answered: false,
                },
            );
        }
        let ids: Vec<StreamId> = self.streams.keys().copied().collect();
        for id in ids {
            self.serve_stream(id, shared, options);
        }
        self.discard_uni();
    }

    fn discard_uni(&mut self) {
        // Peer-initiated unidirectional streams are client control and
        // QPACK streams; nothing in them changes the fixture's answers.
        for index in 0..16u64 {
            let id = StreamId::new(quinn_proto::Side::Client, Dir::Uni, index);
            if let Ok(mut chunks) = self.connection.recv_stream(id).read(true) {
                while let Ok(Some(_)) = chunks.next(usize::MAX) {}
                let _ = chunks.finalize();
            }
        }
    }

    fn serve_stream(&mut self, id: StreamId, shared: &Shared, options: &H3Options) {
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        if !stream.answered {
            let mut finished = false;
            let mut input = Vec::new();
            if let Ok(mut chunks) = self.connection.recv_stream(id).read(true) {
                loop {
                    match chunks.next(usize::MAX) {
                        Ok(Some(chunk)) => input.extend_from_slice(&chunk.bytes),
                        Ok(None) => {
                            finished = true;
                            break;
                        }
                        Err(ReadError::Blocked) => break,
                        Err(ReadError::Reset(_)) => {
                            self.streams.remove(&id);
                            return;
                        }
                    }
                }
                let _ = chunks.finalize();
            }
            let mut frames = Vec::new();
            if stream.reader.feed(&input, &mut frames).is_err() {
                self.streams.remove(&id);
                return;
            }
            for frame in frames {
                match frame {
                    Frame::Other(frame::HEADERS, block) => {
                        if let Ok(fields) = qpack::decode(&block, 1 << 20, 10_000) {
                            for (name, value) in fields {
                                stream.fields.push((
                                    String::from_utf8_lossy(&name).into_owned(),
                                    String::from_utf8_lossy(&value).into_owned(),
                                ));
                            }
                        }
                    }
                    Frame::Data(piece) => stream.body.extend_from_slice(&piece),
                    Frame::Other(..) => {}
                }
            }
            if !finished {
                return;
            }
            stream.answered = true;
            let refused = shared.h3_refused.load(Ordering::SeqCst);
            if refused < options.refuse_streams || self.goaway {
                if !self.goaway {
                    shared.h3_refused.fetch_add(1, Ordering::SeqCst);
                }
                let _ = self
                    .connection
                    .send_stream(id)
                    .reset(code(ErrorCode::RequestRejected));
                self.streams.remove(&id);
                return;
            }
            let pseudo = |name: &str| {
                stream
                    .fields
                    .iter()
                    .find(|(field, _)| field == name)
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default()
            };
            let request = RecordedRequest {
                method: pseudo(":method"),
                target: pseudo(":path"),
                headers: stream.fields.clone(),
                body: std::mem::take(&mut stream.body),
            };
            let reply = shared.route(&request);
            shared
                .log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(request);
            stream.steps = steps(&reply);
            if stream.steps.is_empty() {
                // Not a response: the stream-level equivalent is a reset.
                let _ = self
                    .connection
                    .send_stream(id)
                    .reset(code(ErrorCode::Internal));
                self.streams.remove(&id);
                return;
            }
            self.answered += 1;
            if options
                .goaway_after
                .is_some_and(|after| self.answered >= after)
            {
                self.goaway = true;
                let mut payload = Vec::new();
                frame::put_varint(u64::from(id) + 4, &mut payload);
                frame::put_frame(frame::GOAWAY, &payload, &mut self.control_output);
            }
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        loop {
            if stream
                .paused_until
                .is_some_and(|until| Instant::now() < until)
            {
                break;
            }
            stream.paused_until = None;
            if !stream.output.is_empty() {
                break;
            }
            match stream.steps.pop_front() {
                Some(Step::Head(fields)) => {
                    let block = qpack::encode(
                        fields
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_slice())),
                    );
                    frame::put_frame(frame::HEADERS, &block, &mut stream.output);
                }
                Some(Step::Data(body)) => {
                    if !body.is_empty() {
                        frame::put_frame(frame::DATA, &body, &mut stream.output);
                    }
                    stream.finish = true;
                }
                Some(Step::Pause(duration)) => {
                    stream.paused_until = Some(Instant::now() + duration);
                }
                Some(Step::Hold) => {}
                // A held stream stays open.
                None => break,
            }
        }
        if !stream.output.is_empty() {
            match self.connection.send_stream(id).write(&stream.output) {
                Ok(count) => {
                    stream.output.drain(..count);
                }
                Err(quinn_proto::WriteError::Blocked) => {}
                Err(_) => {
                    self.streams.remove(&id);
                    return;
                }
            }
        }
        if stream.output.is_empty() && stream.finish && stream.steps.is_empty() {
            let _ = self.connection.send_stream(id).finish();
            self.streams.remove(&id);
        }
    }
}
