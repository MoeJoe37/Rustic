use std::cell::Cell;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustic_base::CancellationToken;

use crate::coding::ContentDecoder;
use crate::h2::pool::{Context, Job, Pool, PoolKey, Sink, Spawn};
use crate::pipe::{Consumer, Producer, Wait, pipe};
use crate::remote::{Connector, ExchangeHooks};
use crate::response::{BodyDecoder, HeadParser, ProtocolError, ResponseHead, framing};
use crate::tls::{CertificateError, TlsConfig, TlsFailure, classify};
use crate::{LimitsError, NetworkPolicy, PolicyError, Request, Resolver, TransportLimits};

/// Starts HTTP/1.1 exchanges with origins the [`NetworkPolicy`] allows.
///
/// Each exchange runs on its own thread, checking cancellation and deadlines
/// between short waits for socket I/O (ADR 0052).
/// The page-visible order of results is decided by the consumer, which
/// drains [`Exchange`] events from its own task source.
#[derive(Clone, Debug)]
pub struct Transport {
    policy: Arc<NetworkPolicy>,
    limits: TransportLimits,
    tls: Arc<std::sync::OnceLock<Option<TlsConfig>>>,
    /// Where exchanges run when not on this process's threads (a network
    /// process, ISO-07).
    connector: Option<Arc<dyn Connector>>,
    /// Resolves the hosts of origins the policy lets resolve.
    resolver: ResolverHandle,
    /// Live HTTP/2 connections, shared by clones of this transport.
    pool: Arc<Pool>,
}

/// The resolver a transport uses (the system resolver by default).
#[derive(Clone)]
struct ResolverHandle(Arc<Resolver>);

impl std::ops::Deref for ResolverHandle {
    type Target = Resolver;
    fn deref(&self) -> &Resolver {
        &*self.0
    }
}

impl fmt::Debug for ResolverHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Resolver")
    }
}

impl Transport {
    /// A transport over a fixed policy. The limits are validated.
    pub fn new(policy: NetworkPolicy, limits: TransportLimits) -> Result<Self, LimitsError> {
        limits.validate()?;
        Ok(Self {
            policy: Arc::new(policy),
            limits,
            tls: Arc::new(std::sync::OnceLock::new()),
            connector: None,
            resolver: ResolverHandle(Arc::new(crate::cached_system_resolver)),
            pool: Arc::new(Pool::default()),
        })
    }

    /// Share `pool` with other transports (the network process creates a
    /// transport per request but keeps one pool).
    pub fn with_pool(mut self, pool: Arc<Pool>) -> Self {
        self.pool = pool;
        self
    }

    /// The pool of live HTTP/2 connections.
    pub fn pool(&self) -> &Arc<Pool> {
        &self.pool
    }

    /// Resolve host names with `resolver` instead of the system resolver
    /// (tests). Its results pass the same public-address check.
    pub fn with_resolver(mut self, resolver: Arc<Resolver>) -> Self {
        self.resolver = ResolverHandle(resolver);
        self
    }

    /// The connector exchanges run through, if any.
    pub(crate) fn connector(&self) -> Option<&Arc<dyn Connector>> {
        self.connector.as_ref()
    }

    /// Run every exchange through `connector` (a network process) instead
    /// of on this process's threads. The policy is still checked here,
    /// before anything is handed over; the connector receives only the
    /// address this policy granted.
    pub fn with_connector(mut self, connector: Arc<dyn Connector>) -> Self {
        self.connector = Some(connector);
        self
    }

    /// Verify `https` certificates with `tls` instead of the platform
    /// verifier (enterprise roots or a test CA). Verification itself can
    /// never be turned off.
    pub fn with_tls(mut self, tls: TlsConfig) -> Self {
        self.tls = Arc::new(std::sync::OnceLock::from(Some(tls)));
        self
    }

    /// The address the policy grants for `url`, or why it refuses.
    pub(crate) fn address_for(&self, url: &rustic_url::Url) -> Result<SocketAddr, TransportError> {
        self.policy
            .address(url, &*self.resolver)
            .map_err(|error| match error {
                PolicyError::NotResolved => TransportError::NameNotResolved,
                PolicyError::NotPublic => TransportError::NotPublic,
                _ => TransportError::Blocked,
            })
    }

