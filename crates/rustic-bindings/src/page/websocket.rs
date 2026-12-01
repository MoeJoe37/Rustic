//! The `WebSocket` interface (WebSockets Standard §3).
//!
//! The connection is the embedder's: [`super::attach_websockets`] supplies a
//! [`WebSocketHost`] that applies the document's policies (CSP
//! `connect-src`, mixed content, cookies, `Origin`) and opens the
//! connection. Its events reach script through [`super::poll_websockets`],
//! which the event loop calls: each poll takes at most one event per socket
//! and queues a native task (the WebSocket task source) that fires it, so a
//! page that does not run its tasks stops reading (backpressure).
//!
//! A socket is rooted from construction until its `close` event has
//! fired, so an unreferenced open socket keeps delivering events (the
//! Standard's garbage collection rules keep it while it has listeners;
//! keeping it regardless is a superset).

use std::cell::{Cell, RefCell};
use std::fmt::Debug;
use std::rc::Rc;
use std::time::Duration;

use rustic_js::runtime::{Abrupt, Agent, HostRoot, JsResult, NativeFn, PropertyDescriptor, Value};
use rustic_net::websocket::{Message, WebSocketEvent, WebSocketRequest};
use rustic_url::Url;

use super::events::{
    close_event, define_method, fire_at_object, fire_plain_at_object, install_named_handlers,
    message_event, register_target, with_root,
};
use super::fetch::NetworkFailure;
use super::{install_interface, prototype, required_arg, with_page};
use crate::webidl::{to_dom_string, to_usv_string, DomStringConversion};

const WEBSOCKET: &str = "WebSocket";

const CONNECTING: u8 = 0;
const OPEN: u8 = 1;
const CLOSING: u8 = 2;
const CLOSED: u8 = 3;

/// The embedder's WebSocket connections for one document. `connect` must
/// not block or call back into script.
pub trait WebSocketHost: Debug {
    /// The document's API base URL, for relative URLs.
    fn base_url(&self) -> Option<Url>;
    /// Start a connection. `Err` fails it (an `error` event, then `close`
    /// with code 1006), exactly as a network failure would.
    fn connect(&self, request: WebSocketRequest)
        -> Result<Rc<dyn ScriptWebSocket>, NetworkFailure>;
}

/// One connection as script drives it. None of these may block.
pub trait ScriptWebSocket: Debug {
    /// Queue a message.
    fn send(&self, message: Message);
    /// Start the closing handshake.
    fn close(&self, code: Option<u16>, reason: &str);
    /// Bytes given to `send` and not yet written.
    fn buffered_amount(&self) -> usize;
    /// The next event, if one is ready, in the order
    /// [`WebSocketEvent`] documents.
    fn poll(&self) -> Option<WebSocketEvent>;
}

impl ScriptWebSocket for rustic_net::websocket::WebSocket {
    fn send(&self, message: Message) {
        Self::send(self, message);
    }

    fn close(&self, code: Option<u16>, reason: &str) {
        Self::close(self, code, reason);
    }

    fn buffered_amount(&self) -> usize {
        Self::buffered_amount(self)
    }

    fn poll(&self) -> Option<WebSocketEvent> {
        self.next_event(Some(Duration::ZERO))
    }
}

/// The page's live sockets.
#[derive(Debug, Default)]
pub(super) struct Sockets {
    host: RefCell<Option<Rc<dyn WebSocketHost>>>,
    live: RefCell<Vec<HostRoot>>,
}

impl Sockets {
    pub(super) fn attach(&self, host: Rc<dyn WebSocketHost>) {
        *self.host.borrow_mut() = Some(host);
    }

    pub(super) fn has_live(&self) -> bool {
        !self.live.borrow().is_empty()
    }
}

