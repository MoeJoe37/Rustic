//! Cross-context messaging (HTML §9.3–§9.6): `window.postMessage()`,
//! `MessageChannel`, `MessagePort` and `BroadcastChannel`.
//!
//! Messages are structured-serialized when posted and deserialized in a
//! task of their own when delivered ([`super::structured_clone`]).
//!
//! A port's entanglement and message queue live in a [`PortCore`] that is
//! independent of the agent, so a transferred port keeps receiving while
//! its data holder is in flight. The script object holds its core and a
//! strong reference to the entangled port object when both are in this
//! page, so a pair stays alive while either side is reachable or has a
//! message task queued. A page registry of weak references finds the
//! object of a received port's entangled core.
//!
//! Broadcast channels are kept through weak references; one with event
//! listeners is also held strongly until it is closed, since any channel
//! of the same name can post to it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};

use rustic_js::runtime::{
    Abrupt, Agent, CloneError, HostRecord, JsResult, ObjectId, Serialized, Transferred, Value,
};
use rustic_url::Url;

use super::events::{self, define_method, fire_at_object, message_event, with_root, PrivateArray};
use super::fetch::page_origin;
use super::structured_clone::{self, clone_abrupt};
use super::{illegal_constructor, install_interface, prototype, required_arg, with_page};
use crate::webidl::to_usv_string;

const PORT: &str = "MessagePort";
const CHANNEL: &str = "MessageChannel";
const BROADCAST: &str = "BroadcastChannel";
/// Registry entries kept at once for ports and for broadcast channels.
const MAX_TRACKED: u32 = 65_536;
/// Messages waiting in one queue; later posts are dropped.
const MAX_QUEUED: usize = 65_536;

/// One posted message: the serialized value and its transfer data holders.
struct Message {
    value: Serialized,
    transferred: Vec<Transferred>,
}

/// A port's agent-independent state: what it is entangled with and the
/// messages delivered to it.
pub(super) struct PortCore {
    inner: Mutex<PortInner>,
}

#[derive(Default)]
struct PortInner {
    peer: Option<Weak<PortCore>>,
    queue: VecDeque<Message>,
    /// The page registry slot of the object that owns this core.
    slot: Option<u32>,
}

