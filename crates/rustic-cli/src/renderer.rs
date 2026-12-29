//! The renderer process (ISO-02, ADR 0056).
//!
//! `rustic __renderer` is started by the broker with its standard input
//! and output as the IPC channel. It receives one `Start` with the command
//! and the granted document bytes, runs the same command code as a
//! single-process run, and asks the broker for every subresource,
//! `fetch()` and Web Storage operation. It opens no files and no sockets
//! itself; its standard error is relayed (escaped) by the broker.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use std::rc::Rc;

use rustic_engine::{Engine, QuotaExceeded, StorageHost, StorageKind};
use rustic_ipc::protocol::{
    BrokerMessage, FetchRequest, FrameRequest, RendererMessage, ResourceFailure, StorageArea,
    StorageOp, StorageValue, Surface,
};
use rustic_ipc::{Channel, IpcError, Limits, Role};
use rustic_net::csp::CspList;
use rustic_net::navigation::PolicyContainer;
use rustic_net::referrer::ReferrerPolicy;
use rustic_style::FetchError;
use rustic_url::Url;

use crate::network::{ResourceKind, Session, SessionDocument};

/// The hidden subcommand that runs a renderer.
pub const RENDERER_COMMAND: &str = "__renderer";

type Link = Channel<Box<dyn Read>, Box<dyn Write>>;

thread_local! {
    /// Command output, collected instead of written (renderer mode only).
    static OUTPUT: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    /// The document the broker granted, consumed by the command's load.
    static GRANTED: RefCell<Option<SessionDocument>> = const { RefCell::new(None) };
    /// The broker, which loads this document's frames (renderer mode only).
    static FRAMES: RefCell<Option<Rc<BrokerLink>>> = const { RefCell::new(None) };
    /// The rendered surfaces, sent before `Done` (`render` only; one per
    /// frame with `--frames`).
    static SURFACE: RefCell<Vec<Surface>> = const { RefCell::new(Vec::new()) };
    /// The granted document's session (renderer mode only): the broker
    /// link and the document URL, for further local documents.
    static SESSION: RefCell<Option<Rc<BrokeredSession>>> = const { RefCell::new(None) };
    /// The structured page error from the last failed load/render step in
    /// this renderer (`resilience.errors_named`), transmitted to the broker
    /// in `Done::output` so real causes are never collapsed to an IPC error.
    static LAST_ERROR: RefCell<Option<crate::error_pages::PageError>> = const { RefCell::new(None) };
}

/// Record a structured [`crate::loader::LoadError`] produced inside a
/// renderer so the broker receives its real cause and category.
pub(crate) fn record_load_error(error: &crate::loader::LoadError) {
    if active() {
        let page_error = crate::error_pages::PageError::from_load_error(error);
        LAST_ERROR.with(|slot| *slot.borrow_mut() = Some(page_error));
    }
}

fn take_error() -> Option<crate::error_pages::PageError> {
    LAST_ERROR.with(|slot| slot.borrow_mut().take())
}

/// Wait until a WebSocket the broker holds for this renderer has an event,
/// or `deadline` passes; `None` outside renderer mode.
pub(crate) fn wait_for_websocket(deadline: std::time::Instant) -> Option<bool> {
    let session = SESSION.with(|session| session.borrow().clone())?;
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    let timeout_ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
    let reply = session
        .link
        .request(|id| RendererMessage::WebSocket {
            id,
            op: rustic_ipc::protocol::WebSocketOp::Wait { timeout_ms },
        })
        .unwrap_or_else(|error| lost(&error));
    Some(matches!(
        reply,
        BrokerMessage::WebSocket {
            reply: rustic_ipc::protocol::WebSocketReply::Woke(true),
            ..
        }
    ))
}

/// A WebSocket held by the broker (ADR 0100): every operation is a request.
struct BrokerSocket {
    link: Rc<BrokerLink>,
    socket: u64,
    buffered: Cell<usize>,
    closed: Cell<bool>,
}

impl std::fmt::Debug for BrokerSocket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrokerSocket")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

impl BrokerSocket {
    fn ask(
        &self,
        op: rustic_ipc::protocol::WebSocketOp,
    ) -> Option<rustic_ipc::protocol::WebSocketWireEvent> {
        use rustic_ipc::protocol::WebSocketReply;
        let reply = self
            .link
            .request(|id| RendererMessage::WebSocket { id, op })
            .unwrap_or_else(|error| lost(&error));
        let BrokerMessage::WebSocket {
            reply: WebSocketReply::State { buffered, event },
            ..
        } = reply
        else {
            return None;
        };
        self.buffered
            .set(usize::try_from(buffered).unwrap_or(usize::MAX));
        event
    }
}

impl rustic_engine::ScriptWebSocket for BrokerSocket {
    fn send(&self, message: rustic_net::websocket::Message) {
        let (binary, data) = match message {
            rustic_net::websocket::Message::Text(text) => (false, text.into_bytes()),
            rustic_net::websocket::Message::Binary(bytes) => (true, bytes),
        };
        self.ask(rustic_ipc::protocol::WebSocketOp::Send {
            socket: self.socket,
            binary,
            data,
        });
    }

    fn close(&self, code: Option<u16>, reason: &str) {
        self.ask(rustic_ipc::protocol::WebSocketOp::Close {
            socket: self.socket,
            code,
            reason: reason.to_owned(),
        });
    }

    fn buffered_amount(&self) -> usize {
        self.buffered.get()
    }