    /// The TLS configuration (see [`Self::with_tls`]).
    pub(crate) fn tls_config(&self) -> Option<TlsConfig> {
        self.tls()
    }

    /// The TLS configuration, creating the platform one on first use.
    fn tls(&self) -> Option<TlsConfig> {
        self.tls.get_or_init(|| TlsConfig::platform().ok()).clone()
    }

    /// The limits every exchange uses.
    pub fn limits(&self) -> &TransportLimits {
        &self.limits
    }

    /// Start an exchange. Policy failures are reported here, before any
    /// socket is opened; everything later arrives as
    /// [`NetEvent::Failed`].
    ///
    /// `https` verifies the server certificate (ADR 0051); a failure is
    /// [`TransportError::Certificate`] and is never retried over `http`.
    pub fn start(&self, request: Request) -> Result<Exchange, TransportError> {
        let address = self.address_for(request.url())?;
        if let Some(connector) = &self.connector {
            return connector.start(request, address, &self.limits);
        }
        let tls = if request.url().scheme() == "https" {
            Some(self.tls().ok_or(TransportError::TlsUnavailable)?)
        } else {
            None
        };
        let cancel = CancellationToken::default();
        let (producer, consumer) = pipe(self.limits.buffer_window);
        let exchange = Exchange {
            cancel: cancel.clone(),
            consumer,
            ended: Cell::new(false),
            hooks: None,
            tee: std::cell::RefCell::new(None),
        };
        let job = Job {
            sink: Sink {
                producer,
                cancel,
                deadline: self
                    .limits
                    .total_timeout
                    .map(|total| Instant::now() + total),
            },
            retried: false,
            request,
        };
        let key = tls
            .as_ref()
            .map(|tls| PoolKey::new(&job.request, address, tls.id()));
        // HTTP/3 where the origin advertised it (ADR 0106).
        let alternative = match (&tls, &key) {
            (Some(tls), Some(key)) => tls.quic().and_then(|quic| {
                let alt_key = (key.origin.clone(), key.partition.clone());
                let port = self
                    .pool
                    .alternatives
                    .alternative(&alt_key, Instant::now())?;
                Some((quic, alt_key, port))
            }),
            _ => None,
        };
        let job = match alternative {
            Some(((crypto, id), alt_key, port)) => {
                let key = key.clone().expect("https has a pool key");
                let h3_key = PoolKey {
                    address: SocketAddr::new(address.ip(), port),
                    tls: id,
                    ..key.clone()
                };
                let Some(job) = self.pool.submit(&h3_key, job) else {
                    return Ok(exchange);
                };
                let starter = Arc::new(Starter {
                    tls,
                    limits: self.limits.clone(),
                    address,
                    pool: Arc::clone(&self.pool),
                    key: Some(key),
                });
                let server_name = server_name(job.request.url())?;
                crate::h3::driver::start(
                    job,
                    crate::h3::driver::Start {
                        limits: self.limits.clone(),
                        pool: Arc::clone(&self.pool),
                        key: h3_key,
                        alt_key,
                        server_name,
                        crypto,
                        fallback: spawner(&starter),
                    },
                )?;
                return Ok(exchange);
            }
            None => job,
        };
        let job = match &key {
            Some(key) => match self.pool.submit(key, job) {
                None => return Ok(exchange),
                Some(job) => job,
            },
            None => job,
        };
        let starter = Arc::new(Starter {
            tls,
            limits: self.limits.clone(),
            address,
            pool: Arc::clone(&self.pool),
            key,
        });
        starter.start(job)?;
        Ok(exchange)
    }
}

/// A spawner that runs jobs on new TCP connections through `starter`.
fn spawner(starter: &Arc<Starter>) -> Spawn {
    let respawn = Arc::clone(starter);
    Arc::new(move |job: Job| {
        let producer = job.sink.producer.clone_handle();
        if let Err(error) = respawn.start(job) {
            let _ = producer.try_push(NetEvent::Failed(error));
        }
    })
}

