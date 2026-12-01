//! An in-process HTTP/1.1 server for tests (ADR 0053).
//!
//! It binds `127.0.0.1` on an ephemeral port only, answers each connection
//! on its own thread with a scripted [`Reply`], and records every request it
//! reads. It never contacts another host, so tests that use it run offline
//! and under emulated tiers. It is deliberately simple: it is a test
//! instrument, not a server implementation, and it trusts its own scripts.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustic_url::Url;

pub use crate::fixture_h2::H2Options;
pub use crate::fixture_h3::H3Options;
pub use crate::fixture_ws::{WsScript, server_frame};

/// Requests larger than this are answered with 431 and recorded truncated.
const MAX_REQUEST_HEAD: usize = 64 * 1024;
/// How long the server waits for a request before closing the connection.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(5);

/// One scripted step of a reply.
#[derive(Clone, Debug)]
pub(crate) enum Action {
    Send(Vec<u8>),
    Pause(Duration),
    Hold,
}

/// What the server does on a connection after reading the request: a
/// sequence of writes and pauses, then closing the connection.
#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub(crate) actions: Vec<Action>,
}

impl Reply {
    /// A reply that closes the connection without writing anything.
    pub fn new() -> Self {
        Self::default()
    }

    /// A complete response with a `Content-Length` and the given fields.
    pub fn response(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Self {
        let mut bytes = format!(
            "HTTP/1.1 {status} {}\r\n",
            if status == 200 { "OK" } else { "Fixture" }
        )
        .into_bytes();
        for (name, value) in headers {
            bytes.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        bytes.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        bytes.extend_from_slice(body);
        Self::new().send(bytes)
    }

    /// Write these bytes verbatim.
    pub fn send(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.actions.push(Action::Send(bytes.into()));
        self
    }

    /// Write `bytes` in pieces of `piece` bytes with `interval` between them.
    pub fn drip(mut self, bytes: &[u8], piece: usize, interval: Duration) -> Self {
        for chunk in bytes.chunks(piece.max(1)) {
            self.actions.push(Action::Send(chunk.to_vec()));
            self.actions.push(Action::Pause(interval));
        }
        self
    }

    /// Wait before the next step.
    pub fn pause(mut self, duration: Duration) -> Self {
        self.actions.push(Action::Pause(duration));
        self
    }

    /// Keep the connection open, writing nothing more, until the client
    /// closes it or the server stops.
    pub fn hold(mut self) -> Self {
        self.actions.push(Action::Hold);
        self
    }
}

/// A request as the fixture server read it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedRequest {
    /// The method.
    pub method: String,
    /// The request-target as sent.
    pub target: String,
    /// Header fields in order, names as sent.
    pub headers: Vec<(String, String)>,
    /// The body, read by its `Content-Length`.
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// The first value of a header field, compared case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

type RouteHandler = Arc<dyn Fn(&RecordedRequest) -> Reply + Send + Sync>;

pub(crate) struct Shared {
    tls: Option<Arc<rustls::ServerConfig>>,
    /// Serve HTTP/2 when the client negotiates it.
    h2: Option<H2Options>,
    /// Serve every connection as a WebSocket.
    ws: Option<WsScript>,
    routes: HashMap<String, Reply>,
    handler: Option<RouteHandler>,
    pub(crate) stop: AtomicBool,
    pub(crate) log: Mutex<Vec<RecordedRequest>>,
    connections: AtomicUsize,
    /// HTTP/2 streams refused so far, over all connections.
    pub(crate) refused: AtomicUsize,
    /// An `Alt-Svc` value added to every routed reply (HTTP/3 servers).
    alt_svc: Option<String>,
    /// QUIC connections accepted so far.
    pub(crate) h3_connections: AtomicUsize,
    /// HTTP/3 requests refused so far.
    pub(crate) h3_refused: AtomicUsize,
}

impl Shared {
    /// The reply for a request: dynamic handler if present, else a
    /// conditional route (`if-none-match` / `if-modified-since`), then the
    /// exact target, then the path without its query, else 404.
    pub(crate) fn route(&self, request: &RecordedRequest) -> Reply {
        let reply = if let Some(handler) = &self.handler {
            handler(request)
        } else {
            let path = request.target.split('?').next().unwrap_or_default();
            let by_etag = request
                .header("if-none-match")
                .map(|value| format!("{} if-none-match={value}", request.target));
            let by_modified = request
                .header("if-modified-since")
                .map(|value| format!("{} if-modified-since={value}", request.target));
            by_etag
                .and_then(|key| self.routes.get(&key))
                .or_else(|| by_modified.and_then(|key| self.routes.get(&key)))
                .or_else(|| self.routes.get(&request.target))
                .or_else(|| self.routes.get(path))
                .cloned()
                .unwrap_or_else(|| Reply::response(404, &[], b"not found"))
        };
        match &self.alt_svc {
            Some(value) => reply.with_header("alt-svc", value),
            None => reply,
        }
    }
}

/// A running loopback fixture server; dropping it stops it.
pub struct FixtureServer {
    address: SocketAddr,
    shared: Arc<Shared>,
    acceptor: Option<JoinHandle<()>>,
    /// The QUIC side of an HTTP/3 server: its UDP address and thread.
    h3: Option<(SocketAddr, JoinHandle<()>)>,
}

impl FixtureServer {
    /// Bind `127.0.0.1:0` and serve `routes`, keyed by request-target
    /// (an exact match first, then the path without its query). Unknown
    /// targets get a 404. Routes `"<target> if-none-match=<value>"` and
    /// `"<target> if-modified-since=<value>"` take precedence for
    /// conditional requests.
    pub fn start<'a>(routes: impl IntoIterator<Item = (&'a str, Reply)>) -> io::Result<Self> {
        Self::bind(routes, None, None, None)
    }