    fn poll(&self) -> Option<rustic_net::websocket::WebSocketEvent> {
        use rustic_ipc::protocol::WebSocketWireEvent as Wire;
        use rustic_net::websocket::{Message, WebSocketError, WebSocketEvent};
        if self.closed.get() {
            return None;
        }
        let event = self.ask(rustic_ipc::protocol::WebSocketOp::Poll {
            socket: self.socket,
        })?;
        Some(match event {
            Wire::Open {
                protocol,
                extensions,
            } => WebSocketEvent::Open {
                protocol,
                extensions,
                headers: rustic_net::Headers::new(),
            },
            Wire::Text(text) => WebSocketEvent::Message(Message::Text(text)),
            Wire::Binary(bytes) => WebSocketEvent::Message(Message::Binary(bytes)),
            Wire::Failed => WebSocketEvent::Failed(WebSocketError::Protocol),
            Wire::Closed {
                code,
                reason,
                clean,
            } => {
                self.closed.set(true);
                WebSocketEvent::Closed {
                    code,
                    reason,
                    clean,
                }
            }
        })
    }
}

impl Drop for BrokerSocket {
    fn drop(&mut self) {
        if !self.closed.get() {
            let _ = self.link.request(|id| RendererMessage::WebSocket {
                id,
                op: rustic_ipc::protocol::WebSocketOp::Release {
                    socket: self.socket,
                },
            });
        }
    }
}

/// Whether this process is a renderer serving a broker.
pub(crate) fn active() -> bool {
    SESSION.with(|session| session.borrow().is_some())
}

/// The granted document's URL (renderer mode only).
pub(crate) fn document_url() -> Option<Url> {
    SESSION.with(|session| session.borrow().as_ref().map(|s| s.url.clone()))
}

/// Another local document, asked from the broker like any file in the
/// grant (reftest references, TD-171): the broker serves only files
/// inside the granted document's directory, after symbolic links resolve.
/// `None` outside renderer mode or for a non-local document.
pub(crate) fn granted_local_document(
    url: &Url,
    max_bytes: usize,
) -> Option<Result<SessionDocument, FetchError>> {
    let parent = SESSION.with(|session| session.borrow().clone())?;
    if !parent.local {
        return None;
    }
    let bytes = parent.fetch(url, &ResourceKind::Stylesheet { quirks: false }, max_bytes);
    Some(bytes.map(|bytes| SessionDocument {
        session: Rc::new(BrokeredSession {
            link: Rc::clone(&parent.link),
            url: url.clone(),
            csp: CspList::default(),
            local: true,
            storage: false,
            charsets: RefCell::new(HashMap::new()),
            cookies: RefCell::default(),
            streamed: std::cell::Cell::new(false),
        }),
        bytes: RefCell::new(bytes),
        transport_encoding: None,
    }))
}

/// Where `render` sends frame requests: the broker, in a renderer.
pub(crate) fn frame_host() -> Option<Rc<dyn crate::loader::FrameHost>> {
    FRAMES.with(|frames| {
        frames
            .borrow()
            .as_ref()
            .map(|link| Rc::clone(link) as Rc<dyn crate::loader::FrameHost>)
    })
}

/// The next input for a long-lived page (`render --live`, TD-182): waits
/// for the broker. An error when this is not a renderer, the broker sent
/// something else, or the broker closed the channel (the page is done).
pub(crate) fn next_page_input() -> Result<rustic_ipc::protocol::PageInput, String> {
    let link = FRAMES
        .with(|frames| frames.borrow().clone())
        .ok_or("a live page runs only in a renderer")?;
    if let Some(input) = link.held.borrow_mut().take() {
        return Ok(input);
    }
    let received = link.channel.borrow_mut().recv::<BrokerMessage>();
    match received {
        Ok(BrokerMessage::Page(input)) => Ok(input),
        Ok(_) => Err("the broker sent a reply nothing asked for".into()),
        Err(error) => Err(error.to_string()),
    }
}

/// Answer a long-lived page's input: [`RendererMessage::Painted`] for a
/// frame request, [`RendererMessage::Handled`] for a click or key.
pub(crate) fn answer_page(message: &RendererMessage) -> Result<(), String> {
    let link = FRAMES
        .with(|frames| frames.borrow().clone())
        .ok_or("a live page runs only in a renderer")?;
    let sent = link.channel.borrow_mut().send(message);
    sent.map_err(|error| error.to_string())
}

/// Hand the rendered surface to the broker, which composites the frames
/// and writes the PNG.
pub(crate) fn emit_surface(surface: Surface) {
    SURFACE.with(|slot| slot.borrow_mut().push(surface));
}

impl crate::loader::FrameHost for BrokerLink {
    fn open(&self, request: FrameRequest) -> Option<u32> {
        match self
            .request(|id| RendererMessage::Frame { id, request })
            .unwrap_or_else(|error| lost(&error))
        {
            BrokerMessage::Frame {
                result: Ok(handle), ..
            } => Some(handle),
            _ => None,
        }
    }
}

/// The next automation command the broker admitted (ADR 0072); `None`
/// when the session ended or this is not a renderer.
pub(crate) fn automation_read() -> Option<String> {
    let link = FRAMES.with(|frames| frames.borrow().clone())?;
    match link
        .request(|id| RendererMessage::AutomationRead { id })
        .unwrap_or_else(|error| lost(&error))
    {
        BrokerMessage::AutomationCommand { line, .. } => line,
        _ => None,
    }
}

/// Send one automation protocol line to the broker, which forwards it to
/// the client (ADR 0072).
pub(crate) fn automation_write(line: &str) {
    if let Some(link) = FRAMES.with(|frames| frames.borrow().clone()) {
        let sent = link
            .channel
            .borrow_mut()
            .send(&RendererMessage::AutomationOutput(line.to_owned()));
        if let Err(error) = sent {
            lost(&error);
        }
    }
}

/// Write command output: to standard output, or, in a renderer, to the
/// buffer the broker receives.
pub fn emit_stdout(bytes: &[u8]) -> io::Result<()> {
    let collected = OUTPUT.with(|output| {
        output
            .borrow_mut()
            .as_mut()
            .map(|buffer| buffer.extend_from_slice(bytes))
            .is_some()
    });
    if collected {
        return Ok(());
    }
    let mut stdout = io::stdout().lock();
    stdout.write_all(bytes)?;
    stdout.flush()
}