/// The TLS server name of `url`'s host as QUIC takes it: an IP address
/// without brackets, or the domain.
fn server_name(url: &rustic_url::Url) -> Result<String, TransportError> {
    let host = url
        .host()
        .ok_or(TransportError::Certificate(CertificateError::Other))?;
    Ok(match (host.ipv4(), host.ipv6()) {
        (Some(octets), _) => std::net::IpAddr::from(octets).to_string(),
        (_, Some(segments)) => std::net::IpAddr::from(segments).to_string(),
        _ => host.serialize(),
    })
}

/// Starts exchanges on new connections to one address; HTTP/2 connection
/// threads use it to requeue jobs they cannot serve.
struct Starter {
    tls: Option<TlsConfig>,
    limits: TransportLimits,
    address: SocketAddr,
    pool: Arc<Pool>,
    key: Option<PoolKey>,
}

impl Starter {
    fn start(self: &Arc<Self>, job: Job) -> Result<(), TransportError> {
        let starter = Arc::clone(self);
        std::thread::Builder::new()
            .name("rustic-net exchange".to_owned())
            .spawn(move || {
                let run = Run {
                    alt: starter
                        .key
                        .clone()
                        .map(|key| (Arc::clone(&starter.pool), key)),
                    tls: starter.tls.clone(),
                    limits: starter.limits.clone(),
                    cancel: job.sink.cancel.clone(),
                    producer: job.sink.producer,
                    deadline: job.sink.deadline,
                };
                let request = job.request;
                let outcome = run.exchange(&request, starter.address);
                let end = match outcome {
                    Ok(None) => NetEvent::Finished,
                    Ok(Some(socket)) => {
                        let Some(key) = starter.key.clone() else {
                            return;
                        };
                        let first = Job {
                            request,
                            sink: Sink {
                                producer: run.producer,
                                cancel: run.cancel,
                                deadline: run.deadline,
                            },
                            retried: job.retried,
                        };
                        let spawn = spawner(&starter);
                        crate::h2::pool::drive(
                            socket,
                            first,
                            Context {
                                limits: starter.limits.clone(),
                                pool: Arc::clone(&starter.pool),
                                key,
                                spawn,
                            },
                        );
                        return;
                    }
                    Err(error) => NetEvent::Failed(error),
                };
                // Control events never wait for the window; a gone consumer is fine.
                let _ = run.producer.push(end, run.limits.poll_interval, || true);
            })
            .map(|_| ())
            .map_err(|error| TransportError::Io(error.kind()))
    }
}

/// What an exchange reports, in order: one [`NetEvent::Response`], any
/// number of [`NetEvent::Body`] pieces, then [`NetEvent::Finished`]; or a
/// [`NetEvent::Failed`] at any point.
#[derive(Debug, Eq, PartialEq)]
pub enum NetEvent {
    /// The final response head (interim 1xx responses are skipped).
    Response(ResponseHead),
    /// Decoded body bytes, never empty.
    Body(Vec<u8>),
    /// The body is complete.
    Finished,
    /// The exchange stopped. No further events follow.
    Failed(TransportError),
}

/// One running request. Dropping it cancels the request.
pub struct Exchange {
    pub(crate) cancel: CancellationToken,
    pub(crate) consumer: Consumer,
    pub(crate) ended: Cell<bool>,
    /// Told about consumption and cancellation when the exchange runs in
    /// another process.
    pub(crate) hooks: Option<Arc<dyn ExchangeHooks>>,
    /// A copy of the body kept as the consumer reads it, handed on once
    /// the body is complete (the HTTP cache fills this way, TD-165).
    pub(crate) tee: std::cell::RefCell<Option<Tee>>,
}

/// The body copy of [`Exchange::tee`].
pub(crate) struct Tee {
    body: Vec<u8>,
    max_bytes: usize,
    done: Box<dyn FnOnce(Vec<u8>) + Send>,
}

impl Tee {
    /// Keep at most `max_bytes` and give the body to `done` once it ends.
    pub(crate) fn new(max_bytes: usize, done: Box<dyn FnOnce(Vec<u8>) + Send>) -> Self {
        Self {
            body: Vec::new(),
            max_bytes,
            done,
        }
    }
}

