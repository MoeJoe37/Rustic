//! Broker request interception for content filtering and extensions (EXT-06,
//! BLK-04, ADR 0100).
//!
//! A [`RequestInterceptor`] sees every hop of a [`crate::fetch::Fetcher`]
//! fetch before anything is sent, the first hop and each redirect included,
//! and every response head before redirects or delivery. It can let the hop
//! continue, cancel it, redirect it (an internal redirect that counts toward
//! the redirect limit), answer it with a packaged body (a filter's redirect
//! resource), or replace request or response header fields.
//!
//! Interception never grants authority: a redirect target is still checked by
//! the client policy and the network policy, a substituted body is delivered
//! through the same CORS and resource-policy checks as a network response,
//! and header changes cannot add fields that Fetch forbids scripts to set
//! ([`is_protected_request_header`]).

use std::fmt;

use rustic_url::{Origin, Url};

use crate::fetch::Destination;
use crate::headers::Headers;
use crate::response::ResponseHead;

/// The facts about a hop that an interceptor can decide on.
#[derive(Clone, Copy, Debug)]
pub struct InterceptRequest<'a> {
    /// The URL this hop requests.
    pub url: &'a Url,
    /// The normalized method.
    pub method: &'a str,
    /// The request destination.
    pub destination: Destination,
    /// Whether this is a navigation (top-level or nested document).
    pub navigation: bool,
    /// The origin that started the request (its client's origin).
    pub initiator: &'a Origin,
    /// Whether the URL is on another site than the initiator (registrable
    /// domains differ); `false` for a browser-initiated navigation.
    pub third_party: bool,
    /// How many redirects (network or internal) came before this hop.
    pub redirect_count: usize,
    /// The request header fields the client set for this hop.
    pub headers: &'a Headers,
}

/// What happens to a hop before it is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeforeRequest {
    /// Send the hop unchanged.
    Continue,
    /// Fail the fetch with [`crate::fetch::NetworkError::BlockedByClient`].
    Cancel,
    /// Request this URL instead (an internal redirect).
    Redirect(Url),
    /// Answer with this body and `Content-Type` without contacting the
    /// network (a packaged redirect resource).
    Substitute {
        /// The `Content-Type` value of the answer.
        content_type: String,
        /// The body.
        body: Vec<u8>,
    },
    /// Send the hop with these request header fields instead.
    SetHeaders(Headers),
}

/// What happens to a response head before redirects or delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadersReceived {
    /// Deliver the head unchanged.
    Continue,
    /// Fail the fetch with [`crate::fetch::NetworkError::BlockedByClient`].
    Cancel,
    /// Request this URL instead (an internal redirect).
    Redirect(Url),
    /// Deliver the head with these header fields instead.
    SetHeaders(Headers),
}

/// A policy consulted on every hop of every fetch of a fetcher.
///
/// Implementations run in the network broker and must be bounded: they are
/// called on the fetch's thread before the hop is sent.
pub trait RequestInterceptor: Send + Sync {
    /// Decide on a hop before it is sent.
    fn before_request(&self, request: &InterceptRequest<'_>) -> BeforeRequest;

    /// Decide on a response head. The default continues.
    fn headers_received(
        &self,
        _request: &InterceptRequest<'_>,
        _head: &ResponseHead,
    ) -> HeadersReceived {
        HeadersReceived::Continue
    }

    /// A fetch that this interceptor saw ended (delivered or failed).
    fn completed(&self, _request: &InterceptRequest<'_>, _outcome: Completion) {}
}

/// How a fetch ended, for an interceptor's completion and error events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    /// A response with this status was delivered.
    Delivered(u16),
    /// The fetch failed.
    Failed,
}

impl fmt::Debug for dyn RequestInterceptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RequestInterceptor")
    }
}

/// Request header fields that interception may not add, change or remove:
/// Fetch's forbidden request-header names (Fetch §2.2.2), whose values the
/// fetcher and transport own. `Cookie` and `Referer` are among them, so an
/// extension cannot forge credentials or a referrer for another site.
pub fn is_protected_request_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("proxy-")
        || name.starts_with("sec-")
        || matches!(
            name.as_str(),
            "accept-charset"
                | "accept-encoding"
                | "access-control-request-headers"
                | "access-control-request-method"
                | "connection"
                | "content-length"
                | "cookie"
                | "cookie2"
                | "date"
                | "dnt"
                | "expect"
                | "host"
                | "keep-alive"
                | "origin"
                | "referer"
                | "set-cookie"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "via"
        )
}

/// Response header fields that interception may not add, change or remove:
/// the ones that carry credentials or framing (`Set-Cookie`, the body
/// framing fields) and the CORS grants, so a filter cannot widen what a
/// page may read. Security headers such as `Content-Security-Policy` may be
/// added (filters tighten pages with them).
pub fn is_protected_response_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("access-control-")
        || matches!(
            name.as_str(),
            "set-cookie" | "set-cookie2" | "content-length" | "transfer-encoding" | "connection"
        )
}

