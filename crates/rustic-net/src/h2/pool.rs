//! Pooled HTTP/2 connections and the thread that drives each one
//! (ADR 0098).
//!
//! The first `https` exchange to an origin connects and offers `h2` by
//! ALPN. When the server accepts, that exchange's thread becomes the
//! connection thread: it registers the connection in the [`Pool`] under
//! the [`PoolKey`] and serves every later exchange with the same key as
//! another stream. The key holds the origin, the address the policy
//! granted, the TLS configuration and the request's connection partition
//! (the top-level site), so connections are never shared across sites.
//!
//! The thread never blocks on one exchange: body events are queued per
//! stream and handed over with [`Producer::try_push`]. A stream's
//! receive window reopens only as its consumer takes bytes, so a slow
//! consumer stops its own stream (backpressure) without stopping others.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use rustic_base::CancellationToken;

use super::client::{ClientConnection, Event, StreamFailure};
use super::frame::ErrorCode;
use crate::coding::ContentDecoder;
use crate::pipe::Producer;
use crate::response::ProtocolError;
use crate::transport::{TimeoutKind, TransportError, io_error, waits};
use crate::{NetEvent, Request, TransportLimits};

/// Which exchanges may share one connection.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct PoolKey {
    pub(crate) origin: String,
    pub(crate) address: SocketAddr,
    pub(crate) tls: usize,
    pub(crate) partition: String,
}

impl PoolKey {
    pub(crate) fn new(request: &Request, address: SocketAddr, tls: usize) -> Self {
        Self {
            origin: request.url().origin().serialize(),
            address,
            tls,
            partition: request.connection_partition().to_owned(),
        }
    }
}

/// Where one exchange's events go.
pub(crate) struct Sink {
    pub(crate) producer: Producer,
    pub(crate) cancel: CancellationToken,
    pub(crate) deadline: Option<Instant>,
}

impl Sink {
    pub(crate) fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.producer.consumer_gone()
    }

    pub(crate) fn past_deadline(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

/// An exchange waiting for, or running on, a connection.
pub(crate) struct Job {
    pub(crate) request: Request,
    pub(crate) sink: Sink,
    /// Already retried once after the server refused it.
    pub(crate) retried: bool,
}

/// Starts a job on a new connection (the transport's thread spawner).
pub(crate) type Spawn = Arc<dyn Fn(Job) + Send + Sync>;

#[derive(Default)]
struct EntryState {
    jobs: VecDeque<Job>,
    closed: bool,
}

/// One registered connection's queue of jobs.
#[derive(Default)]
pub(crate) struct Entry {
    state: Mutex<EntryState>,
}

impl Entry {
    fn lock(&self) -> MutexGuard<'_, EntryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `job`, or hand it back (`Some`) when the connection closed.
    fn push(&self, job: Job) -> Option<Job> {
        let mut state = self.lock();
        if state.closed {
            return Some(job);
        }
        state.jobs.push_back(job);
        None
    }

    pub(crate) fn take(&self) -> VecDeque<Job> {
        std::mem::take(&mut self.lock().jobs)
    }

    /// Stop accepting jobs and return the ones not yet taken.
    pub(crate) fn close(&self) -> VecDeque<Job> {
        let mut state = self.lock();
        state.closed = true;
        std::mem::take(&mut state.jobs)
    }
}

/// The live HTTP/2 and HTTP/3 connections of one transport (or one
/// network process), and the HTTP/3 alternatives it learned.
#[derive(Default)]
pub struct Pool {
    entries: Mutex<HashMap<PoolKey, Arc<Entry>>>,
    pub(crate) alternatives: crate::h3::alt_svc::AltSvcCache,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pool")
            .field("connections", &self.lock().len())
            .finish()
    }
}

impl Pool {
    /// Export an `Alt-Svc` persistence snapshot for profile storage (TD-262).
    pub fn encode_alt_svc_snapshot(&self, now_instant: Instant, now_unix_secs: u64) -> Vec<u8> {
        self.alternatives
            .encode_snapshot(now_instant, now_unix_secs)
    }