impl PortCore {
    fn lock(&self) -> std::sync::MutexGuard<'_, PortInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The data holder of a transferred port.
struct PortHolder(Arc<PortCore>);

/// A `MessagePort` object's state.
struct Port {
    /// `None` once the port is transferred (detached).
    core: RefCell<Option<Arc<PortCore>>>,
    /// The entangled port's object when it is in this page.
    peer: Cell<Value>,
    /// The port message queue is enabled (`start()` or `onmessage`).
    enabled: Cell<bool>,
}

fn trace_port(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(port) = state.downcast_ref::<Port>() {
        visit(port.peer.get());
    }
}

/// A `MessageChannel`'s two ports.
struct Channel([Value; 2]);

fn trace_channel(state: &dyn std::any::Any, visit: &mut dyn FnMut(Value)) {
    if let Some(channel) = state.downcast_ref::<Channel>() {
        channel.0.iter().copied().for_each(visit);
    }
}

/// A `BroadcastChannel` object's state.
struct Broadcast {
    name: String,
    closed: Cell<bool>,
    queue: RefCell<VecDeque<Serialized>>,
}

/// One `window.postMessage()` message waiting for its task.
struct WindowMessage {
    message: Message,
    origin: String,
    /// The target origin, `None` for `*`.
    target: Option<String>,
}

/// The page's registries: `[port weak refs, channel weak refs, channels
/// held strongly]`, plus the Window's message queue.
#[derive(Debug)]
pub(super) struct Messaging {
    storage: PrivateArray,
    window_queue: RefCell<VecDeque<WindowMessage>>,
}

impl std::fmt::Debug for WindowMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowMessage")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

const PORTS: u32 = 0;
const CHANNELS: u32 = 1;
const HELD: u32 = 2;

impl Messaging {
    pub(super) fn new(agent: &mut Agent) -> JsResult<Self> {
        let ports = PrivateArray::new(agent, &[])?;
        let channels = PrivateArray::new(agent, &[])?;
        let held = PrivateArray::new(agent, &[])?;
        let storage = PrivateArray::new(agent, &[ports.value(), channels.value(), held.value()])?;
        agent.root(storage.value())?;
        Ok(Self {
            storage,
            window_queue: RefCell::default(),
        })
    }
}

fn list(agent: &mut Agent, which: u32) -> JsResult<PrivateArray> {
    let storage = with_page(agent, |_, page| Ok(page.messaging.storage))?;
    let value = storage.get(agent, which)?;
    Ok(PrivateArray::from_value(value).expect("a messaging list"))
}

fn replace_list(agent: &mut Agent, which: u32, values: &[Value]) -> JsResult<()> {
    let replacement = PrivateArray::new(agent, values)?;
    let storage = with_page(agent, |_, page| Ok(page.messaging.storage))?;
    storage.set(agent, which, replacement.value())
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        PORT,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "postMessage", port_post_message, 1)?;
            define_method(agent, proto, "start", port_start, 0)?;
            define_method(agent, proto, "close", port_close, 0)?;
            events::install_named_handlers(agent, proto, &["message", "messageerror"])
        },
    )?;
    install_interface(
        agent,
        CHANNEL,
        None,
        construct_channel,
        0,
        &[
            ("port1", "get port1", channel_port::<0>),
            ("port2", "get port2", channel_port::<1>),
        ],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        BROADCAST,
        Some(events::TARGET),
        construct_broadcast,
        1,
        &[("name", "get name", broadcast_name)],
        |agent, proto| {
            define_method(agent, proto, "postMessage", broadcast_post_message, 1)?;
            define_method(agent, proto, "close", broadcast_close, 0)?;
            events::install_named_handlers(agent, proto, &["message", "messageerror"])
        },
    )?;
    let window = prototype(agent, "Window")?;
    events::install_named_handlers(agent, window, &["message", "messageerror"])?;
    let global = agent.intrinsics.global;
    define_method(agent, global, "postMessage", window_post_message, 1)
}

// ---- ports ------------------------------------------------------------------

fn port_state(agent: &Agent, value: Value) -> Option<Rc<Port>> {
    agent.host_state(value.as_object()?, PORT)
}

fn this_port(agent: &mut Agent, value: Value) -> JsResult<Rc<Port>> {
    match port_state(agent, value) {
        Some(port) => Ok(port),
        None => agent.type_error("expected a MessagePort"),
    }
}

/// Whether `value` is a `MessagePort` (for `MessageEvent`'s members).
pub(in crate::page) fn is_port(agent: &Agent, value: Value) -> bool {
    port_state(agent, value).is_some()
}

/// A new port object owning `core`, recorded in the page registry.
fn new_port(agent: &mut Agent, core: Arc<PortCore>) -> JsResult<Value> {
    let proto = prototype(agent, PORT)?;
    let state = Port {
        core: RefCell::new(Some(Arc::clone(&core))),
        peer: Cell::new(Value::UNDEFINED),
        enabled: Cell::new(false),
    };
    let object = agent.new_traced_host_state(PORT, proto, state, 0, Some(trace_port))?;
    let value = Value::object(object);
    with_root(agent, value, |agent| {
        events::register_target(agent, value)?;
        let slot = register(agent, PORTS, value)?;
        core.lock().slot = slot;
        Ok(value)
    })
}