    /// Like [`Self::start`], answering every request via `handler` (for
    /// sequential or header-dependent test scripts).
    pub fn start_handler(
        handler: impl Fn(&RecordedRequest) -> Reply + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::bind_with(
            std::iter::empty(),
            Some(Arc::new(handler)),
            None,
            None,
            None,
            None,
        )
    }

    /// A WebSocket server (`ws://127.0.0.1:<port>`): every connection is a
    /// WebSocket handshake answered by `script`, then an echo server.
    /// [`Self::url`] uses `ws`.
    pub fn start_websocket(script: WsScript) -> io::Result<Self> {
        Self::bind_ws(script, None)
    }

    /// Like [`Self::start_websocket`] over TLS (`wss`).
    pub fn start_websocket_tls(
        script: WsScript,
        certificate_pem: &[u8],
        key_pem: &[u8],
    ) -> io::Result<Self> {
        let config = server_config(certificate_pem, key_pem, &[b"http/1.1"])?;
        Self::bind_ws(script, Some(Arc::new(config)))
    }

    fn bind_ws(script: WsScript, tls: Option<Arc<rustls::ServerConfig>>) -> io::Result<Self> {
        Self::bind(std::iter::empty(), tls, None, Some(script))
    }

    /// Like [`Self::start`], but every connection is TLS with the given
    /// PEM certificate chain and PKCS#8 PEM key (test-only material under
    /// `tests/fixtures/tls`). [`Self::url`] then uses `https`.
    pub fn start_tls<'a>(
        routes: impl IntoIterator<Item = (&'a str, Reply)>,
        certificate_pem: &[u8],
        key_pem: &[u8],
    ) -> io::Result<Self> {
        let config = server_config(certificate_pem, key_pem, &[b"http/1.1"])?;
        Self::bind(routes, Some(Arc::new(config)), None, None)
    }