#[derive(Debug)]
struct State {
    url: String,
    origin: String,
    ready: Cell<u8>,
    protocol: RefCell<String>,
    extensions: RefCell<String>,
    binary_blob: Cell<bool>,
    connection: RefCell<Option<Rc<dyn ScriptWebSocket>>>,
    /// Bytes sent after closing started, which count toward
    /// `bufferedAmount` but are never sent.
    discarded: Cell<usize>,
    /// The event the queued task fires.
    pending: RefCell<Option<WebSocketEvent>>,
    task_queued: Cell<bool>,
    /// The connection failed: `error` precedes `close`.
    failed: Cell<bool>,
    root: Cell<Option<HostRoot>>,
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        WEBSOCKET,
        Some(super::events::TARGET),
        construct,
        1,
        &[
            ("url", "get url", url),
            ("readyState", "get readyState", ready_state),
            ("bufferedAmount", "get bufferedAmount", buffered_amount),
            ("extensions", "get extensions", extensions),
            ("protocol", "get protocol", protocol),
        ],
        |agent, proto| {
            let get = Value::object(agent.new_native_function(binary_type, "get binaryType", 0)?);
            let set =
                Value::object(agent.new_native_function(set_binary_type, "set binaryType", 1)?);
            let key = agent.heap.key("binaryType")?;
            agent.define_property_or_throw(
                proto,
                key,
                PropertyDescriptor::accessor(get, set, true, true),
            )?;
            for (name, behavior, length) in [("close", close as NativeFn, 0), ("send", send, 1)] {
                define_method(agent, proto, name, behavior, length)?;
            }
            install_named_handlers(agent, proto, &["open", "error", "close", "message"])
        },
    )?;
    let proto = prototype(agent, WEBSOCKET)?;
    let key = agent.heap.key("constructor")?;
    let constructor = agent.get(proto, key)?.as_object();
    for (index, name) in ["CONNECTING", "OPEN", "CLOSING", "CLOSED"]
        .into_iter()
        .enumerate()
    {
        let key = agent.heap.key(name)?;
        let value = Value::number(index as f64);
        let desc = PropertyDescriptor::data_with(value, false, true, false);
        agent.define_property_or_throw(proto, key, desc)?;
        if let Some(constructor) = constructor {
            agent.define_property_or_throw(constructor, key, desc)?;
        }
    }
    Ok(())
}

fn syntax_error(agent: &mut Agent, message: &str) -> Abrupt {
    super::creation::exception(agent, "SyntaxError", message)
}

/// The page's host, if any, and the base URL for relative URLs.
type HostAndBase = (Option<Rc<dyn WebSocketHost>>, Option<Url>);

fn base_url(agent: &mut Agent) -> JsResult<HostAndBase> {
    with_page(agent, |_, page| {
        let host = page.websockets.host.borrow().clone();
        let base = match &host {
            Some(host) => host.base_url(),
            None => page
                .fetch
                .borrow()
                .as_ref()
                .and_then(|fetch| fetch.base_url()),
        };
        Ok((host, base))
    })
}

/// WebSockets §3.1 "new WebSocket(url, protocols)" steps 1–6.
fn parse_url(agent: &mut Agent, text: &str, base: Option<&Url>) -> JsResult<Url> {
    let Ok(url) = Url::parse(text, base) else {
        return Err(syntax_error(agent, "invalid WebSocket URL"));
    };
    let url = match url.scheme() {
        "ws" | "wss" => url,
        scheme @ ("http" | "https") => {
            let serialized = url.serialize();
            let rest = &serialized[scheme.len()..];
            let replacement = if scheme == "http" { "ws" } else { "wss" };
            match Url::parse(&format!("{replacement}{rest}"), None) {
                Ok(url) => url,
                Err(_) => return Err(syntax_error(agent, "invalid WebSocket URL")),
            }
        }
        _ => return Err(syntax_error(agent, "WebSocket URLs must be ws: or wss:")),
    };
    if url.fragment().is_some() {
        return Err(syntax_error(agent, "WebSocket URLs cannot have a fragment"));
    }
    Ok(url)
}

fn protocols(agent: &mut Agent, value: Value) -> JsResult<Vec<String>> {
    let mut list = Vec::new();
    if value == Value::UNDEFINED {
        return Ok(list);
    }
    // (DOMString or sequence<DOMString>): an object with an iterator is a
    // sequence; anything else is a string.
    if value.as_object().is_some() {
        let key = rustic_js::runtime::PropertyKey::Symbol(agent.symbols.iterator);
        let method = agent.get_v(value, key)?;
        if !method.is_nullish() {
            agent.iterate_values(value, |agent, item| {
                let text = to_dom_string(agent, item, DomStringConversion::Default)?;
                list.try_reserve(1).map_err(|_| Abrupt::OutOfMemory)?;
                list.push(String::from_utf16_lossy(text.as_units()));
                Ok(true)
            })?;
            return check_protocols(agent, list);
        }
    }
    let text = to_dom_string(agent, value, DomStringConversion::Default)?;
    list.push(String::from_utf16_lossy(text.as_units()));
    check_protocols(agent, list)
}

fn check_protocols(agent: &mut Agent, list: Vec<String>) -> JsResult<Vec<String>> {
    for (index, protocol) in list.iter().enumerate() {
        let token = !protocol.is_empty()
            && protocol
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&byte));
        if !token || list[..index].contains(protocol) {
            return Err(syntax_error(agent, "invalid WebSocket subprotocol"));
        }
    }
    Ok(list)
}

