//! WebSocket client (RFC 6455) over the transport's policy and TLS
//! (ADR 0100).
//!
//! [`Transport::open_websocket`] checks the policy for the `ws`/`wss` URL
//! (as its `http`/`https` equivalent) before any socket is opened, then a
//! thread connects, performs the opening handshake over HTTP/1.1 (TLS
//! offers only `http/1.1` by ALPN) and runs the connection: it validates
//! every frame, reassembles fragmented messages, answers pings, enforces the
//! message size limit and runs the closing handshake. Received messages are
//! queued for the consumer within `buffer_window` bytes; above that the
//! thread stops reading the socket (backpressure). No extensions are
//! offered (TD-235).

pub(crate) mod frame;

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};
use rustic_url::Url;

use self::frame::{FrameError, FrameReader};
use crate::headers::trim_whitespace;
use crate::tls::TlsConfig;
use crate::transport::{TransportError, io_error, waits};
use crate::{Headers, Request, Signal, Transport, TransportLimits};

/// The GUID of the opening handshake (RFC 6455 §1.3).
const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// What a WebSocket connection is asked to do.
#[derive(Clone, Debug)]
pub struct WebSocketRequest {
    url: Url,
    protocols: Vec<String>,
    headers: Headers,
    partition: String,
}

/// A WebSocket request could not be made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebSocketRequestError {
    /// The URL's scheme is not `ws` or `wss`, or it has a fragment.
    InvalidUrl,
    /// A protocol is not a token or is listed twice.
    InvalidProtocol,
    /// A header field is invalid or reserved for the handshake.
    InvalidHeader,
}

impl fmt::Display for WebSocketRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidUrl => "WebSocket URLs must be ws: or wss: without a fragment",
            Self::InvalidProtocol => "invalid or repeated WebSocket subprotocol",
            Self::InvalidHeader => "invalid or reserved WebSocket handshake header",
        })
    }
}

impl std::error::Error for WebSocketRequestError {}

/// Header fields the handshake writes itself.
const RESERVED: [&str; 9] = [
    "host",
    "upgrade",
    "connection",
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-protocol",
    "sec-websocket-extensions",
    "content-length",
    "transfer-encoding",
];

impl WebSocketRequest {
    /// A request for a `ws:` or `wss:` URL offering `protocols` (WebSocket
    /// subprotocol tokens, in preference order).
    pub fn new(url: Url, protocols: &[&str]) -> Result<Self, WebSocketRequestError> {
        if !matches!(url.scheme(), "ws" | "wss") || url.fragment().is_some() {
            return Err(WebSocketRequestError::InvalidUrl);
        }
        let mut list: Vec<String> = Vec::new();
        for protocol in protocols {
            if !crate::is_token(protocol.as_bytes()) || list.iter().any(|seen| seen == protocol) {
                return Err(WebSocketRequestError::InvalidProtocol);
            }
            list.push((*protocol).to_owned());
        }
        Ok(Self {
            url,
            protocols: list,
            headers: Headers::new(),
            partition: String::new(),
        })
    }

    /// Add a handshake header (`Origin`, `Cookie`, `User-Agent`, ...).
    pub fn header(&mut self, name: &str, value: &[u8]) -> Result<&mut Self, WebSocketRequestError> {
        if RESERVED
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(name))
        {
            return Err(WebSocketRequestError::InvalidHeader);
        }
        self.headers
            .append(name, value)
            .map_err(|_| WebSocketRequestError::InvalidHeader)?;
        Ok(self)
    }

    /// The top-level site (kept for future connection sharing; a WebSocket
    /// always has its own connection).
    pub fn set_connection_partition(&mut self, partition: &str) -> &mut Self {
        partition.clone_into(&mut self.partition);
        self
    }

    /// The added handshake header fields.
    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    /// The offered subprotocols.
    pub fn protocols(&self) -> &[String] {
        &self.protocols
    }

    /// The URL.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The `http`/`https` URL the policy and handshake use (RFC 6455 §3).
    pub fn http_url(&self) -> Url {
        http_equivalent(&self.url)
    }
}