impl Exchange {
    /// Request cancellation. The network thread stops at its next check
    /// (within one `poll_interval` once connected) and reports
    /// [`TransportError::Cancelled`] unless it already finished.
    pub fn cancel(&self) {
        self.cancel.cancel();
        if let Some(hooks) = &self.hooks {
            if !self.ended.get() {
                hooks.cancelled();
            }
        }
    }

    /// The next event, waiting at most `timeout` (`None` waits until one
    /// arrives). Returns `None` on timeout and after the final event.
    pub fn next_event(&self, timeout: Option<Duration>) -> Option<NetEvent> {
        if self.ended.get() {
            return None;
        }
        let event = self
            .consumer
            .next(timeout.map(|timeout| Instant::now() + timeout))?;
        match &event {
            NetEvent::Finished => {
                self.ended.set(true);
                if let Some(tee) = self.tee.borrow_mut().take() {
                    (tee.done)(tee.body);
                }
            }
            NetEvent::Failed(_) => {
                self.ended.set(true);
                self.tee.borrow_mut().take();
            }
            NetEvent::Body(bytes) => {
                if let Some(hooks) = &self.hooks {
                    hooks.consumed(bytes.len());
                }
                let mut tee = self.tee.borrow_mut();
                if let Some(copy) = tee.as_mut() {
                    if bytes.len() > copy.max_bytes - copy.body.len() {
                        // Too large to keep: nothing is handed on.
                        *tee = None;
                    } else {
                        copy.body.extend_from_slice(bytes);
                    }
                }
            }
            NetEvent::Response(_) => {}
        }
        Some(event)
    }

    /// Bump `signal` whenever this exchange receives an event, so one
    /// thread can wait on many exchanges ([`crate::fetch::FetchController`]).
    pub fn attach(&self, signal: Arc<crate::pipe::Signal>) {
        self.consumer.attach(signal);
    }

    /// An exchange that delivers `body` and finishes, for a response
    /// served from the HTTP cache (its head is returned separately).
    pub(crate) fn from_body(body: Vec<u8>) -> Self {
        let (producer, consumer) = pipe(body.len().max(1));
        // An empty window accepts one body event, and control events are
        // never held back, so neither push waits.
        if !body.is_empty() {
            let _ = producer.push(NetEvent::Body(body), Duration::ZERO, || true);
        }
        let _ = producer.push(NetEvent::Finished, Duration::ZERO, || true);
        Self {
            cancel: CancellationToken::default(),
            consumer,
            ended: Cell::new(false),
            hooks: None,
            tee: std::cell::RefCell::new(None),
        }
    }

    /// Body bytes buffered now, and the most ever buffered.
    pub fn buffered_bytes(&self) -> (usize, usize) {
        self.consumer.buffered()
    }

    /// Wait for the whole response.
    pub fn collect(self) -> Result<(ResponseHead, Vec<u8>), TransportError> {
        let mut head = None;
        let mut body = Vec::new();
        while let Some(event) = self.next_event(None) {
            match event {
                NetEvent::Response(response) => head = Some(response),
                NetEvent::Body(bytes) => body.extend_from_slice(&bytes),
                NetEvent::Finished => break,
                NetEvent::Failed(error) => return Err(error),
            }
        }
        head.map(|head| (head, body))
            .ok_or(TransportError::Protocol(ProtocolError::Truncated))
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl fmt::Debug for Exchange {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Exchange")
            .field("ended", &self.ended.get())
            .finish_non_exhaustive()
    }
}

/// Which time limit ended an exchange.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimeoutKind {
    /// No socket progress for `idle_timeout`.
    Idle,
    /// The whole exchange exceeded `total_timeout`.
    Total,
}