/// Record `value` through a `WeakRef` in a registry list, reusing a dead
/// entry once the list is long; its slot, or `None` when the list is full.
fn register(agent: &mut Agent, which: u32, value: Value) -> JsResult<Option<u32>> {
    let weak = Value::object(agent.new_weak_ref(value)?);
    with_root(agent, weak, |agent| {
        let entries = list(agent, which)?;
        let length = entries.len(agent)?;
        if length >= 64 {
            for index in 0..length {
                let entry = entries.get(agent, index)?;
                let dead = entry
                    .as_object()
                    .is_none_or(|weak| agent.weak_ref_deref(weak) == Value::UNDEFINED);
                if dead {
                    entries.set(agent, index, weak)?;
                    return Ok(Some(index));
                }
            }
        }
        if length >= MAX_TRACKED {
            return Ok(None);
        }
        entries.set(agent, length, weak)?;
        Ok(Some(length))
    })
}

/// The object in this page that owns `core`, if it is alive.
fn port_object(agent: &mut Agent, core: &Arc<PortCore>) -> JsResult<Option<Value>> {
    let Some(slot) = core.lock().slot else {
        return Ok(None);
    };
    let entries = list(agent, PORTS)?;
    if slot >= entries.len(agent)? {
        return Ok(None);
    }
    let Some(weak) = entries.get(agent, slot)?.as_object() else {
        return Ok(None);
    };
    let object = agent.weak_ref_deref(weak);
    let owns = port_state(agent, object).is_some_and(|port| {
        port.core
            .borrow()
            .as_ref()
            .is_some_and(|own| Arc::ptr_eq(own, core))
    });
    Ok(owns.then_some(object))
}

fn entangle(first: &Arc<PortCore>, second: &Arc<PortCore>) {
    first.lock().peer = Some(Arc::downgrade(second));
    second.lock().peer = Some(Arc::downgrade(first));
}

/// Create a pair of newly entangled `MessagePort` objects in the current page.
pub(super) fn create_entangled_ports(agent: &mut Agent) -> JsResult<[Value; 2]> {
    let first = Arc::new(PortCore {
        inner: Mutex::default(),
    });
    let second = Arc::new(PortCore {
        inner: Mutex::default(),
    });
    entangle(&first, &second);
    let port1 = new_port(agent, first)?;
    with_root(agent, port1, |agent| {
        let port2 = new_port(agent, second)?;
        link(agent, port1, port2);
        Ok([port1, port2])
    })
}

fn construct_channel(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("MessageChannel requires new");
    };
    let [port1, port2] = create_entangled_ports(agent)?;
    with_root(agent, port1, |agent| {
        with_root(agent, port2, |agent| {
            let proto = agent.host_prototype_from_new_target(CHANNEL, new_target)?;
            let object = agent.new_traced_host_state(
                CHANNEL,
                proto,
                Channel([port1, port2]),
                0,
                Some(trace_channel),
            )?;
            Ok(Value::object(object))
        })
    })
}

/// Point two entangled port objects at each other.
fn link(agent: &Agent, first: Value, second: Value) {
    if let Some(port) = port_state(agent, first) {
        port.peer.set(second);
    }
    if let Some(port) = port_state(agent, second) {
        port.peer.set(first);
    }
}

fn channel_port<const INDEX: usize>(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    match this
        .as_object()
        .and_then(|object| agent.host_state::<Channel>(object, CHANNEL))
    {
        Some(channel) => Ok(channel.0[INDEX]),
        None => agent.type_error("expected a MessageChannel"),
    }
}

/// The second argument of `postMessage`: a transfer sequence or a
/// `StructuredSerializeOptions` dictionary.
fn transfer_argument(agent: &mut Agent, value: Value) -> JsResult<Vec<Value>> {
    if let Some(object) = value.as_object() {
        let key = rustic_js::runtime::PropertyKey::Symbol(agent.symbols.iterator);
        let method = agent.get(object, key)?;
        if !method.is_nullish() {
            let mut list = Vec::new();
            agent.iterate_values_with_method(value, method, |agent, item| {
                if item.as_object().is_none() {
                    return agent.type_error("transfer list members must be objects");
                }
                list.push(item);
                Ok(true)
            })?;
            return Ok(list);
        }
    }
    structured_clone::transfer_option(agent, value)
}