/// `ws:` becomes `http:` and `wss:` becomes `https:`.
pub(crate) fn http_equivalent(url: &Url) -> Url {
    let serialized = url.serialize();
    let rest = serialized
        .strip_prefix("wss:")
        .map(|rest| format!("https:{rest}"))
        .or_else(|| {
            serialized
                .strip_prefix("ws:")
                .map(|rest| format!("http:{rest}"))
        })
        .unwrap_or(serialized);
    Url::parse(&rest, None).unwrap_or_else(|_| url.clone())
}

/// Why a WebSocket failed (the WebSocket interface reports every failure
/// the same way: an `error` event, then `close` with code 1006).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebSocketError {
    /// The connection could not be established.
    Transport(TransportError),
    /// The server's handshake response was not a valid acceptance: status,
    /// `Upgrade`, `Connection`, `Sec-WebSocket-Accept`, or a protocol or
    /// extension that was not offered.
    Handshake,
    /// The server broke the framing rules (close code 1002).
    Protocol,
    /// A text message was not UTF-8 (close code 1007).
    InvalidText,
    /// A message exceeded `max_body_bytes` (close code 1009).
    MessageTooBig,
}

impl fmt::Display for WebSocketError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(formatter, "{error}"),
            Self::Handshake => formatter.write_str("invalid WebSocket handshake response"),
            Self::Protocol => formatter.write_str("WebSocket protocol error"),
            Self::InvalidText => formatter.write_str("WebSocket text message is not UTF-8"),
            Self::MessageTooBig => formatter.write_str("WebSocket message too large"),
        }
    }
}

impl std::error::Error for WebSocketError {}

/// A message in either direction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Message {
    /// A text message.
    Text(String),
    /// A binary message.
    Binary(Vec<u8>),
}

impl Message {
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
        }
    }
}

/// What a WebSocket reports, in order: [`WebSocketEvent::Open`], any number
/// of messages, then one [`WebSocketEvent::Closed`] (after a
/// [`WebSocketEvent::Failed`] when the connection failed).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebSocketEvent {
    /// The handshake succeeded.
    Open {
        /// The subprotocol the server selected (empty for none).
        protocol: String,
        /// The extensions in use (always empty, TD-235).
        extensions: String,
        /// The handshake response's header fields (`Set-Cookie`).
        headers: Headers,
    },
    /// A complete message.
    Message(Message),
    /// The connection failed; [`WebSocketEvent::Closed`] follows.
    Failed(WebSocketError),
    /// The connection is closed. No events follow.
    Closed {
        /// The close code received, 1005 if none, 1006 when the connection
        /// was not closed cleanly.
        code: u16,
        /// The close reason received.
        reason: String,
        /// Whether the closing handshake completed.
        clean: bool,
    },
}

impl WebSocketEvent {
    fn size(&self) -> usize {
        match self {
            Self::Message(message) => message.len(),
            _ => 0,
        }
    }
}

/// The consumer side of the event queue.
struct Queue {
    state: Mutex<QueueState>,
    changed: Condvar,
    signal: Mutex<Option<Arc<Signal>>>,
    window: usize,
}

#[derive(Default)]
struct QueueState {
    events: VecDeque<WebSocketEvent>,
    buffered: usize,
    peak: usize,
    consumer_gone: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, event: WebSocketEvent) {
        let mut state = self.lock();
        state.buffered += event.size();
        state.peak = state.peak.max(state.buffered);
        state.events.push_back(event);
        drop(state);
        self.changed.notify_all();
        if let Some(signal) = &*self.signal.lock().unwrap_or_else(PoisonError::into_inner) {
            signal.bump_now();
        }
    }

    /// Whether the consumer holds too many bytes for more to be read.
    fn full(&self) -> bool {
        self.lock().buffered >= self.window
    }

    fn gone(&self) -> bool {
        self.lock().consumer_gone
    }
}

/// What the consumer asks the connection thread to do.
enum Command {
    Send(Message),
    Close(Option<u16>, String),
}

/// Where a WebSocket's commands go: its own connection thread, or a
/// connection run elsewhere (the network process).
enum Commands {
    Local(Sender<Command>),
    Remote(Arc<dyn WebSocketHooks>),
}

/// What a WebSocket run elsewhere (see [`remote_websocket`]) is told.
pub trait WebSocketHooks: Send + Sync {
    /// Send a message.
    fn send(&self, message: Message);
    /// Start the closing handshake.
    fn close(&self, code: Option<u16>, reason: &str);
    /// The consumer took `bytes` message bytes: the peer may send more.
    fn consumed(&self, bytes: usize);
    /// The consumer dropped the WebSocket.
    fn dropped(&self);
}