/// Why an exchange did not complete. Errors carry no URL or content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportError {
    /// The origin is not in the [`NetworkPolicy`].
    Blocked,
    /// No TLS configuration is available for `https` (the platform
    /// verifier could not be created and none was given).
    TlsUnavailable,
    /// The server certificate was refused. There is no override.
    Certificate(CertificateError),
    /// The TLS handshake or record layer failed for another reason.
    Tls,
    /// The connection could not be established.
    Connect(io::ErrorKind),
    /// Connecting took longer than `connect_timeout`.
    ConnectTimeout,
    /// A socket operation failed after connecting.
    Io(io::ErrorKind),
    /// A time limit was reached.
    Timeout(TimeoutKind),
    /// [`Exchange::cancel`] was called or the exchange was dropped.
    Cancelled,
    /// The response violated HTTP/1.1 or a [`TransportLimits`] bound.
    Protocol(ProtocolError),
    /// The network process that ran the exchange stopped, broke the
    /// protocol or could not be started (ISO-07). The request is not
    /// retried.
    NetworkProcess,
    /// The host name of an allowed origin did not resolve.
    NameNotResolved,
    /// The host resolved only to loopback, private or other non-public
    /// addresses, which a resolved origin never reaches.
    NotPublic,
}

impl fmt::Display for TransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked => formatter.write_str("origin not allowed by the network policy"),
            Self::TlsUnavailable => formatter.write_str("no TLS configuration is available"),
            Self::Certificate(error) => error.fmt(formatter),
            Self::Tls => formatter.write_str("TLS handshake failed"),
            Self::Connect(kind) => write!(formatter, "connection failed: {kind}"),
            Self::ConnectTimeout => formatter.write_str("connection timed out"),
            Self::Io(kind) => write!(formatter, "network error: {kind}"),
            Self::Timeout(TimeoutKind::Idle) => {
                formatter.write_str("no network progress before the idle timeout")
            }
            Self::Timeout(TimeoutKind::Total) => {
                formatter.write_str("request exceeded its total timeout")
            }
            Self::Cancelled => formatter.write_str("request cancelled"),
            Self::Protocol(error) => error.fmt(formatter),
            Self::NetworkProcess => formatter.write_str("the network process stopped"),
            Self::NameNotResolved => formatter.write_str("the host name did not resolve"),
            Self::NotPublic => formatter.write_str(
                "the host resolved only to local or private addresses, which remote origins never reach",
            ),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<ProtocolError> for TransportError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

/// The network thread's state for one exchange.
struct Run {
    /// Where `Alt-Svc` fields of `https` responses are recorded.
    alt: Option<(Arc<Pool>, PoolKey)>,
    tls: Option<TlsConfig>,
    limits: TransportLimits,
    cancel: CancellationToken,
    producer: Producer,
    deadline: Option<Instant>,
}

type Socket = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// Plain Windows sockets use nonblocking I/O so short Winsock read timeouts
/// cannot terminate a live exchange with an uncategorized socket error.
#[cfg(windows)]
struct PollingSocket<'a> {
    stream: &'a TcpStream,
    interval: Duration,
}

#[cfg(windows)]
impl PollingSocket<'_> {
    fn wait<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
        {
            std::thread::sleep(self.interval);
        }
        result
    }
}

#[cfg(windows)]
impl Read for PollingSocket<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let result = self.stream.read(bytes);
        self.wait(result)
    }
}