    /// Like [`Self::start_tls`], answering every request via `handler`.
    pub fn start_tls_handler(
        handler: impl Fn(&RecordedRequest) -> Reply + Send + Sync + 'static,
        certificate_pem: &[u8],
        key_pem: &[u8],
    ) -> io::Result<Self> {
        let config = server_config(certificate_pem, key_pem, &[b"http/1.1"])?;
        Self::bind_with(
            std::iter::empty(),
            Some(Arc::new(handler)),
            Some(Arc::new(config)),
            None,
            None,
            None,
        )
    }

    /// Like [`Self::start_tls`], but the server offers HTTP/2 by ALPN
    /// (and still answers HTTP/1.1 clients). Each HTTP/2 stream is
    /// answered from the same routes; `options` script protocol
    /// misbehaviour.
    pub fn start_h2<'a>(
        routes: impl IntoIterator<Item = (&'a str, Reply)>,
        certificate_pem: &[u8],
        key_pem: &[u8],
        options: H2Options,
    ) -> io::Result<Self> {
        let config = server_config(certificate_pem, key_pem, &[b"h2", b"http/1.1"])?;
        Self::bind(routes, Some(Arc::new(config)), Some(options), None)
    }

    /// Like [`Self::start_h2`], answering every request via `handler`.
    pub fn start_h2_handler(
        handler: impl Fn(&RecordedRequest) -> Reply + Send + Sync + 'static,
        certificate_pem: &[u8],
        key_pem: &[u8],
        options: H2Options,
    ) -> io::Result<Self> {
        let config = server_config(certificate_pem, key_pem, &[b"h2", b"http/1.1"])?;
        Self::bind_with(
            std::iter::empty(),
            Some(Arc::new(handler)),
            Some(Arc::new(config)),
            Some(options),
            None,
            None,
        )
    }

    /// Like [`Self::start_h2`], plus HTTP/3 over QUIC on a UDP port of
    /// `127.0.0.1` ([`Self::h3_address`]). Every reply, over any version,
    /// advertises it with `Alt-Svc` unless `options` says otherwise.
    pub fn start_h3<'a>(
        routes: impl IntoIterator<Item = (&'a str, Reply)>,
        certificate_pem: &[u8],
        key_pem: &[u8],
        options: H3Options,
    ) -> io::Result<Self> {
        Self::bind_h3(routes, None, certificate_pem, key_pem, options)
    }

    /// Like [`Self::start_h3`], answering every request via `handler`.
    pub fn start_h3_handler(
        handler: impl Fn(&RecordedRequest) -> Reply + Send + Sync + 'static,
        certificate_pem: &[u8],
        key_pem: &[u8],
        options: H3Options,
    ) -> io::Result<Self> {
        Self::bind_h3(
            std::iter::empty(),
            Some(Arc::new(handler)),
            certificate_pem,
            key_pem,
            options,
        )
    }

    fn bind_h3<'a>(
        routes: impl IntoIterator<Item = (&'a str, Reply)>,
        handler: Option<RouteHandler>,
        certificate_pem: &[u8],
        key_pem: &[u8],
        options: H3Options,
    ) -> io::Result<Self> {
        let tcp = server_config(certificate_pem, key_pem, &[b"h2", b"http/1.1"])?;
        let quic = server_config(certificate_pem, key_pem, &[b"h3"])?;
        let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        let udp = socket.local_addr()?;
        let alt_svc = options.alt_svc.clone().unwrap_or_else(|| {
            let max_age = options
                .max_age
                .map(|seconds| format!("; ma={seconds}"))
                .unwrap_or_default();
            format!("h3=\":{}\"{max_age}", udp.port())
        });
        let advertise = options.advertise.then_some(alt_svc);
        let mut server = Self::bind_with(
            routes,
            handler,
            Some(Arc::new(tcp)),
            Some(H2Options::default()),
            None,
            advertise,
        )?;
        let shared = Arc::clone(&server.shared);
        let thread = std::thread::Builder::new()
            .name("rustic-net fixture h3".to_owned())
            .spawn(move || crate::fixture_h3::serve(&socket, Arc::new(quic), &shared, &options))?;
        server.h3 = Some((udp, thread));
        Ok(server)
    }

