//! Attributed, bounded extension messaging (EXT-04).
//!
//! Every script context (a background page, a popup or options page, a
//! content script world in one frame) is registered by the browser with
//! its extension, tab, frame, URL, private flag and navigation epoch. A
//! message's sender is that record, never something the payload claims.
//! Payloads are JSON texts (the structured-clone subset extensions
//! exchange), checked for size and nesting before delivery. Messages to a
//! frame whose document has navigated since the sender learned of it, to a
//! context of another extension, or across private and normal sessions are
//! refused.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use rustic_devtools::json::Value;
use rustic_url::Url;

use crate::package::ExtensionId;

/// Largest message payload in bytes (the JSON text).
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// Most undelivered messages queued for one context.
pub const MAX_QUEUED_MESSAGES: usize = 1024;
/// Most open ports per context.
pub const MAX_PORTS_PER_CONTEXT: usize = 256;

/// A registered script context.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ContextId(pub u64);

/// A message port between two contexts.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PortId(pub u64);

/// What kind of context sent or receives a message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextKind {
    /// The extension's background page.
    Background,
    /// A popup, options or other extension page.
    ExtensionPage,
    /// A content-script world in a page frame.
    ContentScript {
        /// The tab.
        tab: u64,
        /// The frame (0 is the top frame).
        frame: u64,
        /// The frame document's navigation epoch when the world was created.
        document_epoch: u64,
    },
}

/// The browser's record of a context: the authority behind every message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sender {
    /// The extension the context belongs to.
    pub extension: ExtensionId,
    /// The kind of context.
    pub kind: ContextKind,
    /// The context's document URL.
    pub url: Url,
    /// Whether it belongs to a private session.
    pub private: bool,
}

impl Sender {
    /// The sender as `rustic.runtime.MessageSender` JSON.
    pub fn to_json(&self) -> Value {
        let mut members = vec![
            ("id".to_owned(), Value::string(self.extension.as_str())),
            ("url".to_owned(), Value::string(self.url.serialize())),
        ];
        if let ContextKind::ContentScript { tab, frame, .. } = self.kind {
            members.push((
                "tab".to_owned(),
                Value::object([("id", Value::Number(tab as f64))]),
            ));
            members.push(("frameId".to_owned(), Value::Number(frame as f64)));
        }
        Value::Object(members)
    }
}

/// Where a message goes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    /// `runtime.sendMessage`: every extension page of the sender's
    /// extension except the sender.
    Runtime,
    /// `tabs.sendMessage`: the sender's content scripts in a tab (one frame
    /// or all), at the navigation epoch the sender names.
    Tab {
        /// The tab.
        tab: u64,
        /// One frame, or every frame.
        frame: Option<u64>,
        /// The document epoch the sender addresses, if it knows one.
        document_epoch: Option<u64>,
    },
    /// Another extension (`runtime.sendMessage(id, …)`).
    Extension(ExtensionId),
}

/// A message ready for a context.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    /// The receiving context.
    pub to: ContextId,
    /// The sender record.
    pub sender: Sender,
    /// The payload JSON.
    pub payload: String,
    /// The port, for port messages.
    pub port: Option<PortId>,
}

/// An event a port's other end receives.
#[derive(Clone, Debug, PartialEq)]
pub enum PortEvent {
    /// `onConnect`: a port was opened to this context.
    Connected {
        /// The port.
        port: PortId,
        /// Its name.
        name: String,
        /// The opener.
        sender: Sender,
    },
    /// `port.onMessage`.
    Message(Delivery),
    /// `port.onDisconnect`.
    Disconnected(PortId),
}

/// Why a message is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MessageError {
    /// The sending context is not registered (closed or never opened).
    UnknownContext,
    /// The payload is not JSON, too large or too deep.
    InvalidPayload,
    /// No context can receive the message.
    NoReceiver,
    /// The target frame navigated since the sender addressed it.
    StaleDocument,
    /// A context may not message another extension (Rustic has no
    /// `externally_connectable`).
    CrossExtension,
    /// A content script may only message its own extension's pages.
    ContentToTab,
    /// The receiver's queue or the context's port table is full.
    Busy,
    /// The port is closed or belongs to other contexts.
    BadPort,
}

impl fmt::Display for MessageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::UnknownContext => "the sending context is closed",
            Self::InvalidPayload => "message payload is not a bounded JSON value",
            Self::NoReceiver => "Could not establish connection. Receiving end does not exist.",
            Self::StaleDocument => "the receiving document has navigated",
            Self::CrossExtension => "messages to other extensions are not supported",
            Self::ContentToTab => "content scripts cannot message tabs",
            Self::Busy => "the receiver is busy",
            Self::BadPort => "the port is closed",
        })
    }
}

