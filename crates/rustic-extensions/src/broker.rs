//! The network-broker side of extension request hooks (EXT-06, ADR 0102).
//!
//! [`ExtensionInterceptor`] is a [`RequestInterceptor`] for the fetcher's
//! thread. Extension listeners run on the extension host's thread (their
//! agents are not `Send`), so the interceptor sends each hop there and
//! waits at most its deadline for the merged decision. A missed deadline
//! continues the request unchanged: interception never grants authority,
//! and listeners that must fail closed say so in their own policy, which
//! the host applies within its own per-listener deadline before answering.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

use rustic_net::Headers;
use rustic_net::ResponseHead;
use rustic_net::intercept::{BeforeRequest, HeadersReceived, InterceptRequest, RequestInterceptor};
use rustic_url::Url;

use crate::host::{ContentScriptBundle, ExtensionHost, PopupView, ToolbarActionInfo};
use crate::package::ExtensionId;
use crate::web_request::{Event, RequestDetails, ResourceType};

/// Longest a fetch waits for the extension host to decide one hop.
pub const BROKER_DEADLINE: Duration = Duration::from_secs(1);

#[derive(Debug)]
enum BrokerCommand {
    WebRequest {
        event: Event,
        details: Box<RequestDetails>,
        reply: SyncSender<BrokerVerdict>,
    },
    ContentScripts {
        url: Url,
        tab: u64,
        top_frame: bool,
        private: bool,
        reply: SyncSender<Vec<ContentScriptBundle>>,
    },
    ToolbarActions {
        tab: u64,
        reply: SyncSender<Vec<ToolbarActionInfo>>,
    },
    ClickAction {
        id: ExtensionId,
        tab: u64,
        url: Url,
        reply: SyncSender<Result<Option<PopupView>, String>>,
    },
    ClosePopup {
        reply: SyncSender<bool>,
    },
    DocumentGone {
        tab: u64,
        frame: u64,
        reply: SyncSender<()>,
    },
}

/// One request for the extension host thread to serve.
#[derive(Debug)]
pub struct BrokerCall {
    command: BrokerCommand,
}

/// The host's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrokerVerdict {
    /// Continue unchanged.
    Continue,
    /// Cancel.
    Cancel,
    /// Redirect.
    Redirect(Url),
    /// Answer with a packaged resource.
    Substitute(String, Vec<u8>),
    /// Replace header fields.
    Headers(Vec<(String, String)>),
}

/// The fetcher-side interceptor and shell bridge to the extension host thread.
#[derive(Debug)]
pub struct ExtensionInterceptor {
    calls: Mutex<Sender<BrokerCall>>,
    deadline: Duration,
    next_request: std::sync::atomic::AtomicU64,
}

/// Make the interceptor and the receiving end the host serves.
pub fn channel_pair() -> (ExtensionInterceptor, Receiver<BrokerCall>) {
    let (sender, receiver) = channel();
    (
        ExtensionInterceptor {
            calls: Mutex::new(sender),
            deadline: BROKER_DEADLINE,
            next_request: std::sync::atomic::AtomicU64::new(1),
        },
        receiver,
    )
}

fn headers_list(headers: &Headers) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| (name.to_owned(), String::from_utf8_lossy(value).into_owned()))
        .collect()
}

fn to_headers(list: &[(String, String)]) -> Headers {
    let mut headers = Headers::new();
    for (name, value) in list {
        let _ = headers.append(name, value.as_bytes());
    }
    headers
}

impl ExtensionInterceptor {
    /// Change the deadline.
    pub fn set_deadline(&mut self, deadline: Duration) {
        self.deadline = deadline;
    }

    fn send(&self, command: BrokerCommand) -> bool {
        self.calls
            .lock()
            .map(|calls| calls.send(BrokerCall { command }).is_ok())
            .unwrap_or(false)
    }

    /// Matching content-script bundles for a document at `url`.
    pub fn content_scripts_for_document(
        &self,
        url: &Url,
        tab: u64,
        top_frame: bool,
        private: bool,
    ) -> Vec<ContentScriptBundle> {
        let (reply, answer) = sync_channel(1);
        if !self.send(BrokerCommand::ContentScripts {
            url: url.clone(),
            tab,
            top_frame,
            private,
            reply,
        }) {
            return Vec::new();
        }
        answer.recv_timeout(self.deadline).unwrap_or_default()
    }

    /// Toolbar action snapshots for `tab`.
    pub fn toolbar_actions(&self, tab: u64) -> Vec<ToolbarActionInfo> {
        let (reply, answer) = sync_channel(1);
        if !self.send(BrokerCommand::ToolbarActions { tab, reply }) {
            return Vec::new();
        }
        answer.recv_timeout(self.deadline).unwrap_or_default()
    }

    /// Click an extension's toolbar action, opening its popup if it has one.
    pub fn click_action_or_open_popup(
        &self,
        id: &ExtensionId,
        tab: u64,
        url: &Url,
    ) -> Result<Option<PopupView>, String> {
        let (reply, answer) = sync_channel(1);
        if !self.send(BrokerCommand::ClickAction {
            id: id.clone(),
            tab,
            url: url.clone(),
            reply,
        }) {
            return Err("extension host unavailable".to_owned());
        }
        answer
            .recv_timeout(self.deadline)
            .unwrap_or_else(|_| Err("extension host timed out".to_owned()))
    }