fn construct(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("WebSocket constructor requires new");
    };
    let url_value = required_arg(agent, args, 0)?;
    let text = to_usv_string(agent, url_value)?;
    let protocols = protocols(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    let (host, base) = base_url(agent)?;
    let url = parse_url(agent, &text, base.as_ref())?;
    let names: Vec<&str> = protocols.iter().map(String::as_str).collect();
    let request = WebSocketRequest::new(url.clone(), &names)
        .map_err(|_| syntax_error(agent, "invalid WebSocket subprotocol"))?;
    let prototype = agent.host_prototype_from_new_target(WEBSOCKET, new_target)?;
    let origin = url.origin().serialize();
    let state = State {
        url: url.serialize(),
        origin,
        ready: Cell::new(CONNECTING),
        protocol: RefCell::default(),
        extensions: RefCell::default(),
        binary_blob: Cell::new(true),
        connection: RefCell::new(None),
        discarded: Cell::new(0),
        pending: RefCell::new(None),
        task_queued: Cell::new(false),
        failed: Cell::new(false),
        root: Cell::new(None),
    };
    let footprint = state.url.capacity() + state.origin.capacity();
    let object = agent.new_host_state(WEBSOCKET, prototype, state, footprint)?;
    let value = Value::object(object);
    with_root(agent, value, |agent| {
        register_target(agent, value)?;
        let state = find(agent, value).expect("a new WebSocket");
        let root = agent.root(value)?;
        state.root.set(Some(root));
        with_page(agent, |_, page| {
            let mut live = page.websockets.live.borrow_mut();
            live.try_reserve(1).map_err(|_| Abrupt::OutOfMemory)?;
            live.push(root);
            Ok(())
        })?;
        match host.map(|host| host.connect(request)) {
            Some(Ok(connection)) => *state.connection.borrow_mut() = Some(connection),
            // No host or a refused connection: fail it from a task.
            _ => fail_locally(&state),
        }
        Ok(value)
    })
}

/// Fail the connection without the host: `error`, then a 1006 `close`,
/// from the next poll's task.
fn fail_locally(state: &State) {
    state.connection.borrow_mut().take();
    state.failed.set(true);
    *state.pending.borrow_mut() = Some(WebSocketEvent::Closed {
        code: 1006,
        reason: String::new(),
        clean: false,
    });
}

fn find(agent: &Agent, value: Value) -> Option<Rc<State>> {
    agent.host_state(value.as_object()?, WEBSOCKET)
}

fn state(agent: &mut Agent, value: Value) -> JsResult<Rc<State>> {
    match find(agent, value) {
        Some(state) => Ok(state),
        None => agent.type_error("expected a WebSocket"),
    }
}

fn url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    agent.string(&state.url)
}

fn ready_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(state(agent, this)?.ready.get())))
}

fn buffered_amount(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let sent = state
        .connection
        .borrow()
        .as_ref()
        .map_or(0, |connection| connection.buffered_amount());
    Ok(Value::number(
        sent.saturating_add(state.discarded.get()) as f64
    ))
}

fn extensions(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let text = state.extensions.borrow().clone();
    agent.string(&text)
}

fn protocol(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let text = state.protocol.borrow().clone();
    agent.string(&text)
}

fn binary_type(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    agent.string(if state.binary_blob.get() {
        "blob"
    } else {
        "arraybuffer"
    })
}

fn set_binary_type(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let text = to_dom_string(agent, value, DomStringConversion::Default)?;
    // An enumeration attribute ignores values outside the enumeration.
    match String::from_utf16_lossy(text.as_units()).as_str() {
        "blob" => state.binary_blob.set(true),
        "arraybuffer" => state.binary_blob.set(false),
        _ => {}
    }
    Ok(Value::UNDEFINED)
}

/// WebSockets §3.2 `close(code, reason)`.
fn close(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let code = match args.first().copied() {
        None | Some(Value::UNDEFINED) => None,
        Some(value) => {
            // [Clamp] unsigned short.
            let number = agent.to_number(value)?;
            let clamped = if number.is_nan() {
                0.0
            } else {
                number.clamp(0.0, 65_535.0).round_ties_even()
            };
            let code = clamped as u16;
            if code != 1000 && !(3000..=4999).contains(&code) {
                return Err(super::creation::exception(
                    agent,
                    "InvalidAccessError",
                    "close code must be 1000 or 3000-4999",
                ));
            }
            Some(code)
        }
    };
    let reason = match args.get(1).copied() {
        None | Some(Value::UNDEFINED) => String::new(),
        Some(value) => to_usv_string(agent, value)?,
    };
    if reason.len() > 123 {
        return Err(syntax_error(agent, "close reason is longer than 123 bytes"));
    }
    match state.ready.get() {
        CLOSING | CLOSED => {}
        CONNECTING => {
            state.ready.set(CLOSING);
            fail_locally(&state);
        }
        _ => {
            state.ready.set(CLOSING);
            if let Some(connection) = state.connection.borrow().as_ref() {
                // A reason without a code is sent with code 1000.
                let code = code.or((!reason.is_empty()).then_some(1000));
                connection.close(code, &reason);
            }
        }
    }
    Ok(Value::UNDEFINED)
}