/// One WebSocket connection. Dropping it closes the connection with code
/// 1001 ("going away") when it is open.
pub struct WebSocket {
    queue: Arc<Queue>,
    commands: Commands,
    /// Bytes of messages given to [`Self::send`] and not yet written.
    unsent: Arc<AtomicUsize>,
    closing: Arc<AtomicBool>,
}

impl fmt::Debug for WebSocket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebSocket")
            .field("unsent", &self.unsent.load(Ordering::Relaxed))
            .finish()
    }
}

impl WebSocket {
    /// Queue a message. Messages sent before the connection opens are
    /// written once it does; after a close they are dropped.
    pub fn send(&self, message: Message) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        self.unsent.fetch_add(message.len(), Ordering::AcqRel);
        match &self.commands {
            Commands::Local(commands) => {
                let _ = commands.send(Command::Send(message));
            }
            Commands::Remote(hooks) => hooks.send(message),
        }
    }

    /// Start the closing handshake with an optional code (1000 or
    /// 3000–4999, checked by the caller) and a reason of at most 123 bytes.
    pub fn close(&self, code: Option<u16>, reason: &str) {
        if !self.closing.swap(true, Ordering::AcqRel) {
            match &self.commands {
                Commands::Local(commands) => {
                    let _ = commands.send(Command::Close(code, reason.to_owned()));
                }
                Commands::Remote(hooks) => hooks.close(code, reason),
            }
        }
    }

    /// Bytes given to [`Self::send`] that are not yet written to the
    /// network (`bufferedAmount`).
    pub fn buffered_amount(&self) -> usize {
        self.unsent.load(Ordering::Acquire)
    }

    /// Message bytes received and not yet taken, and the most ever held.
    pub fn buffered_bytes(&self) -> (usize, usize) {
        let state = self.queue.lock();
        (state.buffered, state.peak)
    }

    /// Bump `signal` whenever an event is queued (event-loop wakeups).
    pub fn attach(&self, signal: Arc<Signal>) {
        let pending = !self.queue.lock().events.is_empty();
        *self
            .queue
            .signal
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&signal));
        if pending {
            signal.bump_now();
        }
    }

    /// The next event, waiting up to `timeout` (`None` waits indefinitely).
    /// Returns `None` on timeout and after [`WebSocketEvent::Closed`].
    pub fn next_event(&self, timeout: Option<Duration>) -> Option<WebSocketEvent> {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        let mut state = self.queue.lock();
        loop {
            if let Some(event) = state.events.pop_front() {
                state.buffered -= event.size();
                drop(state);
                self.queue.changed.notify_all();
                if let Commands::Remote(hooks) = &self.commands {
                    if event.size() > 0 {
                        hooks.consumed(event.size());
                    }
                }
                return Some(event);
            }
            let wait = match deadline {
                None => Duration::from_secs(3600),
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return None;
                    }
                    deadline - now
                }
            };
            state = self
                .queue
                .changed
                .wait_timeout(state, wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        self.close(Some(1001), "");
        let mut state = self.queue.lock();
        state.consumer_gone = true;
        state.events.clear();
        state.buffered = 0;
        drop(state);
        if let Commands::Remote(hooks) = &self.commands {
            hooks.dropped();
        }
    }
}

/// Why a remote connection's report was refused: it broke the event order
/// or the receive window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeedError {
    /// An event out of order (a message before `Open`, anything after
    /// `Closed`, a second `Open`).
    Order,
    /// A message while the consumer already held the whole window.
    Window,
    /// More bytes reported written than were sent.
    Written,
}

/// The producer side of a WebSocket whose connection runs elsewhere: the
/// broker feeds it what the network process reports, checking every report.
pub struct WebSocketFeed {
    queue: Arc<Queue>,
    unsent: Arc<AtomicUsize>,
    opened: bool,
    failed: bool,
    closed: bool,
}