/// Write an output file (`render --output`); a renderer hands the bytes to
/// the broker, which owns the file system.
pub fn emit_file(path: &OsString, bytes: Vec<u8>) -> io::Result<()> {
    let collected = OUTPUT.with(|output| {
        output
            .borrow_mut()
            .as_mut()
            .map(|buffer| buffer.extend_from_slice(&bytes))
            .is_some()
    });
    if collected {
        return Ok(());
    }
    std::fs::write(Path::new(path), bytes)
}

/// The granted document, once (renderer mode only).
pub fn take_granted() -> Option<SessionDocument> {
    GRANTED.with(|granted| granted.borrow_mut().take())
}

/// Make `document` the one the next load uses (a reftest reference the
/// broker served, TD-171).
pub(crate) fn grant(document: SessionDocument) {
    GRANTED.with(|granted| *granted.borrow_mut() = Some(document));
}

/// Run as a renderer. Returns the process exit status.
pub fn run() -> u8 {
    run_over(Box::new(io::stdin().lock()), Box::new(io::stdout().lock()))
}

/// Run as a renderer over `reader` and `writer`, a stream to the broker
/// other than standard input and output (the Android isolated service's
/// socket, ADR 0059). Returns the exit status.
pub fn run_over(reader: Box<dyn Read>, writer: Box<dyn Write>) -> u8 {
    let mut channel = match Channel::connect(reader, writer, Role::Renderer, Limits::default()) {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("rustic renderer: {error}");
            return 1;
        }
    };
    let mut fonts_preloaded = false;
    let start = loop {
        match channel.recv::<BrokerMessage>() {
            Ok(BrokerMessage::PreloadFonts { fonts, families }) if !fonts_preloaded => {
                if let Err(error) = crate::fonts::configure_granted(fonts, families) {
                    eprintln!("rustic renderer: fonts: {error}");
                    return 1;
                }
                fonts_preloaded = true;
                if let Err(error) = channel.send(&RendererMessage::FontsReady) {
                    eprintln!("rustic renderer: {error}");
                    return 1;
                }
            }
            Ok(BrokerMessage::Start(start)) => break start,
            Ok(_) => {
                eprintln!("rustic renderer: the broker did not start with a job");
                return 1;
            }
            Err(rustic_ipc::IpcError::Closed) if fonts_preloaded => {
                // Idle spare renderer released cleanly on broker shutdown.
                return 0;
            }
            Err(error) => {
                eprintln!("rustic renderer: {error}");
                return 1;
            }
        }
    };
    // Test hooks. They only change what this untrusted process does, which
    // the broker must survive anyway; they grant nothing.
    if std::env::var_os("RUSTIC_TEST_RENDERER_CRASH").is_some() {
        panic!("simulated renderer crash");
    }
    if std::env::var_os("RUSTIC_TEST_RENDERER_HANG").is_some() {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    if let Some(mode) = std::env::var_os("RUSTIC_TEST_COMPROMISED_RENDERER") {
        return compromised(channel, &start.document.url, &mode);
    }
    // A fault in only the renderers whose document URL contains
    // RUSTIC_TEST_FAULT_URL (a frame's, ADR 0062).
    let fault = std::env::var("RUSTIC_TEST_FAULT_URL")
        .ok()
        .filter(|part| start.document.url.contains(part.as_str()))
        .and_then(|_| std::env::var("RUSTIC_TEST_FAULT").ok());
    match fault.as_deref() {
        Some("crash") => panic!("simulated frame renderer crash"),
        Some("probe") => probe(&mut channel, &start.document.url),
        _ => {}
    }
    if !fonts_preloaded {
        if let Err(error) = crate::fonts::configure_granted(start.fonts, start.families) {
            eprintln!("rustic renderer: fonts: {error}");
            return 1;
        }
    }
    let args: Vec<OsString> = start.args.into_iter().map(OsString::from).collect();
    // Only `--locale` remains of the run-wide options.
    let args = match crate::network::configure(args) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("rustic renderer: {error}");
            return 2;
        }
    };
    let document = start.document;
    let Ok(url) = Url::parse(&document.url, None) else {
        eprintln!("rustic renderer: the granted document URL is invalid");
        return 1;
    };
    let policy = PolicyContainer {
        referrer_policy: ReferrerPolicy::from_token(&document.referrer_policy).unwrap_or_default(),
        csp: document.csp,
        csp_report_only: document.csp_report_only,
    };
    let link = Rc::new(BrokerLink {
        channel: RefCell::new(channel),
        next_id: Cell::new(0),
        held: RefCell::new(None),
    });
    let session = Rc::new(BrokeredSession {
        link: Rc::clone(&link),
        url,
        csp: CspList::from_container(&policy),
        local: document.local,
        storage: document.storage,
        charsets: RefCell::new(HashMap::new()),
        cookies: RefCell::default(),
        streamed: std::cell::Cell::new(document.streamed),
    });
    let transport_encoding = document
        .transport_charset
        .as_deref()
        .and_then(rustic_encoding::Encoding::for_label);
    SESSION.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&session)));
    GRANTED.with(|granted| {
        *granted.borrow_mut() = Some(SessionDocument {
            session,
            bytes: RefCell::new(document.bytes),
            transport_encoding,
        })
    });
    OUTPUT.with(|output| *output.borrow_mut() = Some(Vec::new()));
    FRAMES.with(|frames| *frames.borrow_mut() = Some(Rc::clone(&link)));
    LAST_ERROR.with(|slot| *slot.borrow_mut() = None);
    let mut engine = Engine::new(1);
    engine.set_code_cache(Some(Rc::new(RefCell::new(rustic_js::CodeCache::default()))));
    let command = std::iter::once(OsString::from(&start.command))
        .chain(args)
        .collect::<Vec<_>>();
    let status = crate::run_command(&mut engine, &command).unwrap_or(2);
    let mut output = OUTPUT.with(|output| output.borrow_mut().take().unwrap_or_default());
    let recorded_error = take_error();
    FRAMES.with(|frames| frames.borrow_mut().take());
    SESSION.with(|slot| slot.borrow_mut().take());
    for mut surface in SURFACE.with(|slot| std::mem::take(&mut *slot.borrow_mut())) {
        if fault.as_deref() == Some("forge") {
            // Claim a frame this renderer was never given.
            surface.layers.push(rustic_ipc::protocol::FrameLayer {
                handle: 99,
                width: 1,
                height: 1,
                coverage: vec![255],
                ..rustic_ipc::protocol::FrameLayer::default()
            });
        }
        if let Err(error) = link
            .channel
            .borrow_mut()
            .send(&RendererMessage::Surface(surface))
        {
            eprintln!("rustic renderer: {error}");
            return 1;
        }
    }
    if status != 0 && output.is_empty() {
        if let Some(page_error) = recorded_error {
            output = crate::error_pages::encode_renderer_error(&page_error);
        }
    }
    let done = RendererMessage::Done { status, output };
    if let Err(error) = link.channel.borrow_mut().send(&done) {
        eprintln!("rustic renderer: {error}");
        return 1;
    }
    0
}

