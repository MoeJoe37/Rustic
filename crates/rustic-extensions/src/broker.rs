//! The network-broker side of extension request hooks (EXT-06, ADR 0096).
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

use crate::host::ExtensionHost;
use crate::web_request::{Event, RequestDetails, ResourceType};

/// Longest a fetch waits for the extension host to decide one hop.
pub const BROKER_DEADLINE: Duration = Duration::from_secs(1);

/// One hop for the extension host to decide.
#[derive(Debug)]
pub struct BrokerCall {
    event: Event,
    details: RequestDetails,
    reply: SyncSender<BrokerVerdict>,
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

/// The fetcher-side interceptor.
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
        let sent = self
            .calls
            .lock()
            .map(|calls| {
                calls
                    .send(BrokerCall {
                        event,
                        details,
                        reply,
                    })
                    .is_ok()
            })
            .unwrap_or(false);
        if !sent {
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
            let decision = self.web_request(call.event, &call.details);
            let verdict = if decision.cancel {
                BrokerVerdict::Cancel
            } else if let Some(url) = decision.redirect {
                BrokerVerdict::Redirect(url)
            } else if let Some((id, path)) = decision.resource {
                match self.resource(&id, &path) {
                    Some((content_type, body)) => BrokerVerdict::Substitute(content_type, body),
                    None => BrokerVerdict::Continue,
                }
            } else if let Some(headers) = decision.request_headers.or(decision.response_headers) {
                BrokerVerdict::Headers(headers)
            } else {
                BrokerVerdict::Continue
            };
            let _ = call.reply.send(verdict);
            served += 1;
            next = calls.try_recv().ok();
        }
        served
    }
}