#[cfg(windows)]
impl Write for PollingSocket<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let result = self.stream.write(bytes);
        self.wait(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

impl Run {
    /// Run the exchange over HTTP/1.1, or return the connected socket when
    /// the server chose HTTP/2 by ALPN.
    fn exchange(
        &self,
        request: &Request,
        address: SocketAddr,
    ) -> Result<Option<Box<Socket>>, TransportError> {
        self.check_stopped()?;
        let mut connect_for = self.limits.connect_timeout;
        if let Some(deadline) = self.deadline {
            connect_for = connect_for.min(deadline.saturating_duration_since(Instant::now()));
            if connect_for.is_zero() {
                return Err(TransportError::Timeout(TimeoutKind::Total));
            }
        }
        let mut stream = TcpStream::connect_timeout(&address, connect_for).map_err(|error| {
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) {
                if self.past_deadline() {
                    TransportError::Timeout(TimeoutKind::Total)
                } else {
                    TransportError::ConnectTimeout
                }
            } else {
                TransportError::Connect(error.kind())
            }
        })?;
        let tick = self.limits.poll_interval;
        let setup = |error: io::Error| TransportError::Io(error.kind());
        stream.set_nodelay(true).map_err(setup)?;
        if !cfg!(windows) || self.tls.is_some() {
            stream.set_read_timeout(Some(tick)).map_err(setup)?;
            stream.set_write_timeout(Some(tick)).map_err(setup)?;
        }
        let result = match &self.tls {
            None => {
                #[cfg(windows)]
                let mut stream = {
                    stream.set_nonblocking(true).map_err(setup)?;
                    PollingSocket {
                        stream: &stream,
                        interval: tick,
                    }
                };
                self.over(&mut stream, request)
            }
            Some(tls) => {
                let connection = tls
                    .connect(request.url())
                    .map_err(TransportError::Certificate)?;
                let mut secure = Box::new(rustls::StreamOwned::new(connection, stream));
                if let Err(error) = self.handshake(&mut secure) {
                    let _ = secure.sock.shutdown(Shutdown::Both);
                    return Err(error);
                }
                if secure.conn.alpn_protocol() == Some(b"h2") {
                    return Ok(Some(secure));
                }
                let result = self.over(&mut *secure, request);
                secure.conn.send_close_notify();
                let _ = secure.flush();
                stream = secure.sock;
                result
            }
        };
        let _ = stream.shutdown(Shutdown::Both);
        result.map(|()| None)
    }

    /// Complete the TLS handshake, honouring cancellation and timeouts.
    /// End of stream during the handshake is a TLS failure, and so is a
    /// reset: Windows resets a connection its peer closed with our
    /// ClientHello unread, where Unix reports end of stream.
    fn handshake(
        &self,
        stream: &mut rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    ) -> Result<(), TransportError> {
        let mut last_progress = Instant::now();
        while stream.conn.is_handshaking() {
            match stream.conn.complete_io(&mut stream.sock) {
                Ok((0, 0)) => return Err(TransportError::Tls),
                Ok(_) => last_progress = Instant::now(),
                Err(error) if waits(&error) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    return Err(TransportError::Tls);
                }
                Err(error) => return Err(io_error(error)),
            }
            self.check_idle(last_progress)?;
        }
        Ok(())
    }

    fn over(
        &self,
        stream: &mut (impl Read + Write),
        request: &Request,
    ) -> Result<(), TransportError> {
        let io = io_error;
        self.check_stopped()?;
        self.write_all(stream, &request.serialize())?;

        let mut head_parser = HeadParser::new(&self.limits);
        let mut body: Option<BodyDecoder> = None;
        let mut content: Option<ContentDecoder> = None;
        let mut received_any = false;
        let mut buffer = vec![0; self.limits.read_chunk];
        let mut decoded = Vec::new();
        let mut last_progress = Instant::now();
        loop {
            let read = match stream.read(&mut buffer) {
                Ok(read) => read,
                Err(error) if waits(&error) => {
                    self.check_idle(last_progress)?;
                    continue;
                }
                // A TLS peer that closes without close_notify: treated as
                // end of stream, as browsers do; framing still detects
                // truncated length-delimited and chunked bodies.
                Err(error)
                    if self.tls.is_some() && error.kind() == io::ErrorKind::UnexpectedEof =>
                {
                    0
                }
                Err(error) => return Err(self.after_deadline(io(error))),
            };
            if read == 0 {
                return match &mut body {
                    Some(decoder) => {
                        decoder.finish()?;
                        self.finish_content(content.as_mut())
                    }
                    None if received_any => Err(ProtocolError::Truncated.into()),
                    None => Err(ProtocolError::Empty.into()),
                };
            }
            received_any = true;
            last_progress = Instant::now();
            let input = &buffer[..read];
            decoded.clear();
            match &mut body {
                Some(decoder) => decoder.feed(input, &mut decoded)?,
                None => {
                    if let Some((head, rest)) = head_parser.feed(input)? {
                        let body_framing = framing(&head, request.is_head())?;
                        if body_framing != crate::response::Framing::Empty {
                            content = ContentDecoder::for_response(
                                head.headers(),
                                self.limits.max_body_bytes,
                            );
                        }
                        let mut decoder = BodyDecoder::new(body_framing, &self.limits);
                        if let Some((pool, key)) = &self.alt {
                            pool.note_alt_svc(key, request.url(), head.headers());
                        }
                        self.emit(NetEvent::Response(head))?;
                        decoder.feed(&rest, &mut decoded)?;
                        body = Some(decoder);
                    }
                }
            }
            if let Some(content) = &mut content {
                let wire = std::mem::take(&mut decoded);
                content.feed(&wire, &mut decoded)?;
            }
            if !decoded.is_empty() {
                self.emit(NetEvent::Body(std::mem::take(&mut decoded)))?;
                // Waiting for the consumer is not idleness of the peer.
                last_progress = Instant::now();
            }
            self.check_stopped()?;
            if body.as_ref().is_some_and(BodyDecoder::is_done) {
                return self.finish_content(content.as_mut());
            }
        }
    }

    /// Flush the content decoder at the end of the body.
    fn finish_content(&self, content: Option<&mut ContentDecoder>) -> Result<(), TransportError> {
        let Some(content) = content else {
            return Ok(());
        };
        let mut rest = Vec::new();
        content.finish(&mut rest)?;
        for piece in rest.chunks(self.limits.read_chunk.max(1)) {
            self.emit(NetEvent::Body(piece.to_vec()))?;
        }
        Ok(())
    }

    fn write_all(&self, stream: &mut impl Write, bytes: &[u8]) -> Result<(), TransportError> {
        let mut written = 0;
        let mut last_progress = Instant::now();
        while written < bytes.len() {
            match stream.write(&bytes[written..]) {
                Ok(0) => return Err(TransportError::Io(io::ErrorKind::WriteZero)),
                Ok(count) => {
                    written += count;
                    last_progress = Instant::now();
                }
                Err(error) if waits(&error) => {}
                Err(error) => return Err(io_error(error)),
            }
            self.check_idle(last_progress)?;
        }
        loop {
            match stream.flush() {
                Ok(()) => return Ok(()),
                Err(error) if waits(&error) => self.check_idle(last_progress)?,
                Err(error) => return Err(io_error(error)),
            }
        }
    }

    fn emit(&self, event: NetEvent) -> Result<(), TransportError> {
        self.producer
            .push(event, self.limits.poll_interval, || {
                self.cancel.is_cancelled() || self.past_deadline()
            })
            .map_err(|wait| match wait {
                Wait::ConsumerGone => TransportError::Cancelled,
                Wait::Stopped => self
                    .check_stopped()
                    .err()
                    .unwrap_or(TransportError::Cancelled),
            })
    }

    /// A socket error once the total deadline has passed is that timeout:
    /// some platforms (Windows) can fail a read that overruns it with an
    /// uncategorized error instead of a timeout.
    fn after_deadline(&self, error: TransportError) -> TransportError {
        if self.past_deadline() {
            TransportError::Timeout(TimeoutKind::Total)
        } else {
            error
        }
    }

    fn past_deadline(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn check_stopped(&self) -> Result<(), TransportError> {
        if self.cancel.is_cancelled() || self.producer.consumer_gone() {
            Err(TransportError::Cancelled)
        } else if self.past_deadline() {
            Err(TransportError::Timeout(TimeoutKind::Total))
        } else {
            Ok(())
        }
    }

    fn check_idle(&self, last_progress: Instant) -> Result<(), TransportError> {
        self.check_stopped()?;
        if last_progress.elapsed() >= self.limits.idle_timeout {
            return Err(TransportError::Timeout(TimeoutKind::Idle));
        }
        Ok(())
    }
}

/// Map a socket or TLS error.
pub(crate) fn io_error(error: io::Error) -> TransportError {
    match classify(&error) {
        Some(TlsFailure::Certificate(reason)) => TransportError::Certificate(reason),
        Some(TlsFailure::Handshake) => TransportError::Tls,
        None => TransportError::Io(error.kind()),
    }
}

/// A socket timeout or interruption: check limits and try again.
pub(crate) fn waits(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}