    /// Close any open extension popup.
    pub fn close_popup(&self) -> bool {
        let (reply, answer) = sync_channel(1);
        if !self.send(BrokerCommand::ClosePopup { reply }) {
            return false;
        }
        answer.recv_timeout(self.deadline).unwrap_or(false)
    }

    /// Notify the extension host that a frame's document navigated or closed.
    pub fn document_gone(&self, tab: u64, frame: u64) {
        let (reply, answer) = sync_channel(1);
        if self.send(BrokerCommand::DocumentGone { tab, frame, reply }) {
            let _ = answer.recv_timeout(self.deadline);
        }
    }

    fn ask(
        &self,
        event: Event,
        request: &InterceptRequest<'_>,
        response: Option<&ResponseHead>,
    ) -> BrokerVerdict {
        let details = RequestDetails {
            request_id: self
                .next_request
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            url: request.url.clone(),
            method: request.method.to_owned(),
            resource_type: ResourceType::from_destination(request.destination, request.navigation),
            tab_id: None,
            frame_id: 0,
            initiator: Some(request.initiator.serialize()).filter(|origin| origin != "null"),
            private: false,
            browser_internal: false,
            document_epoch: 0,
            headers: match response {
                Some(head) => headers_list(head.headers()),
                None => headers_list(request.headers),
            },
            status_code: response.map(ResponseHead::status),
            redirect_url: None,
        };
        let (reply, answer) = sync_channel(1);
        if !self.send(BrokerCommand::WebRequest {
            event,
            details: Box::new(details),
            reply,
        }) {
            return BrokerVerdict::Continue;
        }
        answer
            .recv_timeout(self.deadline)
            .unwrap_or(BrokerVerdict::Continue)
    }
}

impl RequestInterceptor for ExtensionInterceptor {
    fn before_request(&self, request: &InterceptRequest<'_>) -> BeforeRequest {
        match self.ask(Event::BeforeRequest, request, None) {
            BrokerVerdict::Continue => {}
            BrokerVerdict::Cancel => return BeforeRequest::Cancel,
            BrokerVerdict::Redirect(url) => return BeforeRequest::Redirect(url),
            BrokerVerdict::Substitute(content_type, body) => {
                return BeforeRequest::Substitute { content_type, body };
            }
            BrokerVerdict::Headers(_) => {}
        }
        match self.ask(Event::BeforeSendHeaders, request, None) {
            BrokerVerdict::Cancel => BeforeRequest::Cancel,
            BrokerVerdict::Headers(list) => BeforeRequest::SetHeaders(to_headers(&list)),
            _ => BeforeRequest::Continue,
        }
    }

    fn headers_received(
        &self,
        request: &InterceptRequest<'_>,
        head: &ResponseHead,
    ) -> HeadersReceived {
        match self.ask(Event::HeadersReceived, request, Some(head)) {
            BrokerVerdict::Cancel => HeadersReceived::Cancel,
            BrokerVerdict::Redirect(url) => HeadersReceived::Redirect(url),
            BrokerVerdict::Headers(list) => HeadersReceived::SetHeaders(to_headers(&list)),
            BrokerVerdict::Continue | BrokerVerdict::Substitute(..) => HeadersReceived::Continue,
        }
    }
}

impl ExtensionHost {
    /// Answer every waiting broker call, waiting up to `wait` for the first.
    /// Returns how many were answered.
    pub fn serve_broker(&mut self, calls: &Receiver<BrokerCall>, wait: Duration) -> usize {
        let mut served = 0;
        let mut next = calls.recv_timeout(wait).ok();
        while let Some(call) = next {
            match call.command {
                BrokerCommand::WebRequest {
                    event,
                    details,
                    reply,
                } => {
                    let decision = self.web_request(event, &details);
                    let verdict = if decision.cancel {
                        BrokerVerdict::Cancel
                    } else if let Some(url) = decision.redirect {
                        BrokerVerdict::Redirect(url)
                    } else if let Some((id, path)) = decision.resource {
                        match self.resource(&id, &path) {
                            Some((content_type, body)) => {
                                BrokerVerdict::Substitute(content_type, body)
                            }
                            None => BrokerVerdict::Continue,
                        }
                    } else if let Some(headers) =
                        decision.request_headers.or(decision.response_headers)
                    {
                        BrokerVerdict::Headers(headers)
                    } else {
                        BrokerVerdict::Continue
                    };
                    let _ = reply.send(verdict);
                }
                BrokerCommand::ContentScripts {
                    url,
                    tab,
                    top_frame,
                    private,
                    reply,
                } => {
                    let bundles = self.content_scripts_for_document(&url, tab, top_frame, private);
                    let _ = reply.send(bundles);
                }
                BrokerCommand::ToolbarActions { tab, reply } => {
                    let _ = reply.send(self.toolbar_actions(tab));
                }
                BrokerCommand::ClickAction {
                    id,
                    tab,
                    url,
                    reply,
                } => {
                    let result = self
                        .click_action_or_open_popup(&id, tab, &url)
                        .map_err(|error| error.to_string());
                    let _ = reply.send(result);
                }
                BrokerCommand::ClosePopup { reply } => {
                    let _ = reply.send(self.close_popup());
                }
                BrokerCommand::DocumentGone { tab, frame, reply } => {
                    self.document_gone(tab, frame);
                    let _ = reply.send(());
                }
            }
            served += 1;
            next = calls.try_recv().ok();
        }
        served
    }
}