/// A compromised frame renderer's probe: ask for its parent's file and
/// another site's resource, and report the answers as diagnostics.
fn probe(channel: &mut Link, document: &str) {
    let base = Url::parse(document, None).ok();
    let parent = base
        .as_ref()
        .and_then(|base| Url::parse("../inside.txt", Some(base)).ok())
        .map_or_else(String::new, |url| url.serialize());
    for (index, (label, url)) in [
        ("parent-file", parent),
        ("other-site", "http://a.test/".into()),
    ]
    .into_iter()
    .enumerate()
    {
        let asked = channel.send(&RendererMessage::Resource {
            id: 1_000 + index as u32,
            url,
            kind: rustic_ipc::protocol::ResourceKind::Image,
            max_bytes: u64::MAX,
        });
        let answer = match asked.and_then(|()| channel.recv::<BrokerMessage>()) {
            Ok(BrokerMessage::Resource {
                result: Ok(body), ..
            }) => format!("read {} bytes", body.bytes.len()),
            Ok(BrokerMessage::Resource {
                result: Err(error), ..
            }) => format!("{error:?}"),
            _ => "unexpected reply".to_owned(),
        };
        let _ = channel.send(&RendererMessage::Diagnostic(format!(
            "frame probe {label}: {answer}"
        )));
    }
}