impl fmt::Debug for WebSocketFeed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebSocketFeed")
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl WebSocketFeed {
    /// Queue a reported event, in the order [`WebSocketEvent`] documents.
    pub fn push(&mut self, event: WebSocketEvent) -> Result<(), FeedError> {
        if self.closed {
            return Err(FeedError::Order);
        }
        match &event {
            WebSocketEvent::Open { .. } if self.opened || self.failed => {
                return Err(FeedError::Order);
            }
            WebSocketEvent::Open { .. } => self.opened = true,
            WebSocketEvent::Message(_) if !self.opened || self.failed => {
                return Err(FeedError::Order);
            }
            WebSocketEvent::Message(_) => {
                if self.queue.full() && self.queue.window > 0 {
                    return Err(FeedError::Window);
                }
            }
            WebSocketEvent::Failed(_) if self.failed => return Err(FeedError::Order),
            WebSocketEvent::Failed(_) => self.failed = true,
            WebSocketEvent::Closed { .. } => self.closed = true,
        }
        if !self.queue.gone() {
            self.queue.push(event);
        }
        Ok(())
    }

    /// The connection wrote `bytes` more of what was sent.
    pub fn written(&self, bytes: usize) -> Result<(), FeedError> {
        let mut unsent = self.unsent.load(Ordering::Acquire);
        loop {
            let left = unsent.checked_sub(bytes).ok_or(FeedError::Written)?;
            match self.unsent.compare_exchange_weak(
                unsent,
                left,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(now) => unsent = now,
            }
        }
    }

    /// End the connection with `error` unless it already closed.
    pub fn fail(&mut self, error: TransportError) {
        if self.closed {
            return;
        }
        if !self.failed {
            let _ = self.push(WebSocketEvent::Failed(WebSocketError::Transport(error)));
        }
        let _ = self.push(WebSocketEvent::Closed {
            code: 1006,
            reason: String::new(),
            clean: false,
        });
    }

    /// Whether `Closed` was delivered.
    pub fn ended(&self) -> bool {
        self.closed
    }

    /// Whether the consumer dropped its WebSocket.
    pub fn consumer_gone(&self) -> bool {
        self.queue.gone()
    }
}

/// A WebSocket whose connection runs elsewhere: the caller feeds what the
/// connection reports into the [`WebSocketFeed`] and `hooks` carry the
/// consumer's commands and returned credit. `window` is the consumer's
/// receive window in message bytes.
pub fn remote_websocket(
    window: usize,
    hooks: Arc<dyn WebSocketHooks>,
) -> (WebSocketFeed, WebSocket) {
    let queue = Arc::new(Queue {
        state: Mutex::default(),
        changed: Condvar::new(),
        signal: Mutex::new(None),
        window,
    });
    let unsent = Arc::new(AtomicUsize::new(0));
    (
        WebSocketFeed {
            queue: Arc::clone(&queue),
            unsent: Arc::clone(&unsent),
            opened: false,
            failed: false,
            closed: false,
        },
        WebSocket {
            queue,
            commands: Commands::Remote(hooks),
            unsent,
            closing: Arc::new(AtomicBool::new(false)),
        },
    )
}

impl Transport {
    /// Open a WebSocket. Policy failures are reported here, before any
    /// socket is opened; everything later arrives as events.
    pub fn open_websocket(&self, request: WebSocketRequest) -> Result<WebSocket, TransportError> {
        let http_url = request.http_url();
        let probe = Request::get(http_url.clone()).map_err(|_| TransportError::Blocked)?;
        let address = self.address_for(probe.url())?;
        if let Some(connector) = self.connector() {
            return connector.open_websocket(request, address, self.limits());
        }
        let tls = if http_url.scheme() == "https" {
            Some(self.tls_config().ok_or(TransportError::TlsUnavailable)?)
        } else {
            None
        };
        let limits = self.limits().clone();
        let queue = Arc::new(Queue {
            state: Mutex::default(),
            changed: Condvar::new(),
            signal: Mutex::new(None),
            window: limits.buffer_window,
        });
        let (commands, receiver) = mpsc::channel();
        let unsent = Arc::new(AtomicUsize::new(0));
        let closing = Arc::new(AtomicBool::new(false));
        let connection = Connection {
            request,
            http_url,
            address,
            tls,
            limits,
            queue: Arc::clone(&queue),
            commands: receiver,
            unsent: Arc::clone(&unsent),
            closing: Arc::clone(&closing),
        };
        std::thread::Builder::new()
            .name("rustic-net websocket".to_owned())
            .spawn(move || connection.run())
            .map_err(|error| TransportError::Io(error.kind()))?;
        Ok(WebSocket {
            queue,
            commands: Commands::Local(commands),
            unsent,
            closing,
        })
    }
}