/// `MessagePort.prototype.postMessage(message, transfer | options)`.
fn port_post_message(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let port = this_port(agent, this)?;
    let message = required_arg(agent, args, 0)?;
    let transfer = transfer_argument(agent, args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    if transfer.contains(&this) {
        return Err(clone_abrupt(
            agent,
            CloneError::DataClone("a port cannot transfer itself".into()),
        ));
    }
    let target = port
        .core
        .borrow()
        .as_ref()
        .and_then(|core| core.lock().peer.as_ref().and_then(Weak::upgrade));
    let target_object = port.peer.get();
    let doomed = target_object != Value::UNDEFINED && transfer.contains(&target_object);
    let serialized = structured_clone::serialize_with_transfer(agent, message, &transfer)?;
    let Some(target) = target.filter(|_| !doomed) else {
        return Ok(Value::UNDEFINED);
    };
    {
        let mut inner = target.lock();
        if inner.queue.len() >= MAX_QUEUED {
            return Ok(Value::UNDEFINED);
        }
        inner.queue.push_back(Message {
            value: serialized.value,
            transferred: serialized.transferred,
        });
    }
    let object = if target_object == Value::UNDEFINED {
        port_object(agent, &target)?
    } else {
        Some(target_object)
    };
    if let Some(object) = object {
        if port_state(agent, object).is_some_and(|port| port.enabled.get()) {
            super::window::queue_native_task(agent, deliver_port_message, object)?;
        }
    }
    Ok(Value::UNDEFINED)
}

/// Enable a port's message queue and queue a task for each waiting
/// message.
fn start(agent: &mut Agent, object: Value, port: &Port) -> JsResult<()> {
    if port.enabled.replace(true) {
        return Ok(());
    }
    let waiting = port
        .core
        .borrow()
        .as_ref()
        .map_or(0, |core| core.lock().queue.len());
    for _ in 0..waiting {
        if !super::window::queue_native_task(agent, deliver_port_message, object)? {
            break;
        }
    }
    Ok(())
}

fn port_start(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let port = this_port(agent, this)?;
    start(agent, this, &port)?;
    Ok(Value::UNDEFINED)
}

/// Setting `onmessage` on a port starts it.
pub(in crate::page) fn handler_set(agent: &mut Agent, target: Value) -> JsResult<()> {
    if let Some(port) = port_state(agent, target) {
        start(agent, target, &port)?;
    }
    Ok(())
}

/// `close()`: detach this port and disentangle it (HTML §9.5.3; no
/// `close` event is fired).
fn port_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let port = this_port(agent, this)?;
    let peer_object = port.peer.replace(Value::UNDEFINED);
    let core = port.core.borrow_mut().take();
    if let Some(core) = core {
        let peer = core.lock().peer.take().and_then(|peer| peer.upgrade());
        if let Some(peer) = peer {
            peer.lock().peer = None;
        }
    }
    if let Some(other) = port_state(agent, peer_object) {
        other.peer.set(Value::UNDEFINED);
    }
    Ok(Value::UNDEFINED)
}

/// A message task for `port`: take the next message from its queue and
/// fire `message` (or `messageerror`).
fn deliver_port_message(agent: &mut Agent, object: Value) -> JsResult<()> {
    let Some(port) = port_state(agent, object) else {
        return Ok(());
    };
    let message = port
        .core
        .borrow()
        .as_ref()
        .and_then(|core| core.lock().queue.pop_front());
    let Some(message) = message else {
        return Ok(());
    };
    deliver(agent, object, message, "", Value::NULL)
}