/// WebSockets §3.3 `send(data)`.
fn send(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = state(agent, this)?;
    let data = required_arg(agent, args, 0)?;
    if state.ready.get() == CONNECTING {
        return Err(super::creation::exception(
            agent,
            "InvalidStateError",
            "the WebSocket is still connecting",
        ));
    }
    let message = if let Some(blob) = super::blob::find(agent, data) {
        Message::Binary(blob.bytes.clone())
    } else if agent.is_web_buffer_source(data) {
        let source = agent.web_unshared_buffer_source(data)?;
        Message::Binary(agent.web_buffer_bytes(source).to_vec())
    } else {
        Message::Text(to_usv_string(agent, data)?)
    };
    if state.ready.get() == OPEN {
        if let Some(connection) = state.connection.borrow().as_ref() {
            connection.send(message);
            return Ok(Value::UNDEFINED);
        }
    }
    let length = match &message {
        Message::Text(text) => text.len(),
        Message::Binary(bytes) => bytes.len(),
    };
    state
        .discarded
        .set(state.discarded.get().saturating_add(length));
    Ok(Value::UNDEFINED)
}

/// Take ready events from the host and queue a task for each socket that
/// has one; the number of tasks queued. A full task queue leaves the event
/// with its socket for a later poll.
pub(super) fn poll(agent: &mut Agent) -> JsResult<usize> {
    let live = with_page(agent, |_, page| Ok(page.websockets.live.borrow().clone()))?;
    let mut queued = 0;
    for root in live {
        let Some(socket) = agent.rooted(root) else {
            continue;
        };
        let Some(state) = find(agent, socket) else {
            continue;
        };
        if state.task_queued.get() {
            continue;
        }
        if state.pending.borrow().is_none() {
            let connection = state.connection.borrow().clone();
            let Some(connection) = connection else {
                continue;
            };
            loop {
                match connection.poll() {
                    None => break,
                    Some(WebSocketEvent::Failed(_)) => state.failed.set(true),
                    Some(event) => {
                        *state.pending.borrow_mut() = Some(event);
                        break;
                    }
                }
            }
        }
        if state.pending.borrow().is_none() {
            continue;
        }
        match super::window::queue_native_task(agent, deliver, socket) {
            Ok(true) => {
                state.task_queued.set(true);
                queued += 1;
            }
            Ok(false) => {}
            // The queue is full: try again on a later poll.
            Err(Abrupt::Throw(_)) => break,
            Err(error) => return Err(error),
        }
    }
    Ok(queued)
}

/// The WebSocket task: fire the pending event at the socket.
fn deliver(agent: &mut Agent, socket: Value) -> JsResult<()> {
    let state = state(agent, socket)?;
    state.task_queued.set(false);
    let Some(event) = state.pending.borrow_mut().take() else {
        return Ok(());
    };
    match event {
        WebSocketEvent::Open {
            protocol,
            extensions,
            ..
        } => {
            if state.ready.get() != CONNECTING {
                return Ok(());
            }
            state.ready.set(OPEN);
            *state.protocol.borrow_mut() = protocol;
            *state.extensions.borrow_mut() = extensions;
            fire_plain_at_object(agent, socket, "open", 0).map(drop)
        }
        WebSocketEvent::Message(message) => {
            if state.ready.get() != OPEN {
                return Ok(());
            }
            let data = match message {
                Message::Text(text) => agent.string(&text)?,
                Message::Binary(bytes) if state.binary_blob.get() => {
                    super::blob::from_bytes(agent, bytes, String::new())?
                }
                Message::Binary(bytes) => {
                    let owner = socket.as_object().expect("a WebSocket object");
                    agent.new_web_array_buffer(owner, &bytes)?
                }
            };
            with_root(agent, data, |agent| {
                let event = message_event(agent, "message", data, &state.origin, &[], Value::NULL)?;
                fire_at_object(agent, socket, event).map(drop)
            })
        }
        WebSocketEvent::Failed(_) => {
            state.failed.set(true);
            Ok(())
        }
        WebSocketEvent::Closed {
            code,
            reason,
            clean,
        } => {
            state.ready.set(CLOSED);
            state.connection.borrow_mut().take();
            if let Some(root) = state.root.take() {
                with_page(agent, |_, page| {
                    page.websockets
                        .live
                        .borrow_mut()
                        .retain(|live| *live != root);
                    Ok(())
                })?;
                // The task's own root keeps the socket alive while it fires.
                agent.unroot(root);
            }
            if state.failed.get() {
                fire_plain_at_object(agent, socket, "error", 0)?;
            }
            let event = close_event(agent, clean, code, &reason)?;
            fire_at_object(agent, socket, event).map(drop)
        }
    }
}