/// Replace `current`'s fields with `replacement`'s except protected ones,
/// which keep their current values. Used by the fetcher for both directions.
pub(crate) fn merge_headers(
    current: &Headers,
    replacement: &Headers,
    protected: fn(&str) -> bool,
) -> Headers {
    let mut merged = Headers::new();
    for (name, value) in current.iter() {
        if protected(name) {
            // The current fields are already valid.
            let _ = merged.append(name, value);
        }
    }
    for (name, value) in replacement.iter() {
        if !protected(name) {
            let _ = merged.append(name, value);
        }
    }
    merged
}

/// The response head for a substituted body.
pub(crate) fn substitute_head(content_type: &str) -> ResponseHead {
    let mut headers = Headers::new();
    let content_type = if crate::headers::is_valid_value(content_type.as_bytes()) {
        content_type
    } else {
        "application/octet-stream"
    };
    let _ = headers.append("Content-Type", content_type.as_bytes());
    // Packaged resources are public data, as an extension's web-accessible
    // resources are; credentialed CORS requests still fail the CORS check.
    let _ = headers.append("Access-Control-Allow-Origin", b"*");
    ResponseHead::from_parts(crate::HttpVersion::Http11, 200, b"OK".to_vec(), headers)
        .expect("a fixed valid head")
}

/// Several interceptors consulted in order, for the built-in content
/// blocker followed by extensions (ADR 0100): every member sees every hop;
/// a cancel from any member wins; otherwise the first redirect or
/// substitution wins, in member order; header replacements apply in
/// member order, each to the previous result. The completion event goes to
/// every member.
#[derive(Default)]
pub struct InterceptorChain {
    members: Vec<std::sync::Arc<dyn RequestInterceptor>>,
}

impl fmt::Debug for InterceptorChain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InterceptorChain")
            .field("members", &self.members.len())
            .finish()
    }
}

impl InterceptorChain {
    /// A chain of `members`, consulted in order.
    pub fn new(members: Vec<std::sync::Arc<dyn RequestInterceptor>>) -> Self {
        Self { members }
    }

    /// Add a member at the end.
    pub fn push(&mut self, member: std::sync::Arc<dyn RequestInterceptor>) {
        self.members.push(member);
    }
}

impl RequestInterceptor for InterceptorChain {
    fn before_request(&self, request: &InterceptRequest<'_>) -> BeforeRequest {
        let mut chosen: Option<BeforeRequest> = None;
        let mut headers: Option<Headers> = None;
        let mut cancelled = false;
        for member in &self.members {
            let current = InterceptRequest {
                headers: headers.as_ref().unwrap_or(request.headers),
                ..*request
            };
            match member.before_request(&current) {
                BeforeRequest::Cancel => cancelled = true,
                BeforeRequest::Continue => {}
                BeforeRequest::SetHeaders(replacement) => {
                    let merged =
                        merge_headers(current.headers, &replacement, is_protected_request_header);
                    headers = Some(merged);
                }
                verdict => {
                    chosen.get_or_insert(verdict);
                }
            }
        }
        if cancelled {
            return BeforeRequest::Cancel;
        }
        match (chosen, headers) {
            (Some(verdict), _) => verdict,
            (None, Some(headers)) => BeforeRequest::SetHeaders(headers),
            (None, None) => BeforeRequest::Continue,
        }
    }

    fn headers_received(
        &self,
        request: &InterceptRequest<'_>,
        head: &ResponseHead,
    ) -> HeadersReceived {
        let mut chosen: Option<HeadersReceived> = None;
        let mut headers: Option<Headers> = None;
        let mut cancelled = false;
        for member in &self.members {
            let verdict = match &headers {
                Some(current) => {
                    let replaced = ResponseHead::from_parts(
                        head.version(),
                        head.status(),
                        head.reason().to_vec(),
                        current.clone(),
                    );
                    match replaced {
                        Ok(replaced) => member.headers_received(request, &replaced),
                        Err(_) => member.headers_received(request, head),
                    }
                }
                None => member.headers_received(request, head),
            };
            match verdict {
                HeadersReceived::Cancel => cancelled = true,
                HeadersReceived::Continue => {}
                HeadersReceived::SetHeaders(replacement) => {
                    let current = headers.as_ref().unwrap_or(head.headers());
                    headers = Some(merge_headers(
                        current,
                        &replacement,
                        is_protected_response_header,
                    ));
                }
                verdict => {
                    chosen.get_or_insert(verdict);
                }
            }
        }
        if cancelled {
            return HeadersReceived::Cancel;
        }
        match (chosen, headers) {
            (Some(verdict), _) => verdict,
            (None, Some(headers)) => HeadersReceived::SetHeaders(headers),
            (None, None) => HeadersReceived::Continue,
        }
    }

    fn completed(&self, request: &InterceptRequest<'_>, outcome: Completion) {
        for member in &self.members {
            member.completed(request, outcome);
        }
    }
}