    /// The UDP address of an HTTP/3 server.
    pub fn h3_address(&self) -> Option<SocketAddr> {
        self.h3.as_ref().map(|(address, _)| *address)
    }

    /// QUIC connections accepted so far.
    pub fn h3_connections(&self) -> usize {
        self.shared.h3_connections.load(Ordering::SeqCst)
    }

    fn bind<'a>(
        routes: impl IntoIterator<Item = (&'a str, Reply)>,
        tls: Option<Arc<rustls::ServerConfig>>,
        h2: Option<H2Options>,
        ws: Option<WsScript>,
    ) -> io::Result<Self> {
        Self::bind_with(routes, None, tls, h2, ws, None)
    }

    fn bind_with<'a>(
        routes: impl IntoIterator<Item = (&'a str, Reply)>,
        handler: Option<RouteHandler>,
        tls: Option<Arc<rustls::ServerConfig>>,
        h2: Option<H2Options>,
        ws: Option<WsScript>,
        alt_svc: Option<String>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared {
            tls,
            h2,
            ws,
            routes: routes
                .into_iter()
                .map(|(target, reply)| (target.to_owned(), reply))
                .collect(),
            handler,
            stop: AtomicBool::new(false),
            log: Mutex::new(Vec::new()),
            connections: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            alt_svc,
            h3_connections: AtomicUsize::new(0),
            h3_refused: AtomicUsize::new(0),
        });
        let accept_shared = Arc::clone(&shared);
        let acceptor = std::thread::Builder::new()
            .name("rustic-net fixture".to_owned())
            .spawn(move || accept_loop(&listener, &accept_shared))?;
        Ok(Self {
            address,
            shared,
            acceptor: Some(acceptor),
            h3: None,
        })
    }

    /// The bound loopback address.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// `http://127.0.0.1:<port>` (or `https` for a TLS server) plus `path`, parsed.
    pub fn url(&self, path: &str) -> Url {
        let scheme = match (self.shared.tls.is_some(), self.shared.ws.is_some()) {
            (true, false) => "https",
            (false, false) => "http",
            (true, true) => "wss",
            (false, true) => "ws",
        };
        Url::parse(&format!("{scheme}://{}{path}", self.address), None)
            .expect("fixture URLs are valid")
    }

    /// Requests read so far, in arrival order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Connections accepted so far.
    pub fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::SeqCst)
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept so the thread sees the flag.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
        if let Some((_, thread)) = self.h3.take() {
            let _ = thread.join();
        }
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else { continue };
        shared.connections.fetch_add(1, Ordering::SeqCst);
        let shared = Arc::clone(shared);
        let _ = std::thread::Builder::new()
            .name("rustic-net fixture connection".to_owned())
            .spawn(move || serve(stream, &shared));
    }
}

fn serve(stream: TcpStream, shared: &Shared) {
    let _ = stream.set_nodelay(true);
    if stream.set_read_timeout(Some(TICK)).is_err() {
        return;
    }
    match &shared.tls {
        None if shared.ws.is_some() => {
            crate::fixture_ws::serve(stream, shared, shared.ws.as_ref().expect("checked"));
        }
        None => respond(stream, shared),
        Some(config) => {
            let Ok(connection) = rustls::ServerConnection::new(Arc::clone(config)) else {
                return;
            };
            let mut secure = rustls::StreamOwned::new(connection, stream);
            let started = Instant::now();
            while secure.conn.is_handshaking() {
                match secure.conn.complete_io(&mut secure.sock) {
                    Ok((0, 0)) => return,
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => return,
                }
                if shared.stop.load(Ordering::SeqCst) || started.elapsed() > REQUEST_TIMEOUT {
                    return;
                }
            }
            match (&shared.h2, secure.conn.alpn_protocol()) {
                _ if shared.ws.is_some() => {
                    crate::fixture_ws::serve(secure, shared, shared.ws.as_ref().expect("checked"));
                }
                (Some(options), Some(b"h2")) => crate::fixture_h2::serve(secure, shared, options),
                _ => respond(secure, shared),
            }
        }
    }
}