/// Deserialize `message` into this realm and fire it at `target`.
fn deliver(
    agent: &mut Agent,
    target: Value,
    message: Message,
    origin: &str,
    source: Value,
) -> JsResult<()> {
    let result = agent.structured_deserialize_with_transfer(
        &message.value,
        message.transferred,
        &mut structured_clone::PageCloneHost,
    );
    let event = match result {
        Ok((data, transferred)) => {
            let ports: Vec<Value> = transferred
                .into_iter()
                .filter(|&value| is_port(agent, value))
                .collect();
            let retained = agent.create_array_from_list(&ports)?;
            with_root(agent, Value::object(retained), |agent| {
                with_root(agent, data, |agent| {
                    message_event(agent, "message", data, origin, &ports, source)
                })
            })?
        }
        Err(CloneError::Abrupt(Abrupt::Throw(_)) | CloneError::DataClone(_)) => {
            message_event(agent, "messageerror", Value::NULL, origin, &[], source)?
        }
        Err(CloneError::Abrupt(abrupt)) => return Err(abrupt),
    };
    fire_at_object(agent, target, event).map(drop)
}

/// The page's transfer steps for ports, used by [`structured_clone`].
pub(super) fn transferable(agent: &Agent, object: ObjectId) -> Option<bool> {
    let port = port_state(agent, Value::object(object))?;
    let detached = port.core.borrow().is_none();
    Some(detached)
}

/// Detach a port and hand over its core.
pub(super) fn transfer(agent: &mut Agent, object: ObjectId) -> Result<HostRecord, CloneError> {
    let Some(port) = port_state(agent, Value::object(object)) else {
        return Err(CloneError::DataClone("not a MessagePort".into()));
    };
    let Some(core) = port.core.borrow_mut().take() else {
        return Err(CloneError::DataClone("the MessagePort is detached".into()));
    };
    core.lock().slot = None;
    let peer = port.peer.replace(Value::UNDEFINED);
    if let Some(other) = port_state(agent, peer) {
        other.peer.set(Value::UNDEFINED);
    }
    port.enabled.set(false);
    Ok(HostRecord {
        interface: PORT,
        data: Arc::new(PortHolder(core)),
    })
}

/// Post `message` on `port` (used internally by transferable streams).
pub(super) fn post_message_on_port(agent: &mut Agent, port: Value, message: Value) -> JsResult<()> {
    port_post_message(agent, port, &[message]).map(drop)
}

/// Enable `port`'s message queue (used internally by transferable streams).
pub(super) fn start_port(agent: &mut Agent, port: Value) -> JsResult<()> {
    let state = this_port(agent, port)?;
    start(agent, port, &state)
}

/// Close and disentangle `port` (used internally by transferable streams).
pub(super) fn close_port(agent: &mut Agent, port: Value) -> JsResult<()> {
    port_close(agent, port, &[]).map(drop)
}

/// Detach a `MessagePort` object and return its `Arc<PortCore>`.
pub(super) fn transfer_port_core(
    agent: &mut Agent,
    port: Value,
) -> Result<Arc<PortCore>, CloneError> {
    let Some(object) = port.as_object() else {
        return Err(CloneError::DataClone("not a MessagePort".into()));
    };
    let record = transfer(agent, object)?;
    let Some(PortHolder(core)) = record.data.downcast_ref::<PortHolder>() else {
        return Err(CloneError::DataClone("not a MessagePort".into()));
    };
    Ok(Arc::clone(core))
}

/// Materialize a `MessagePort` object in this page for `core`.
pub(super) fn receive_port_core(
    agent: &mut Agent,
    core: Arc<PortCore>,
) -> Result<Value, CloneError> {
    let record = HostRecord {
        interface: PORT,
        data: Arc::new(PortHolder(core)),
    };
    receive(agent, &record)
}