    /// Restore an `Alt-Svc` persistence snapshot loaded from profile storage (TD-262).
    pub fn decode_alt_svc_snapshot(
        &self,
        data: &[u8],
        now_instant: Instant,
        now_unix_secs: u64,
    ) -> Result<usize, String> {
        self.alternatives
            .decode_snapshot(data, now_instant, now_unix_secs)
            .map_err(|error| format!("{error:?}"))
    }

    /// Record a response's `Alt-Svc` fields for the origin and partition
    /// of `key` (an `https` exchange).
    pub(crate) fn note_alt_svc(
        &self,
        key: &PoolKey,
        url: &rustic_url::Url,
        headers: &crate::Headers,
    ) {
        let Some(host) = url.host() else {
            return;
        };
        if let Some(advertised) = crate::h3::alt_svc::parse(headers, &host.serialize()) {
            self.alternatives.note(
                &(key.origin.clone(), key.partition.clone()),
                advertised,
                Instant::now(),
            );
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<PoolKey, Arc<Entry>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `job` on a live connection for `key`, or hand it back
    /// (`Some`).
    pub(crate) fn submit(&self, key: &PoolKey, job: Job) -> Option<Job> {
        let entry = self.lock().get(key).cloned();
        match entry {
            Some(entry) => entry.push(job),
            None => Some(job),
        }
    }

    /// The number of registered connections.
    pub fn connections(&self) -> usize {
        self.lock().len()
    }

    pub(crate) fn register(&self, key: PoolKey, entry: Arc<Entry>) {
        self.lock().insert(key, entry);
    }

    pub(crate) fn remove(&self, key: &PoolKey, entry: &Arc<Entry>) {
        let mut entries = self.lock();
        if entries
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, entry))
        {
            entries.remove(key);
        }
    }
}

/// What the connection thread needs besides the socket.
pub(crate) struct Context {
    pub(crate) limits: TransportLimits,
    pub(crate) pool: Arc<Pool>,
    pub(crate) key: PoolKey,
    pub(crate) spawn: Spawn,
}

/// One stream's delivery state.
struct Active {
    job: Job,
    /// Events not yet accepted by the consumer, with the wire bytes each
    /// one stands for (released to flow control once delivered).
    pending: VecDeque<(NetEvent, usize)>,
    content: Option<ContentDecoder>,
    received: u64,
    head: bool,
    /// The final event is queued.
    done: bool,
    last_progress: Instant,
}

impl Active {
    fn fail(&mut self, error: TransportError) {
        self.pending.push_back((NetEvent::Failed(error), 0));
        self.done = true;
    }
}

type Socket = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// Serve `first` and every job the pool hands this connection until the
/// connection ends, then requeue what it never started.
pub(crate) fn drive(mut socket: Box<Socket>, first: Job, context: Context) {
    let entry = Arc::new(Entry::default());
    context
        .pool
        .register(context.key.clone(), Arc::clone(&entry));
    let mut driver = Driver {
        connection: ClientConnection::new(&context.limits),
        streams: HashMap::new(),
        waiting: VecDeque::from([first]),
        context,
        idle_since: Instant::now(),
    };
    let ending = driver.run(&mut socket, &entry);
    // Nothing new reaches this connection after `close`.
    let mut leftovers = entry.close();
    driver.context.pool.remove(&driver.context.key, &entry);
    leftovers.extend(driver.waiting.drain(..));
    for (_, mut active) in driver.streams.drain() {
        if !active.done {
            active.fail(ending.unwrap_or(TransportError::Protocol(ProtocolError::Truncated)));
        }
        deliver_all(active);
    }
    let _ = socket.flush();
    socket.conn.send_close_notify();
    let _ = socket.flush();
    let _ = socket.sock.shutdown(Shutdown::Both);
    for job in leftovers {
        (driver.context.spawn)(job);
    }
}

/// Push the remaining events of a stream whose connection ended. Control
/// events always fit; body events wait for the consumer like HTTP/1.1.
fn deliver_all(active: Active) {
    let Active { job, pending, .. } = active;
    deliver_events(&job, pending.into_iter().map(|(event, _)| event));
}