fn respond(mut stream: impl Read + Write, shared: &Shared) {
    let Some(request) = read_request(&mut stream, shared) else {
        return;
    };
    let reply = shared.route(&request);
    shared
        .log
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(request);
    for action in reply.actions {
        let stopped = || shared.stop.load(Ordering::SeqCst);
        match action {
            Action::Send(bytes) => {
                if stream
                    .write_all(&bytes)
                    .and_then(|()| stream.flush())
                    .is_err()
                {
                    return;
                }
            }
            Action::Pause(duration) => {
                let until = Instant::now() + duration;
                while Instant::now() < until && !stopped() {
                    std::thread::sleep(TICK.min(until.saturating_duration_since(Instant::now())));
                }
            }
            Action::Hold => {
                let mut byte = [0; 1];
                while !stopped() {
                    match stream.read(&mut byte) {
                        Ok(0) => return,
                        Ok(_) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => return,
                    }
                }
            }
        }
        if stopped() {
            return;
        }
    }
}

fn read_request(stream: &mut (impl Read + Write), shared: &Shared) -> Option<RecordedRequest> {
    let started = Instant::now();
    let mut data = Vec::new();
    let mut buffer = [0; 4096];
    let head_end = loop {
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        // A TLS ClientHello (record type 22) to a plain server: close, as
        // a real HTTP server would after failing to parse it.
        if data.first() == Some(&0x16) {
            return None;
        }
        if data.len() > MAX_REQUEST_HEAD {
            let _ = Write::write_all(stream, &Reply::response(431, &[], b"").actions_bytes());
            return None;
        }
        if shared.stop.load(Ordering::SeqCst) || started.elapsed() > REQUEST_TIMEOUT {
            return None;
        }
        match stream.read(&mut buffer) {
            Ok(0) => return None,
            Ok(read) => data.extend_from_slice(&buffer[..read]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return None,
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end - 4]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_owned();
    let target = request_line.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_owned(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end..].to_vec();
    while body.len() < length {
        if shared.stop.load(Ordering::SeqCst) || started.elapsed() > REQUEST_TIMEOUT {
            return None;
        }
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => body.extend_from_slice(&buffer[..read]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return None,
        }
    }
    body.truncate(length);
    Some(RecordedRequest {
        method,
        target,
        headers,
        body,
    })
}

/// A TLS server configuration for test material, offering `alpn`.
fn server_config(
    certificate_pem: &[u8],
    key_pem: &[u8],
    alpn: &[&[u8]],
) -> io::Result<rustls::ServerConfig> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let invalid = |_| io::Error::from(io::ErrorKind::InvalidInput);
    let chain = CertificateDer::pem_slice_iter(certificate_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(invalid)?;
    let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(invalid)?;
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    Ok(config)
}

impl Reply {
    /// The reply with a header field added after the status line of its
    /// first write (scripts that write no response are unchanged).
    fn with_header(mut self, name: &str, value: &str) -> Self {
        if let Some(Action::Send(bytes)) = self.actions.first_mut() {
            if let Some(end) = bytes.windows(2).position(|pair| pair == b"\r\n") {
                if bytes.starts_with(b"HTTP/") {
                    let field = format!("{name}: {value}\r\n");
                    bytes.splice(end + 2..end + 2, field.into_bytes());
                }
            }
        }
        self
    }

    fn actions_bytes(&self) -> Vec<u8> {
        self.actions
            .iter()
            .filter_map(|action| match action {
                Action::Send(bytes) => Some(bytes.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect()
    }
}