/// A new port object for a received core, linked to its entangled port's
/// object when that is in this page.
pub(super) fn receive(agent: &mut Agent, record: &HostRecord) -> Result<Value, CloneError> {
    let Some(PortHolder(core)) = record.data.downcast_ref::<PortHolder>() else {
        return Err(CloneError::DataClone("not a MessagePort".into()));
    };
    let core = Arc::clone(core);
    let port = new_port(agent, Arc::clone(&core))?;
    let peer = core.lock().peer.as_ref().and_then(Weak::upgrade);
    if let Some(peer) = peer {
        if let Some(object) = port_object(agent, &peer)? {
            link(agent, port, object);
        }
    }
    Ok(port)
}

// ---- window.postMessage ---------------------------------------------------

/// `window.postMessage(message, targetOrigin, transfer)` and
/// `window.postMessage(message, options)`.
fn window_post_message(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let _ = this;
    let message = required_arg(agent, args, 0)?;
    let second = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let (target_origin, transfer) =
        if args.len() >= 2 && second.as_object().is_none() && !second.is_nullish() {
            let origin = to_usv_string(agent, second)?;
            let transfer = match args.get(2).copied() {
                None | Some(Value::UNDEFINED) => Vec::new(),
                Some(value) => {
                    let mut list = Vec::new();
                    agent.iterate_values(value, |agent, item| {
                        if item.as_object().is_none() {
                            return agent.type_error("transfer list members must be objects");
                        }
                        list.push(item);
                        Ok(true)
                    })?;
                    list
                }
            };
            (origin, transfer)
        } else {
            let transfer = structured_clone::transfer_option(agent, second)?;
            let origin = match second.as_object() {
                Some(object) => {
                    let key = agent.heap.key("targetOrigin")?;
                    match agent.get(object, key)? {
                        Value::UNDEFINED => "/".to_owned(),
                        value => to_usv_string(agent, value)?,
                    }
                }
                None => "/".to_owned(),
            };
            (origin, transfer)
        };
    let origin = page_origin(agent)?;
    let target = match target_origin.as_str() {
        "*" => None,
        "/" => Some(origin.clone()),
        text => match Url::parse(text, None) {
            Ok(url) => Some(url.origin().serialize()),
            Err(_) => {
                return Err(super::creation::exception(
                    agent,
                    "SyntaxError",
                    "postMessage targetOrigin is not a valid URL",
                ));
            }
        },
    };
    let serialized = structured_clone::serialize_with_transfer(agent, message, &transfer)?;
    let window = Value::object(agent.global_this());
    with_page(agent, |_, page| {
        let mut queue = page.messaging.window_queue.borrow_mut();
        if queue.len() < MAX_QUEUED {
            queue.push_back(WindowMessage {
                message: Message {
                    value: serialized.value,
                    transferred: serialized.transferred,
                },
                origin,
                target,
            });
        }
        Ok(())
    })?;
    super::window::queue_native_task(agent, deliver_window_message, window)?;
    Ok(Value::UNDEFINED)
}

fn deliver_window_message(agent: &mut Agent, window: Value) -> JsResult<()> {
    let Some(next) = with_page(agent, |_, page| {
        Ok(page.messaging.window_queue.borrow_mut().pop_front())
    })?
    else {
        return Ok(());
    };
    let own = page_origin(agent)?;
    if next.target.as_ref().is_some_and(|target| *target != own) {
        return Ok(());
    }
    deliver(agent, window, next.message, &next.origin, window)
}

// ---- BroadcastChannel -------------------------------------------------------

fn broadcast_state(agent: &Agent, value: Value) -> Option<Rc<Broadcast>> {
    agent.host_state(value.as_object()?, BROADCAST)
}

fn this_broadcast(agent: &mut Agent, value: Value) -> JsResult<Rc<Broadcast>> {
    match broadcast_state(agent, value) {
        Some(state) => Ok(state),
        None => agent.type_error("expected a BroadcastChannel"),
    }
}