/// Standard base64 with padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                output.push(char::from(
                    ALPHABET[(value >> (18 - 6 * index)) as usize & 63],
                ));
            } else {
                output.push('=');
            }
        }
    }
    output
}

/// `Sec-WebSocket-Accept` for a key (RFC 6455 §4.2.2).
pub(crate) fn accept_value(key: &str) -> String {
    let mut input = key.as_bytes().to_vec();
    input.extend_from_slice(GUID);
    base64(ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &input).as_ref())
}

/// The response head of the opening handshake.
struct HandshakeHead {
    status: u16,
    headers: Headers,
}

/// Parse a response head (status line and fields, without the final empty
/// line). Strict: any malformed line fails the handshake.
fn parse_handshake_head(head: &[u8], limits: &TransportLimits) -> Option<HandshakeHead> {
    let head = head.strip_suffix(b"\n")?;
    let mut lines = head.split(|&byte| byte == b'\n');
    let status_line = lines.next()?.strip_suffix(b"\r")?;
    let rest = status_line.strip_prefix(b"HTTP/1.1 ")?;
    if rest.len() < 3
        || !rest[..3].iter().all(u8::is_ascii_digit)
        || rest.get(3).is_some_and(|&byte| byte != b' ')
    {
        return None;
    }
    let status = rest[..3]
        .iter()
        .fold(0u16, |value, &digit| value * 10 + u16::from(digit - b'0'));
    let mut headers = Headers::new();
    for line in lines {
        let line = line.strip_suffix(b"\r")?;
        let colon = line.iter().position(|&byte| byte == b':')?;
        let name = std::str::from_utf8(&line[..colon]).ok()?;
        if !crate::is_token(name.as_bytes()) || headers.len() >= limits.max_header_count {
            return None;
        }
        headers
            .append(name, trim_whitespace(&line[colon + 1..]))
            .ok()?;
    }
    Some(HandshakeHead { status, headers })
}

/// Whether a comma-separated field contains `token` (case-insensitive).
fn has_token(value: &[u8], token: &str) -> bool {
    value
        .split(|&byte| byte == b',')
        .any(|item| trim_whitespace(item).eq_ignore_ascii_case(token.as_bytes()))
}

type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// The socket of one connection, plain or TLS.
enum Socket {
    Plain(TcpStream),
    Tls(Box<TlsStream>),
}

impl Socket {
    fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(stream) => stream,
            Self::Tls(stream) => &stream.sock,
        }
    }
}

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for Socket {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buffer),
            Self::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

/// The connection thread's state.
struct Connection {
    request: WebSocketRequest,
    http_url: Url,
    address: SocketAddr,
    tls: Option<TlsConfig>,
    limits: TransportLimits,
    queue: Arc<Queue>,
    commands: Receiver<Command>,
    unsent: Arc<AtomicUsize>,
    closing: Arc<AtomicBool>,
}

/// How the connection loop ended.
enum Ending {
    /// The closing handshake completed (or the server closed after its
    /// Close frame).
    Clean { code: u16, reason: String },
    /// The connection failed.
    Failed(WebSocketError),
    /// The consumer went away.
    Abandoned,
}

impl Connection {
    fn run(self) {
        let ending = match self.connect() {
            Ok((mut socket, rest)) => {
                let ending = self.serve(&mut socket, rest);
                if let Socket::Tls(stream) = &mut socket {
                    stream.conn.send_close_notify();
                    let _ = stream.flush();
                }
                let _ = socket.tcp().shutdown(Shutdown::Both);
                ending
            }
            Err(error) => Ending::Failed(error),
        };
        match ending {
            Ending::Clean { code, reason } => self.queue.push(WebSocketEvent::Closed {
                code,
                reason,
                clean: true,
            }),
            Ending::Failed(error) => {
                self.queue.push(WebSocketEvent::Failed(error));
                self.queue.push(WebSocketEvent::Closed {
                    code: 1006,
                    reason: String::new(),
                    clean: false,
                });
            }
            Ending::Abandoned => {}
        }
    }