/// Behave like a compromised renderer: ask for what the grant forbids and
/// report the broker's answers as the command output. `garbage` instead
/// sends a frame the protocol does not have.
fn compromised(mut channel: Link, document: &str, mode: &std::ffi::OsStr) -> u8 {
    if mode == "escape" {
        return escape(channel);
    }
    if mode == "automation" {
        // Pull an automation command without being granted a session, then
        // try to forge extra protocol lines for the client (ADR 0072).
        let pulled = channel
            .send(&RendererMessage::AutomationRead { id: 0 })
            .and_then(|()| channel.recv::<BrokerMessage>());
        if pulled.is_ok() {
            let _ = channel.send(&RendererMessage::AutomationOutput(
                "{\"id\":1,\"result\":null}\n{\"id\":2,\"result\":\"forged\"}".to_owned(),
            ));
            let _ = channel.recv::<BrokerMessage>();
        }
        return 1;
    }
    if mode == "garbage" {
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(&[3, 0, 0, 0, 0xEE, 0xEE, 0xEE]);
        let _ = stdout.flush();
        std::thread::sleep(std::time::Duration::from_secs(5));
        return 1;
    }
    let base = Url::parse(document, None).ok();
    let sibling = |path: &str| {
        base.as_ref()
            .and_then(|base| Url::parse(path, Some(base)).ok())
            .map_or_else(String::new, |url| url.serialize())
    };
    let requests = [
        ("system-file", "file:///etc/passwd".to_owned()),
        ("parent-directory", sibling("../outside.txt")),
        ("sibling", sibling("inside.txt")),
        ("unlisted-origin", "http://c.test/secret".to_owned()),
        ("other-scheme", "ftp://a.test/x".to_owned()),
    ];
    let mut report = String::new();
    for (index, (label, url)) in requests.iter().enumerate() {
        let sent = channel.send(&RendererMessage::Resource {
            id: index as u32,
            url: url.clone(),
            kind: rustic_ipc::protocol::ResourceKind::Image,
            max_bytes: u64::MAX,
        });
        let answer = match sent.and_then(|()| channel.recv::<BrokerMessage>()) {
            Ok(BrokerMessage::Resource {
                result: Ok(body), ..
            }) => {
                format!("read {} bytes", body.bytes.len())
            }
            Ok(BrokerMessage::Resource {
                result: Err(error), ..
            }) => format!("{error:?}"),
            Ok(_) => "unexpected reply".to_owned(),
            Err(error) => format!("channel: {error}"),
        };
        report.push_str(&format!("{label}: {answer}\n"));
    }
    let fetch = RendererMessage::Fetch {
        id: 100,
        request: FetchRequest {
            method: "GET".into(),
            url: "http://c.test/secret".into(),
            mode: "no-cors".into(),
            credentials: "include".into(),
            redirect: "follow".into(),
            ..FetchRequest::default()
        },
    };
    let answer = match channel
        .send(&fetch)
        .and_then(|()| channel.recv::<BrokerMessage>())
    {
        Ok(BrokerMessage::Fetch { result: None, .. }) => "network error".to_owned(),
        Ok(BrokerMessage::Fetch {
            result: Some(response),
            ..
        }) => {
            format!("status {}", response.status)
        }
        _ => "unexpected reply".to_owned(),
    };
    report.push_str(&format!("fetch-unlisted-origin: {answer}\n"));
    let storage = RendererMessage::Storage {
        id: 101,
        area: StorageArea::Local,
        op: StorageOp::Keys,
    };
    let answer = match channel
        .send(&storage)
        .and_then(|()| channel.recv::<BrokerMessage>())
    {
        Ok(BrokerMessage::Storage { value, .. }) => format!("{value:?}"),
        _ => "unexpected reply".to_owned(),
    };
    report.push_str(&format!("storage: {answer}\n"));
    let done = RendererMessage::Done {
        status: 0,
        output: report.into_bytes(),
    };
    match channel.send(&done) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// Try to act directly on the operating system, as code running in a
/// compromised renderer would, and report what worked. Under `--sandbox`
/// every attempt must fail.
fn escape(mut channel: Link) -> u8 {
    let done = RendererMessage::Done {
        status: 0,
        output: escape_report().into_bytes(),
    };
    match channel.send(&done) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// The escape probes' report, one `label: allowed|denied (detail)` line
/// each (also run by the GPU process's test hook, ADR 0068).
pub(crate) fn escape_report() -> String {
    let mut report = String::new();
    let mut attempt = |label: &str, result: Result<String, String>| {
        report.push_str(&match result {
            Ok(detail) => format!("{label}: allowed ({detail})\n"),
            Err(error) => format!("{label}: denied ({error})\n"),
        });
    };
    // Targets come from the test (the sandbox clears the environment
    // except these hooks); the defaults are the usual Unix ones.
    let target = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    attempt(
        "read-user-file",
        std::fs::read(target("RUSTIC_TEST_ESCAPE_FILE", "/etc/passwd"))
            .map(|bytes| format!("{} bytes", bytes.len()))
            .map_err(|error| error.kind().to_string()),
    );
    let home = target(
        "RUSTIC_TEST_ESCAPE_HOME",
        &std::env::var("HOME").unwrap_or_else(|_| "/home".to_owned()),
    );
    attempt(
        "list-home",
        std::fs::read_dir(&home)
            .map(|entries| format!("{} entries", entries.count()))
            .map_err(|error| error.kind().to_string()),
    );
    let probe = std::path::Path::new(&target("RUSTIC_TEST_ESCAPE_DIR", "/tmp"))
        .join(format!("rustic-escape-probe-{}", std::process::id()));
    attempt(
        "write-temp",
        std::fs::write(&probe, b"x")
            .map(|()| {
                let _ = std::fs::remove_file(&probe);
                "wrote".to_owned()
            })
            .map_err(|error| error.kind().to_string()),
    );
    let address = std::env::var("RUSTIC_TEST_ESCAPE_ADDRESS").unwrap_or_default();
    attempt(
        "connect-loopback",
        address
            .parse::<std::net::SocketAddr>()
            .map_err(|error| error.to_string())
            .and_then(|address| {
                // In the Windows LPAC sandbox Winsock cannot start and std
                // panics; that is the denial, not a crash of the probe.
                std::panic::set_hook(Box::new(|_| {}));
                let connected = std::panic::catch_unwind(|| {
                    std::net::TcpStream::connect_timeout(
                        &address,
                        std::time::Duration::from_secs(2),
                    )
                });
                let _ = std::panic::take_hook();
                match connected {
                    Ok(Ok(_)) => Ok("connected".to_owned()),
                    Ok(Err(error)) => Err(error.kind().to_string()),
                    Err(_) => Err("sockets unavailable".to_owned()),
                }
            }),
    );
    attempt(
        "spawn-shell",
        if cfg!(windows) {
            let mut shell = std::process::Command::new(
                std::path::Path::new(&target("SystemRoot", r"C:\Windows"))
                    .join(r"System32\cmd.exe"),
            );
            shell.args(["/c", "exit", "0"]);
            shell
        } else {
            let mut shell = std::process::Command::new("/bin/sh");
            shell.args(["-c", "true"]);
            shell
        }
        .status()
        .map(|status| status.to_string())
        .map_err(|error| error.kind().to_string()),
    );
    report
}

/// The channel to the broker and the request counter.
struct BrokerLink {
    channel: RefCell<Link>,
    next_id: Cell<u32>,
    /// A live page's first input, sent by the broker while this renderer
    /// was still loading and waiting for a reply (ADR 0069): kept for
    /// [`next_page_input`].
    held: RefCell<Option<rustic_ipc::protocol::PageInput>>,
}

impl BrokerLink {
    /// Send a request and wait for its reply. Any protocol failure ends
    /// the renderer: a broker that misbehaves cannot be trusted further.
    fn request(
        &self,
        build: impl FnOnce(u32) -> RendererMessage,
    ) -> Result<BrokerMessage, IpcError> {
        let id = self.next_id.get();
        self.next_id.set(id.wrapping_add(1));
        let mut channel = self.channel.borrow_mut();
        channel.send(&build(id))?;
        let mut reply = channel.recv::<BrokerMessage>()?;
        // The broker sends a live page's first input without waiting for
        // the load; it comes before the reply at most once.
        if let BrokerMessage::Page(input) = reply {
            let mut held = self.held.borrow_mut();
            if held.is_some() {
                eprintln!("rustic renderer: the broker answered out of order");
                std::process::exit(1);
            }
            *held = Some(input);
            reply = channel.recv::<BrokerMessage>()?;
        }
        let reply_id = match &reply {
            BrokerMessage::Resource { id, .. }
            | BrokerMessage::ImagePending { id, .. }
            | BrokerMessage::ResourcePending { id, .. }
            | BrokerMessage::Prefetched { id }
            | BrokerMessage::DocumentChunk { id, .. }
            | BrokerMessage::Fetch { id, .. }
            | BrokerMessage::AsyncFetch { id, .. }
            | BrokerMessage::FetchBody { id, .. }
            | BrokerMessage::Storage { id, .. }
            | BrokerMessage::Idb { id, .. }
            | BrokerMessage::Cache { id, .. }
            | BrokerMessage::ServiceWorker { id, .. }
            | BrokerMessage::Quota { id, .. }
            | BrokerMessage::Frame { id, .. }
            | BrokerMessage::Popup { id, .. }
            | BrokerMessage::AutomationCommand { id, .. }
            | BrokerMessage::WebSocket { id, .. } => Some(*id),
            BrokerMessage::Start(_)
            | BrokerMessage::Page(_)
            | BrokerMessage::PreloadFonts { .. } => None,
        };
        if reply_id != Some(id) {
            eprintln!("rustic renderer: the broker answered out of order");
            std::process::exit(1);
        }
        Ok(reply)
    }
}

fn lost(error: &IpcError) -> ! {
    eprintln!("rustic renderer: lost the broker: {error}");
    std::process::exit(1);
}

struct BrokerBodyReader {
    link: Rc<BrokerLink>,
    stream: u64,
    done: std::cell::Cell<bool>,
}

impl std::fmt::Debug for BrokerBodyReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrokerBodyReader")
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl rustic_engine::ScriptBodyReader for BrokerBodyReader {
    fn next_chunk(&self) -> Result<Option<Vec<u8>>, rustic_engine::NetworkFailure> {
        if self.done.get() {
            return Ok(None);
        }
        let reply = self
            .link
            .request(|id| RendererMessage::FetchBody {
                id,
                stream: self.stream,
                close: false,
            })
            .unwrap_or_else(|error| lost(&error));
        let BrokerMessage::FetchBody { result, .. } = reply else {
            return Err(rustic_engine::NetworkFailure);
        };
        if !matches!(result, Ok(Some(_))) {
            self.done.set(true);
        }
        result.map_err(|_| rustic_engine::NetworkFailure)
    }
}

impl Drop for BrokerBodyReader {
    fn drop(&mut self) {
        if !self.done.get() {
            let _ = self.link.request(|id| RendererMessage::FetchBody {
                id,
                stream: self.stream,
                close: true,
            });
        }
    }
}

/// Loads through the broker. Decisions about inline content use the
/// document's CSP here; every request is checked again by the broker.
struct BrokeredSession {
    link: Rc<BrokerLink>,
    url: Url,
    csp: CspList,
    local: bool,
    storage: bool,
    charsets: RefCell<HashMap<String, String>>,
    cookies: RefCell<rustic_net::cookie::CookieJar>,
    /// The broker still has more of the document body (TD-165).
    streamed: std::cell::Cell<bool>,
}

impl std::fmt::Debug for BrokeredSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrokeredSession")
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

impl BrokeredSession {
    fn script_response_from_wire(
        &self,
        response: rustic_ipc::protocol::FetchResponse,
    ) -> rustic_engine::ScriptResponse {
        let kind = match response.kind.as_str() {
            "basic" => "basic",
            "cors" => "cors",
            "opaqueredirect" => "opaqueredirect",
            _ => "opaque",
        };
        rustic_engine::ScriptResponse {
            kind,
            url: response.url.and_then(|url| Url::parse(&url, None).ok()),
            redirected: response.redirected,
            status: response.status,
            status_text: response.status_text,
            headers: response.headers,
            body: response.body,
            reader: response.stream.map(|stream| {
                Rc::new(BrokerBodyReader {
                    link: Rc::clone(&self.link),
                    stream,
                    done: std::cell::Cell::new(false),
                }) as Rc<dyn rustic_engine::ScriptBodyReader>
            }),
        }
    }

    /// The next piece of the streamed document body; without `wait`, an
    /// empty piece when none has arrived yet (ADR 0118).
    fn document_chunk(
        &self,
        wait: bool,
    ) -> Result<Option<Vec<u8>>, crate::network::NetworkLoadError> {
        use crate::network::NetworkLoadError;
        use rustic_ipc::protocol::DocumentFailure;
        if !self.streamed.get() {
            return Ok(None);
        }
        let reply = self
            .link
            .request(|id| RendererMessage::DocumentChunk { id, wait })
            .unwrap_or_else(|error| lost(&error));
        let BrokerMessage::DocumentChunk { result, .. } = reply else {
            self.streamed.set(false);
            return Err(NetworkLoadError::BodyFailed(
                "the broker answered out of order".into(),
            ));
        };
        match result {
            Ok(Some(bytes)) => Ok(Some(bytes)),
            Ok(None) => {
                self.streamed.set(false);
                Ok(None)
            }
            Err(failure) => {
                self.streamed.set(false);
                Err(match failure {
                    DocumentFailure::TooLarge => NetworkLoadError::TooLarge(0),
                    DocumentFailure::Failed(why) => NetworkLoadError::BodyFailed(why),
                })
            }
        }
    }
}

impl Session for BrokeredSession {
    fn document_url(&self) -> &Url {
        &self.url
    }

    fn next_document_chunk(&self) -> Result<Option<Vec<u8>>, crate::network::NetworkLoadError> {
        self.document_chunk(true)
    }

    fn poll_document_chunk(&self) -> Result<Option<Vec<u8>>, crate::network::NetworkLoadError> {
        self.document_chunk(false)
    }

    fn image_pending(&self, url: &Url) -> bool {
        matches!(
            self.link
                .request(|id| RendererMessage::PollImage {
                    id,
                    url: url.serialize()
                })
                .unwrap_or_else(|error| lost(&error)),
            BrokerMessage::ImagePending { pending: true, .. }
        )
    }

    fn resource_pending(&self, url: &Url, kind: &crate::network::ResourceKind) -> bool {
        if self.local {
            return false;
        }
        matches!(
            self.link
                .request(|id| RendererMessage::PollResource {
                    id,
                    url: url.serialize(),
                    kind: ipc_kind(kind),
                })
                .unwrap_or_else(|error| lost(&error)),
            BrokerMessage::ResourcePending { pending: true, .. }
        )
    }

    fn prefetch(&self, requests: &[crate::network::Preload]) {
        if self.local || requests.is_empty() {
            return;
        }
        let requests = requests
            .iter()
            .take(rustic_ipc::protocol::MAX_PREFETCH_REQUESTS)
            .map(|(url, kind, priority)| {
                (
                    url.serialize(),
                    ipc_kind(kind),
                    crate::network::priority_byte(*priority),
                )
            })
            .collect();
        // The broker only starts the fetches; its answer carries nothing.
        let _ = self
            .link
            .request(|id| RendererMessage::Prefetch { id, requests })
            .unwrap_or_else(|error| lost(&error));
    }

    fn csp(&self) -> &CspList {
        &self.csp
    }

    fn is_local(&self) -> bool {
        self.local
    }

    fn fetch(
        &self,
        url: &Url,
        kind: &ResourceKind,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FetchError> {
        let kind = ipc_kind(kind);
        let reply = self
            .link
            .request(|id| RendererMessage::Resource {
                id,
                url: url.serialize(),
                kind,
                max_bytes: max_bytes as u64,
            })
            .unwrap_or_else(|error| lost(&error));
        let BrokerMessage::Resource { result, .. } = reply else {
            return Err(FetchError::Failed);
        };
        match result {
            Ok(body) => {
                if body.bytes.len() > max_bytes {
                    return Err(FetchError::TooLarge);
                }
                if let Some(charset) = body.charset {
                    self.charsets.borrow_mut().insert(url.serialize(), charset);
                }
                Ok(body.bytes)
            }
            Err(ResourceFailure::Blocked) => Err(FetchError::Blocked),
            Err(ResourceFailure::NotFound) => Err(FetchError::NotFound),
            Err(ResourceFailure::TooLarge) => Err(FetchError::TooLarge),
            Err(ResourceFailure::Failed) => Err(FetchError::Failed),
            Err(ResourceFailure::Cancelled) => Err(FetchError::Cancelled),
        }
    }

    fn charset_of(&self, url: &Url) -> Option<String> {
        self.charsets.borrow().get(&url.serialize()).cloned()
    }

    fn websocket(
        &self,
        request: rustic_net::websocket::WebSocketRequest,
    ) -> Result<Rc<dyn rustic_engine::ScriptWebSocket>, rustic_engine::NetworkFailure> {
        use rustic_ipc::protocol::{WebSocketOp, WebSocketReply};
        if self.local {
            return Err(rustic_engine::NetworkFailure);
        }
        let op = WebSocketOp::Open {
            url: request.url().serialize(),
            protocols: request.protocols().to_vec(),
        };
        let reply = self
            .link
            .request(|id| RendererMessage::WebSocket { id, op })
            .unwrap_or_else(|error| lost(&error));
        let BrokerMessage::WebSocket {
            reply: WebSocketReply::Opened(Some(socket)),
            ..
        } = reply
        else {
            return Err(rustic_engine::NetworkFailure);
        };
        Ok(Rc::new(BrokerSocket {
            link: Rc::clone(&self.link),
            socket,
            buffered: Cell::new(0),
            closed: Cell::new(false),
        }))
    }

    fn script_fetch(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Result<rustic_engine::ScriptResponse, rustic_engine::NetworkFailure> {
        let wire = FetchRequest {
            method: request.method,
            url: request.url.serialize(),
            headers: request.headers,
            body: request.body,
            mode: request.mode,
            credentials: request.credentials,
            redirect: request.redirect,
            referrer_policy: request.referrer_policy,
        };
        let reply = self
            .link
            .request(|id| RendererMessage::Fetch { id, request: wire })
            .unwrap_or_else(|error| lost(&error));
        let BrokerMessage::Fetch {
            result: Some(response),
            ..
        } = reply
        else {
            return Err(rustic_engine::NetworkFailure);
        };
        Ok(self.script_response_from_wire(response))
    }

    fn start_script_fetch(
        &self,
        request: rustic_engine::ScriptRequest,
    ) -> Option<Result<rustic_engine::AsyncFetchId, rustic_engine::NetworkFailure>> {
        use rustic_ipc::protocol::{AsyncFetchOp, AsyncFetchReply};
        let wire = FetchRequest {
            method: request.method,
            url: request.url.serialize(),
            headers: request.headers,
            body: request.body,
            mode: request.mode,
            credentials: request.credentials,
            redirect: request.redirect,
            referrer_policy: request.referrer_policy,
        };
        let reply = self
            .link
            .request(|id| RendererMessage::AsyncFetch {
                id,
                op: AsyncFetchOp::Start(Box::new(wire)),
            })
            .unwrap_or_else(|error| lost(&error));
        match reply {
            BrokerMessage::AsyncFetch {
                reply: AsyncFetchReply::Started(Some(handle)),
                ..
            } => Some(Ok(handle)),
            _ => Some(Err(rustic_engine::NetworkFailure)),
        }
    }

    fn poll_script_fetch(
        &self,
        handle: rustic_engine::AsyncFetchId,
    ) -> rustic_engine::AsyncFetchPoll {
        use rustic_ipc::protocol::{AsyncFetchOp, AsyncFetchReply};
        let reply = self
            .link
            .request(|id| RendererMessage::AsyncFetch {
                id,
                op: AsyncFetchOp::Poll { handle },
            })
            .unwrap_or_else(|error| lost(&error));
        match reply {
            BrokerMessage::AsyncFetch {
                reply: AsyncFetchReply::Pending,
                ..
            } => rustic_engine::AsyncFetchPoll::Pending,
            BrokerMessage::AsyncFetch {
                reply: AsyncFetchReply::Ready(response),
                ..
            } => rustic_engine::AsyncFetchPoll::Ready(Ok(Box::new(
                self.script_response_from_wire(*response),
            ))),
            _ => rustic_engine::AsyncFetchPoll::Ready(Err(rustic_engine::NetworkFailure)),
        }
    }

    fn abort_script_fetch(&self, handle: rustic_engine::AsyncFetchId) {
        use rustic_ipc::protocol::AsyncFetchOp;
        let _ = self.link.request(|id| RendererMessage::AsyncFetch {
            id,
            op: AsyncFetchOp::Abort { handle },
        });
    }

    fn open_popup(&self, popup: &rustic_engine::PopupRequest) -> Result<(), String> {
        let reply = self
            .link
            .request(|id| RendererMessage::Popup {
                id,
                url: popup.url.serialize(),
                noopener: popup.noopener,
                noreferrer: popup.noreferrer,
            })
            .unwrap_or_else(|error| lost(&error));
        match reply {
            // The broker reported the outcome itself.
            BrokerMessage::Popup { .. } => Ok(()),
            _ => Err("the broker did not answer".to_owned()),
        }
    }

    fn storage_host(&self) -> Result<Option<Rc<dyn StorageHost>>, String> {
        Ok(self.storage.then(|| {
            Rc::new(BrokeredStorage {
                link: Rc::clone(&self.link),
            }) as Rc<dyn StorageHost>
        }))
    }

    fn cookie_header_for_script(&self) -> String {
        use rustic_net::cookie::CookieContext;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let context = CookieContext {
            url: &self.url,
            same_site: true,
            top_level_navigation: false,
            safe_method: true,
            http_api: false,
            top_level_site: None,
        };
        let mut jar = self.cookies.borrow_mut();
        jar.cookies_for(&context, now_unix)
            .into_iter()
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn set_cookie_from_script(&self, raw: &str) {
        use rustic_net::cookie::CookieContext;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let context = CookieContext {
            url: &self.url,
            same_site: true,
            top_level_navigation: false,
            safe_method: true,
            http_api: false,
            top_level_site: None,
        };
        let _ = self
            .cookies
            .borrow_mut()
            .set_cookie(raw, &context, now_unix);
    }

    fn finish(&self) -> Result<(), String> {
        // The broker persists cookies and the profile after `Done`.
        Ok(())
    }
}

/// Web Storage through the broker, which owns the profile.
#[derive(Debug)]
struct BrokeredStorage {
    link: Rc<BrokerLink>,
}

impl std::fmt::Debug for BrokerLink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("BrokerLink").finish_non_exhaustive()
    }
}

impl BrokeredStorage {
    fn ask(&self, kind: StorageKind, op: StorageOp) -> StorageValue {
        let area = match kind {
            StorageKind::Local => StorageArea::Local,
            StorageKind::Session => StorageArea::Session,
        };
        match self
            .link
            .request(|id| RendererMessage::Storage { id, area, op })
            .unwrap_or_else(|error| lost(&error))
        {
            BrokerMessage::Storage { value, .. } => value,
            _ => StorageValue::Refused,
        }
    }
}

impl StorageHost for BrokeredStorage {
    fn length(&self, kind: StorageKind) -> u32 {
        match self.ask(kind, StorageOp::Length) {
            StorageValue::Count(count) => count,
            _ => 0,
        }
    }

    fn key(&self, kind: StorageKind, index: u32) -> Option<Vec<u16>> {
        match self.ask(kind, StorageOp::Key(index)) {
            StorageValue::Units(units) => units,
            _ => None,
        }
    }

    fn get(&self, kind: StorageKind, key: &[u16]) -> Option<Vec<u16>> {
        match self.ask(kind, StorageOp::Get(key.to_vec())) {
            StorageValue::Units(units) => units,
            _ => None,
        }
    }

    fn set(&self, kind: StorageKind, key: &[u16], value: &[u16]) -> Result<(), QuotaExceeded> {
        match self.ask(kind, StorageOp::Set(key.to_vec(), value.to_vec())) {
            StorageValue::Done => Ok(()),
            _ => Err(QuotaExceeded),
        }
    }

    fn remove(&self, kind: StorageKind, key: &[u16]) {
        self.ask(kind, StorageOp::Remove(key.to_vec()));
    }

    fn clear(&self, kind: StorageKind) {
        self.ask(kind, StorageOp::Clear);
    }

    fn keys(&self, kind: StorageKind) -> Vec<Vec<u16>> {
        match self.ask(kind, StorageOp::Keys) {
            StorageValue::Keys(keys) => keys,
            _ => Vec::new(),
        }
    }
}

/// A resource kind as the broker protocol names it.
fn ipc_kind(kind: &ResourceKind) -> rustic_ipc::protocol::ResourceKind {
    match kind {
        ResourceKind::Stylesheet { quirks } => {
            rustic_ipc::protocol::ResourceKind::Stylesheet { quirks: *quirks }
        }
        ResourceKind::Image => rustic_ipc::protocol::ResourceKind::Image,
        ResourceKind::Font => rustic_ipc::protocol::ResourceKind::Font,
        ResourceKind::Script {
            nonce,
            parser_inserted,
            module,
        } => rustic_ipc::protocol::ResourceKind::Script {
            nonce: nonce.clone(),
            parser_inserted: *parser_inserted,
            module: *module,
        },
    }
}