impl std::error::Error for MessageError {}

#[derive(Clone, Debug)]
struct Port {
    ends: [ContextId; 2],
}

/// The message router for every extension context of a browser.
#[derive(Debug, Default)]
pub struct MessageRouter {
    contexts: BTreeMap<ContextId, Sender>,
    queues: BTreeMap<ContextId, VecDeque<PortEvent>>,
    ports: BTreeMap<PortId, Port>,
    next_context: u64,
    next_port: u64,
}

/// Check a payload before it crosses contexts.
pub fn check_payload(payload: &str) -> Result<(), MessageError> {
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(MessageError::InvalidPayload);
    }
    Value::parse(payload)
        .map(|_| ())
        .map_err(|_| MessageError::InvalidPayload)
}

impl MessageRouter {
    /// Register a context; the returned ID is its only messaging authority.
    pub fn register(&mut self, sender: Sender) -> ContextId {
        self.next_context += 1;
        let id = ContextId(self.next_context);
        self.contexts.insert(id, sender);
        self.queues.insert(id, VecDeque::new());
        id
    }

    /// The record of a context.
    pub fn sender(&self, context: ContextId) -> Option<&Sender> {
        self.contexts.get(&context)
    }

    /// Every live context of `extension`.
    pub fn contexts_of<'a>(
        &'a self,
        extension: &'a ExtensionId,
    ) -> impl Iterator<Item = (ContextId, &'a Sender)> + 'a {
        self.contexts
            .iter()
            .filter(move |(_, sender)| sender.extension == *extension)
            .map(|(id, sender)| (*id, sender))
    }

    /// Close a context: its queue is dropped and its ports disconnect
    /// (the other ends get `onDisconnect`).
    pub fn unregister(&mut self, context: ContextId) {
        self.contexts.remove(&context);
        self.queues.remove(&context);
        let closing: Vec<PortId> = self
            .ports
            .iter()
            .filter(|(_, port)| port.ends.contains(&context))
            .map(|(id, _)| *id)
            .collect();
        for port in closing {
            self.disconnect_port(port);
        }
    }

    /// Close every context of `extension` (disable, uninstall, revocation).
    pub fn unregister_extension(&mut self, extension: &ExtensionId) {
        let ids: Vec<ContextId> = self.contexts_of(extension).map(|(id, _)| id).collect();
        for id in ids {
            self.unregister(id);
        }
    }

    /// Close the content-script contexts of a tab frame whose document
    /// navigated or was destroyed.
    pub fn document_gone(&mut self, tab: u64, frame: u64) {
        let ids: Vec<ContextId> = self
            .contexts
            .iter()
            .filter(|(_, sender)| {
                matches!(sender.kind, ContextKind::ContentScript { tab: t, frame: f, .. } if t == tab && f == frame)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.unregister(id);
        }
    }

    fn receivers(&self, from: ContextId, target: &Target) -> Result<Vec<ContextId>, MessageError> {
        let sender = self
            .contexts
            .get(&from)
            .ok_or(MessageError::UnknownContext)?;
        let receivers: Vec<ContextId> = match target {
            Target::Extension(other) if *other != sender.extension => {
                return Err(MessageError::CrossExtension);
            }
            Target::Runtime | Target::Extension(_) => self
                .contexts
                .iter()
                .filter(|(id, receiver)| {
                    **id != from
                        && receiver.extension == sender.extension
                        && receiver.private == sender.private
                        && !matches!(receiver.kind, ContextKind::ContentScript { .. })
                })
                .map(|(id, _)| *id)
                .collect(),
            Target::Tab {
                tab,
                frame,
                document_epoch,
            } => {
                if matches!(sender.kind, ContextKind::ContentScript { .. }) {
                    return Err(MessageError::ContentToTab);
                }
                let mut stale = false;
                let found: Vec<ContextId> = self
                    .contexts
                    .iter()
                    .filter(|(_, receiver)| {
                        let ContextKind::ContentScript {
                            tab: t,
                            frame: f,
                            document_epoch: epoch,
                        } = receiver.kind
                        else {
                            return false;
                        };
                        if receiver.extension != sender.extension
                            || t != *tab
                            || frame.is_some_and(|frame| frame != f)
                        {
                            return false;
                        }
                        if document_epoch.is_some_and(|wanted| wanted != epoch) {
                            stale = true;
                            return false;
                        }
                        true
                    })
                    .map(|(id, _)| *id)
                    .collect();
                if found.is_empty() && stale {
                    return Err(MessageError::StaleDocument);
                }
                found
            }
        };
        if receivers.is_empty() {
            return Err(MessageError::NoReceiver);
        }
        Ok(receivers)
    }

    /// Send a one-time message. Returns the contexts it was queued for.
    pub fn send(
        &mut self,
        from: ContextId,
        target: &Target,
        payload: &str,
    ) -> Result<Vec<ContextId>, MessageError> {
        check_payload(payload)?;
        let receivers = self.receivers(from, target)?;
        if receivers.iter().any(|id| {
            self.queues
                .get(id)
                .is_some_and(|q| q.len() >= MAX_QUEUED_MESSAGES)
        }) {
            return Err(MessageError::Busy);
        }
        let sender = self.contexts[&from].clone();
        for id in &receivers {
            if let Some(queue) = self.queues.get_mut(id) {
                queue.push_back(PortEvent::Message(Delivery {
                    to: *id,
                    sender: sender.clone(),
                    payload: payload.to_owned(),
                    port: None,
                }));
            }
        }
        Ok(receivers)
    }

    /// Open a port (`runtime.connect`/`tabs.connect`) to the first
    /// receiver of `target`.
    pub fn connect(
        &mut self,
        from: ContextId,
        target: &Target,
        name: &str,
    ) -> Result<PortId, MessageError> {
        if name.len() > 1024 {
            return Err(MessageError::InvalidPayload);
        }
        let receivers = self.receivers(from, target)?;
        let to = receivers[0];
        let open = |ports: &BTreeMap<PortId, Port>, id: ContextId| {
            ports
                .values()
                .filter(|port| port.ends.contains(&id))
                .count()
        };
        if open(&self.ports, from) >= MAX_PORTS_PER_CONTEXT
            || open(&self.ports, to) >= MAX_PORTS_PER_CONTEXT
        {
            return Err(MessageError::Busy);
        }
        self.next_port += 1;
        let port = PortId(self.next_port);
        self.ports.insert(port, Port { ends: [from, to] });
        let sender = self.contexts[&from].clone();
        if let Some(queue) = self.queues.get_mut(&to) {
            queue.push_back(PortEvent::Connected {
                port,
                name: name.to_owned(),
                sender,
            });
        }
        Ok(port)
    }

    /// Post on a port from one of its ends.
    pub fn post(
        &mut self,
        from: ContextId,
        port: PortId,
        payload: &str,
    ) -> Result<(), MessageError> {
        check_payload(payload)?;
        let ends = self.ports.get(&port).ok_or(MessageError::BadPort)?.ends;
        let to = if ends[0] == from {
            ends[1]
        } else if ends[1] == from {
            ends[0]
        } else {
            return Err(MessageError::BadPort);
        };
        let sender = self
            .contexts
            .get(&from)
            .ok_or(MessageError::UnknownContext)?
            .clone();
        let queue = self.queues.get_mut(&to).ok_or(MessageError::BadPort)?;
        if queue.len() >= MAX_QUEUED_MESSAGES {
            return Err(MessageError::Busy);
        }
        queue.push_back(PortEvent::Message(Delivery {
            to,
            sender,
            payload: payload.to_owned(),
            port: Some(port),
        }));
        Ok(())
    }

    /// Close a port from one end; the other end gets `onDisconnect`.
    pub fn disconnect(&mut self, from: ContextId, port: PortId) -> Result<(), MessageError> {
        let ends = self.ports.get(&port).ok_or(MessageError::BadPort)?.ends;
        if !ends.contains(&from) {
            return Err(MessageError::BadPort);
        }
        self.ports.remove(&port);
        let other = if ends[0] == from { ends[1] } else { ends[0] };
        if let Some(queue) = self.queues.get_mut(&other) {
            queue.push_back(PortEvent::Disconnected(port));
        }
        Ok(())
    }

    fn disconnect_port(&mut self, port: PortId) {
        if let Some(Port { ends }) = self.ports.remove(&port) {
            for end in ends {
                if let Some(queue) = self.queues.get_mut(&end) {
                    queue.push_back(PortEvent::Disconnected(port));
                }
            }
        }
    }

    /// Take the events queued for `context`, oldest first.
    pub fn take(&mut self, context: ContextId) -> Vec<PortEvent> {
        self.queues
            .get_mut(&context)
            .map(|queue| queue.drain(..).collect())
            .unwrap_or_default()
    }

    /// How many ports are open.
    pub fn port_count(&self) -> usize {
        self.ports.len()
    }
}