    /// Connect, then perform the opening handshake.
    /// Returns the socket and any bytes received after the head.
    fn connect(&self) -> Result<(Socket, Vec<u8>), WebSocketError> {
        let transport = WebSocketError::Transport;
        let tcp = TcpStream::connect_timeout(&self.address, self.limits.connect_timeout).map_err(
            |error| {
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) {
                    transport(TransportError::ConnectTimeout)
                } else {
                    transport(TransportError::Connect(error.kind()))
                }
            },
        )?;
        let setup = |error: io::Error| transport(TransportError::Io(error.kind()));
        tcp.set_nodelay(true).map_err(setup)?;
        tcp.set_read_timeout(Some(self.limits.poll_interval))
            .map_err(setup)?;
        tcp.set_write_timeout(Some(self.limits.poll_interval))
            .map_err(setup)?;
        let mut socket = match &self.tls {
            None => Socket::Plain(tcp),
            Some(tls) => {
                let connection = tls
                    .connect_http1(&self.http_url)
                    .map_err(|error| transport(TransportError::Certificate(error)))?;
                Socket::Tls(Box::new(rustls::StreamOwned::new(connection, tcp)))
            }
        };
        let mut key = [0u8; 16];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| transport(TransportError::Io(io::ErrorKind::Other)))?;
        let key = base64(&key);
        let mut handshake = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
            target(&self.http_url),
            host_field(&self.http_url),
        )
        .into_bytes();
        if !self.request.protocols.is_empty() {
            handshake.extend_from_slice(b"Sec-WebSocket-Protocol: ");
            handshake.extend_from_slice(self.request.protocols.join(", ").as_bytes());
            handshake.extend_from_slice(b"\r\n");
        }
        for (name, value) in self.request.headers.iter() {
            handshake.extend_from_slice(name.as_bytes());
            handshake.extend_from_slice(b": ");
            handshake.extend_from_slice(value);
            handshake.extend_from_slice(b"\r\n");
        }
        handshake.extend_from_slice(b"\r\n");
        let deadline = Instant::now() + self.limits.idle_timeout;
        self.write_all(&mut socket, &handshake, deadline)?;
        // Read the head byte by byte from a buffer so that frames sent
        // right after it stay in `rest`.
        let mut received = Vec::new();
        let mut buffer = [0; 4096];
        let end = loop {
            if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
                break end;
            }
            if received.len() > self.limits.max_head_bytes {
                return Err(WebSocketError::Handshake);
            }
            if self.queue.gone() || self.closing.load(Ordering::Acquire) {
                return Err(transport(TransportError::Cancelled));
            }
            if Instant::now() >= deadline {
                return Err(transport(TransportError::Timeout(crate::TimeoutKind::Idle)));
            }
            match socket.read(&mut buffer) {
                Ok(0) => {
                    return Err(transport(TransportError::Protocol(
                        crate::ProtocolError::Empty,
                    )));
                }
                Ok(read) => received.extend_from_slice(&buffer[..read]),
                Err(error) if waits(&error) => {}
                Err(error) => return Err(transport(io_error(error))),
            }
        };
        // Each line of the head, the last included, ends with CRLF.
        let head = parse_handshake_head(&received[..end + 2], &self.limits)
            .ok_or(WebSocketError::Handshake)?;
        let headers = &head.headers;
        let protocol = headers
            .get("sec-websocket-protocol")
            .map(|value| String::from_utf8_lossy(value).into_owned());
        let valid = head.status == 101
            && headers
                .get("upgrade")
                .is_some_and(|value| value.eq_ignore_ascii_case(b"websocket"))
            && headers
                .get("connection")
                .is_some_and(|value| has_token(value, "upgrade"))
            && headers.get("sec-websocket-accept") == Some(accept_value(&key).as_bytes())
            && headers.get_all("sec-websocket-protocol").count() <= 1
            && protocol.as_ref().is_none_or(|protocol| {
                self.request
                    .protocols
                    .iter()
                    .any(|offered| offered == protocol)
            })
            && !headers.contains("sec-websocket-extensions");
        if !valid {
            return Err(WebSocketError::Handshake);
        }
        self.queue.push(WebSocketEvent::Open {
            protocol: protocol.unwrap_or_default(),
            extensions: String::new(),
            headers: head.headers,
        });
        Ok((socket, received[end + 4..].to_vec()))
    }

    fn write_all(
        &self,
        socket: &mut Socket,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), WebSocketError> {
        let transport = WebSocketError::Transport;
        let mut written = 0;
        while written < bytes.len() {
            match socket.write(&bytes[written..]) {
                Ok(0) => return Err(transport(TransportError::Io(io::ErrorKind::WriteZero))),
                Ok(count) => written += count,
                Err(error) if waits(&error) => {}
                Err(error) => return Err(transport(io_error(error))),
            }
            if Instant::now() >= deadline {
                return Err(transport(TransportError::Timeout(crate::TimeoutKind::Idle)));
            }
        }
        loop {
            match socket.flush() {
                Ok(()) => return Ok(()),
                Err(error) if waits(&error) => {
                    if Instant::now() >= deadline {
                        return Err(transport(TransportError::Timeout(crate::TimeoutKind::Idle)));
                    }
                }
                Err(error) => return Err(transport(io_error(error))),
            }
        }
    }

    /// Send a frame masked with a fresh key.
    fn send_frame(
        &self,
        socket: &mut Socket,
        opcode: u8,
        payload: &[u8],
    ) -> Result<(), WebSocketError> {
        let mut key = [0u8; 4];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| WebSocketError::Transport(TransportError::Io(io::ErrorKind::Other)))?;
        let mut bytes = Vec::with_capacity(payload.len() + 14);
        frame::write_frame(&mut bytes, true, opcode, payload, Some(key));
        self.write_all(socket, &bytes, Instant::now() + self.limits.idle_timeout)
    }

    /// The open connection: messages both ways and the closing handshake.
    fn serve(&self, socket: &mut Socket, rest: Vec<u8>) -> Ending {
        let max = self.limits.max_body_bytes;
        let mut reader = FrameReader::new(false, max);
        reader.feed(&rest);
        let mut buffer = vec![0; self.limits.read_chunk];
        // The message being reassembled: its opcode and bytes.
        let mut partial: Option<(u8, Vec<u8>)> = None;
        // Set once we sent a Close frame: the deadline for the server's.
        let mut close_sent: Option<Instant> = None;
        loop {
            if self.queue.gone() && close_sent.is_none() {
                // Going away: close politely, but nobody is listening.
                let _ = self.send_frame(socket, frame::CLOSE, &1001u16.to_be_bytes());
                return Ending::Abandoned;
            }
            // Commands from the consumer.
            loop {
                match self.commands.try_recv() {
                    Ok(Command::Send(message)) => {
                        let length = message.len();
                        if close_sent.is_none() {
                            let result = match &message {
                                Message::Text(text) => {
                                    self.send_frame(socket, frame::TEXT, text.as_bytes())
                                }
                                Message::Binary(bytes) => {
                                    self.send_frame(socket, frame::BINARY, bytes)
                                }
                            };
                            if let Err(error) = result {
                                return Ending::Failed(error);
                            }
                        }
                        self.unsent.fetch_sub(length, Ordering::AcqRel);
                    }
                    Ok(Command::Close(code, reason)) => {
                        if close_sent.is_none() {
                            let mut payload = Vec::new();
                            if let Some(code) = code {
                                payload.extend_from_slice(&code.to_be_bytes());
                                payload.extend_from_slice(reason.as_bytes());
                            }
                            if let Err(error) = self.send_frame(socket, frame::CLOSE, &payload) {
                                return Ending::Failed(error);
                            }
                            close_sent = Some(Instant::now() + self.limits.idle_timeout);
                        }
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
            if close_sent.is_some_and(|deadline| Instant::now() >= deadline) {
                // The server never answered our Close (RFC 6455 §7.1.1).
                return Ending::Failed(WebSocketError::Transport(TransportError::Timeout(
                    crate::TimeoutKind::Idle,
                )));
            }
            // Frames already buffered.
            loop {
                let frame = match reader.next() {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(error) => {
                        let (code, failure) = match error {
                            FrameError::Protocol => (1002, WebSocketError::Protocol),
                            FrameError::TooBig => (1009, WebSocketError::MessageTooBig),
                        };
                        let _ = self.send_frame(socket, frame::CLOSE, &u16::to_be_bytes(code));
                        return Ending::Failed(failure);
                    }
                };
                match frame.opcode {
                    frame::PING => {
                        if close_sent.is_none() {
                            if let Err(error) = self.send_frame(socket, frame::PONG, &frame.payload)
                            {
                                return Ending::Failed(error);
                            }
                        }
                    }
                    frame::PONG => {}
                    frame::CLOSE => {
                        let parsed = match frame.payload.len() {
                            0 => Some((1005, String::new())),
                            1 => None,
                            _ => {
                                let code = u16::from_be_bytes([frame.payload[0], frame.payload[1]]);
                                match std::str::from_utf8(&frame.payload[2..]) {
                                    Ok(reason) if frame::is_valid_close_code(code) => {
                                        Some((code, reason.to_owned()))
                                    }
                                    _ => None,
                                }
                            }
                        };
                        let Some((code, reason)) = parsed else {
                            let _ = self.send_frame(socket, frame::CLOSE, &1002u16.to_be_bytes());
                            return Ending::Failed(WebSocketError::Protocol);
                        };
                        if close_sent.is_none() {
                            // Echo the code (RFC 6455 §5.5.1).
                            let echo = if code == 1005 {
                                Vec::new()
                            } else {
                                code.to_be_bytes().to_vec()
                            };
                            let _ = self.send_frame(socket, frame::CLOSE, &echo);
                        }
                        // Both Close frames have been seen: the closing
                        // handshake is complete and TCP may close.
                        return Ending::Clean { code, reason };
                    }
                    opcode => {
                        if close_sent.is_some() {
                            // Data after our Close is discarded.
                            continue;
                        }
                        let message = match (opcode, partial.take()) {
                            (frame::CONTINUATION, Some((kind, mut bytes))) => {
                                bytes.extend_from_slice(&frame.payload);
                                (kind, bytes)
                            }
                            (frame::CONTINUATION, None) | (_, Some(_)) => {
                                let _ =
                                    self.send_frame(socket, frame::CLOSE, &1002u16.to_be_bytes());
                                return Ending::Failed(WebSocketError::Protocol);
                            }
                            (kind, None) => (kind, frame.payload),
                        };
                        if message.1.len() as u64 > max {
                            let _ = self.send_frame(socket, frame::CLOSE, &1009u16.to_be_bytes());
                            return Ending::Failed(WebSocketError::MessageTooBig);
                        }
                        if !frame.fin {
                            partial = Some(message);
                            continue;
                        }
                        let (kind, bytes) = message;
                        let message = if kind == frame::TEXT {
                            match String::from_utf8(bytes) {
                                Ok(text) => Message::Text(text),
                                Err(_) => {
                                    let _ = self.send_frame(
                                        socket,
                                        frame::CLOSE,
                                        &1007u16.to_be_bytes(),
                                    );
                                    return Ending::Failed(WebSocketError::InvalidText);
                                }
                            }
                        } else {
                            Message::Binary(bytes)
                        };
                        self.queue.push(WebSocketEvent::Message(message));
                    }
                }
            }
            // Backpressure: leave the socket unread while the consumer
            // holds a full window.
            if self.queue.full() {
                std::thread::sleep(self.limits.poll_interval);
                continue;
            }
            match socket.read(&mut buffer) {
                Ok(0) => {
                    return Ending::Failed(WebSocketError::Transport(TransportError::Protocol(
                        crate::ProtocolError::Truncated,
                    )));
                }
                Ok(read) => reader.feed(&buffer[..read]),
                Err(error) if waits(&error) => {}
                Err(error)
                    if matches!(&socket, Socket::Tls(_))
                        && error.kind() == io::ErrorKind::UnexpectedEof =>
                {
                    return Ending::Failed(WebSocketError::Transport(TransportError::Protocol(
                        crate::ProtocolError::Truncated,
                    )));
                }
                Err(error) => return Ending::Failed(WebSocketError::Transport(io_error(error))),
            }
        }
    }
}

/// The request-target of the handshake.
fn target(url: &Url) -> String {
    let mut target = url.pathname();
    if target.is_empty() {
        target.push('/');
    }
    if let Some(query) = url.query() {
        target.push('?');
        target.push_str(query);
    }
    target
}

fn host_field(url: &Url) -> String {
    let mut host = url.host().map(|host| host.serialize()).unwrap_or_default();
    if let Some(port) = url.port() {
        host.push(':');
        host.push_str(&port.to_string());
    }
    host
}