fn construct_broadcast(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("BroadcastChannel requires new");
    };
    let name = required_arg(agent, args, 0)?;
    let name =
        crate::webidl::to_dom_string(agent, name, crate::webidl::DomStringConversion::Default)?;
    let name = String::from_utf16_lossy(name.as_units());
    let proto = agent.host_prototype_from_new_target(BROADCAST, new_target)?;
    let footprint = name.capacity();
    let state = Broadcast {
        name,
        closed: Cell::new(false),
        queue: RefCell::default(),
    };
    let object = Value::object(agent.new_host_state(BROADCAST, proto, state, footprint)?);
    with_root(agent, object, |agent| {
        events::register_target(agent, object)?;
        register(agent, CHANNELS, object)?;
        Ok(object)
    })
}

fn broadcast_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = this_broadcast(agent, this)?;
    agent.string(&state.name)
}

/// An event listener or handler was added to `target`: hold an open
/// broadcast channel strongly so other channels can reach it.
pub(in crate::page) fn listener_added(agent: &mut Agent, target: Value) -> JsResult<()> {
    let Some(state) = broadcast_state(agent, target) else {
        return Ok(());
    };
    if state.closed.get() {
        return Ok(());
    }
    let held = list(agent, HELD)?;
    let length = held.len(agent)?;
    for index in 0..length {
        if held.get(agent, index)? == target {
            return Ok(());
        }
    }
    if length < MAX_TRACKED {
        held.set(agent, length, target)?;
    }
    Ok(())
}

/// The live broadcast channels in creation order.
fn live_channels(agent: &mut Agent) -> JsResult<Vec<Value>> {
    let entries = list(agent, CHANNELS)?;
    let length = entries.len(agent)?;
    let mut live = Vec::new();
    for index in 0..length {
        let Some(weak) = entries.get(agent, index)?.as_object() else {
            continue;
        };
        let value = agent.weak_ref_deref(weak);
        if value != Value::UNDEFINED {
            live.push(value);
        }
    }
    Ok(live)
}

fn broadcast_post_message(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let state = this_broadcast(agent, this)?;
    let message = required_arg(agent, args, 0)?;
    if state.closed.get() {
        let exception =
            crate::dom_exception::new(agent, "InvalidStateError", "the channel is closed")?;
        return Err(Abrupt::Throw(exception));
    }
    let serialized = agent
        .structured_serialize(message, false, &mut structured_clone::PageCloneHost)
        .map_err(|error| clone_abrupt(agent, error))?;
    let destinations = live_channels(agent)?;
    let retained = agent.create_array_from_list(&destinations)?;
    with_root(agent, Value::object(retained), |agent| {
        for destination in destinations {
            if destination == this {
                continue;
            }
            let Some(other) = broadcast_state(agent, destination) else {
                continue;
            };
            if other.closed.get() || other.name != state.name {
                continue;
            }
            {
                let mut queue = other.queue.borrow_mut();
                if queue.len() >= MAX_QUEUED {
                    continue;
                }
                queue.push_back(serialized.clone());
            }
            super::window::queue_native_task(agent, deliver_broadcast, destination)?;
        }
        Ok(Value::UNDEFINED)
    })
}

fn deliver_broadcast(agent: &mut Agent, channel: Value) -> JsResult<()> {
    let Some(state) = broadcast_state(agent, channel) else {
        return Ok(());
    };
    let Some(value) = state.queue.borrow_mut().pop_front() else {
        return Ok(());
    };
    if state.closed.get() {
        return Ok(());
    }
    let origin = page_origin(agent)?;
    let message = Message {
        value,
        transferred: Vec::new(),
    };
    deliver(agent, channel, message, &origin, Value::NULL)
}

fn broadcast_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let state = this_broadcast(agent, this)?;
    state.closed.set(true);
    state.queue.borrow_mut().clear();
    let held = list(agent, HELD)?;
    let length = held.len(agent)?;
    let mut keep = Vec::new();
    for index in 0..length {
        let value = held.get(agent, index)?;
        if value != this {
            keep.push(value);
        }
    }
    replace_list(agent, HELD, &keep)?;
    Ok(Value::UNDEFINED)
}