/// Push `events` to `job` in order, waiting for the consumer like HTTP/1.1.
pub(crate) fn deliver_events(job: &Job, events: impl IntoIterator<Item = NetEvent>) {
    let tick = std::time::Duration::from_millis(5);
    for event in events {
        if job
            .sink
            .producer
            .push(event, tick, || job.sink.stopped())
            .is_err()
        {
            return;
        }
    }
}

struct Driver {
    connection: ClientConnection,
    streams: HashMap<u32, Active>,
    waiting: VecDeque<Job>,
    context: Context,
    idle_since: Instant,
}

impl Driver {
    /// The connection loop. Returns the error that ended the connection,
    /// or `None` for a graceful end.
    fn run(&mut self, socket: &mut Socket, entry: &Entry) -> Option<TransportError> {
        let limits = self.context.limits.clone();
        let mut buffer = vec![0; limits.read_chunk];
        loop {
            self.waiting.extend(entry.take());
            self.open_waiting();
            self.maintain();
            if let Err(error) = self.write(socket) {
                return Some(error);
            }
            if self.connection.is_draining() {
                // GOAWAY received or sent: stop taking jobs at once.
                self.waiting.extend(entry.close());
                if self.streams.is_empty() {
                    return None;
                }
                for job in self.waiting.drain(..) {
                    (self.context.spawn)(job);
                }
            }
            if self.streams.is_empty() && self.waiting.is_empty() {
                if self.idle_since.elapsed() >= limits.idle_timeout {
                    self.connection.close();
                    let _ = self.write(socket);
                    return None;
                }
            } else {
                self.idle_since = Instant::now();
            }
            let read = match socket.read(&mut buffer) {
                Ok(0) => return Some(TransportError::Protocol(ProtocolError::Truncated)),
                Ok(read) => read,
                Err(error) if waits(&error) => continue,
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    return Some(TransportError::Protocol(ProtocolError::Truncated));
                }
                Err(error) => return Some(io_error(error)),
            };
            match self.connection.receive(&buffer[..read]) {
                Ok(events) => {
                    for event in events {
                        self.event(event);
                    }
                }
                Err(_) => {
                    let _ = self.write(socket);
                    return Some(TransportError::Protocol(ProtocolError::Http2));
                }
            }
        }
    }

    fn open_waiting(&mut self) {
        while self.connection.can_open() {
            let Some(job) = self.waiting.pop_front() else {
                break;
            };
            if job.sink.stopped() {
                let _ = job
                    .sink
                    .producer
                    .try_push(NetEvent::Failed(TransportError::Cancelled));
                continue;
            }
            let id = self.connection.open(&job.request);
            self.streams.insert(
                id,
                Active {
                    job,
                    pending: VecDeque::new(),
                    content: None,
                    received: 0,
                    head: false,
                    done: false,
                    last_progress: Instant::now(),
                },
            );
        }
    }

    /// Deliver queued events, and stop streams that were cancelled or ran
    /// out of time.
    fn maintain(&mut self) {
        let idle = self.context.limits.idle_timeout;
        let mut finished = Vec::new();
        for (&id, active) in &mut self.streams {
            if !active.done {
                let stopped = if active.job.sink.stopped() {
                    Some(TransportError::Cancelled)
                } else if active.job.sink.past_deadline() {
                    Some(TransportError::Timeout(TimeoutKind::Total))
                } else if active.pending.is_empty() && active.last_progress.elapsed() >= idle {
                    Some(TransportError::Timeout(TimeoutKind::Idle))
                } else {
                    None
                };
                if let Some(error) = stopped {
                    self.connection.reset(id, ErrorCode::Cancel);
                    active.pending.clear();
                    active.fail(error);
                }
            }
            while let Some((event, wire)) = active.pending.pop_front() {
                match active.job.sink.producer.try_push(event) {
                    Ok(()) => {
                        active.last_progress = Instant::now();
                        self.connection.release(id, wire);
                    }
                    Err(Some(event)) => {
                        active.pending.push_front((event, wire));
                        break;
                    }
                    Err(None) => {
                        active.pending.clear();
                        if !active.done {
                            self.connection.reset(id, ErrorCode::Cancel);
                            active.done = true;
                        }
                    }
                }
            }
            if active.done && active.pending.is_empty() {
                finished.push(id);
            }
        }
        for id in finished {
            self.streams.remove(&id);
        }
    }

    fn event(&mut self, event: Event) {
        let max_body = self.context.limits.max_body_bytes;
        match event {
            Event::Head(id, head) => {
                let Some(active) = self.streams.get_mut(&id) else {
                    return;
                };
                active.head = true;
                active.last_progress = Instant::now();
                active.content = ContentDecoder::for_response(head.headers(), max_body);
                self.context.pool.note_alt_svc(
                    &self.context.key,
                    active.job.request.url(),
                    head.headers(),
                );
                active.pending.push_back((NetEvent::Response(head), 0));
            }
            Event::Data(id, bytes) => {
                let Some(active) = self.streams.get_mut(&id) else {
                    return;
                };
                active.last_progress = Instant::now();
                active.received += bytes.len() as u64;
                let wire = bytes.len();
                let decoded = match &mut active.content {
                    Some(content) => {
                        let mut output = Vec::new();
                        content.feed(&bytes, &mut output).map(|()| output)
                    }
                    None if active.received > max_body => Err(ProtocolError::BodyTooLarge),
                    None => Ok(bytes),
                };
                match decoded {
                    Ok(decoded) if decoded.is_empty() => self.connection.release(id, wire),
                    Ok(decoded) => active.pending.push_back((NetEvent::Body(decoded), wire)),
                    Err(error) => {
                        self.connection.reset(id, ErrorCode::Cancel);
                        active.fail(TransportError::Protocol(error));
                    }
                }
            }
            Event::End(id) => {
                let Some(active) = self.streams.get_mut(&id) else {
                    return;
                };
                if let Some(content) = &mut active.content {
                    let mut rest = Vec::new();
                    if let Err(error) = content.finish(&mut rest) {
                        active.fail(TransportError::Protocol(error));
                        return;
                    }
                    let piece = self.context.limits.read_chunk.max(1);
                    for chunk in rest.chunks(piece) {
                        active
                            .pending
                            .push_back((NetEvent::Body(chunk.to_vec()), 0));
                    }
                }
                active.pending.push_back((NetEvent::Finished, 0));
                active.done = true;
            }
            Event::Failed(id, failure) => {
                let Some(mut active) = self.streams.remove(&id) else {
                    return;
                };
                if failure == StreamFailure::Refused && !active.head && !active.job.retried {
                    active.job.retried = true;
                    (self.context.spawn)(active.job);
                    return;
                }
                active.fail(TransportError::Protocol(match failure {
                    StreamFailure::Malformed(error) => error,
                    StreamFailure::Refused | StreamFailure::Reset => ProtocolError::StreamReset,
                }));
                self.streams.insert(id, active);
            }
        }
    }

    /// Write the connection's output, giving up after the idle timeout.
    fn write(&mut self, socket: &mut Socket) -> Result<(), TransportError> {
        let bytes = self.connection.take_output();
        let mut written = 0;
        let mut last_progress = Instant::now();
        while written < bytes.len() {
            match socket.write(&bytes[written..]) {
                Ok(0) => return Err(TransportError::Io(io::ErrorKind::WriteZero)),
                Ok(count) => {
                    written += count;
                    last_progress = Instant::now();
                }
                Err(error) if waits(&error) => {}
                Err(error) => return Err(io_error(error)),
            }
            if last_progress.elapsed() >= self.context.limits.idle_timeout {
                return Err(TransportError::Timeout(TimeoutKind::Idle));
            }
        }
        loop {
            match socket.flush() {
                Ok(()) => return Ok(()),
                Err(error) if waits(&error) => {
                    if last_progress.elapsed() >= self.context.limits.idle_timeout {
                        return Err(TransportError::Timeout(TimeoutKind::Idle));
                    }
                }
                Err(error) => return Err(io_error(error)),
            }
        }
    }
}
