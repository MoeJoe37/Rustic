//! MV2 `webRequest` and `webRequestBlocking` (EXT-06).
//!
//! Listeners register for an event with a URL/type filter and options.
//! The hub decides which listeners see a request (each needs `webRequest`,
//! a host permission for the request URL, and a private-session grant for
//! private requests; browser-internal requests and other extensions'
//! resources are never shown), asks the blocking ones in a deterministic
//! order, and merges their answers:
//!
//! 1. A cancel from any listener wins.
//! 2. Of several redirects, the one from the most recently installed
//!    extension wins (the others are reported as conflicts).
//! 3. Header changes apply oldest-installed first, so the newest
//!    extension's value for a header wins; protected headers are ignored.
//! 4. A listener that fails or misses its deadline follows its failure
//!    policy: `Continue` (default) or `Cancel` (fail closed). A timeout never
//!    weakens a security policy: interception cannot grant authority.

use std::fmt;
use std::time::Duration;

use rustic_devtools::json::Value;
use rustic_net::fetch::Destination;
use rustic_net::intercept::{is_protected_request_header, is_protected_response_header};
use rustic_url::Url;

use crate::package::ExtensionId;
use crate::pattern::MatchPattern;
use crate::permissions::{ApiPermission, Grant};

/// Default deadline for one blocking listener.
pub const DEFAULT_BLOCKING_DEADLINE: Duration = Duration::from_millis(500);
/// Most listeners one extension may register.
pub const MAX_LISTENERS_PER_EXTENSION: usize = 512;
/// Most header fields a blocking response may set.
pub const MAX_HEADERS: usize = 256;

/// `webRequest.ResourceType`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ResourceType {
    /// A top-level document.
    MainFrame,
    /// A nested document.
    SubFrame,
    /// A style sheet.
    Stylesheet,
    /// A script.
    Script,
    /// An image.
    Image,
    /// A font.
    Font,
    /// A plugin object.
    Object,
    /// `fetch()` and `XMLHttpRequest`.
    XmlHttpRequest,
    /// A beacon or hyperlink audit.
    Ping,
    /// A CSP violation report.
    CspReport,
    /// Audio or video.
    Media,
    /// A WebSocket handshake.
    WebSocket,
    /// Anything else.
    Other,
}

impl ResourceType {
    /// The API name.
    pub fn name(self) -> &'static str {
        match self {
            Self::MainFrame => "main_frame",
            Self::SubFrame => "sub_frame",
            Self::Stylesheet => "stylesheet",
            Self::Script => "script",
            Self::Image => "image",
            Self::Font => "font",
            Self::Object => "object",
            Self::XmlHttpRequest => "xmlhttprequest",
            Self::Ping => "ping",
            Self::CspReport => "csp_report",
            Self::Media => "media",
            Self::WebSocket => "websocket",
            Self::Other => "other",
        }
    }

    /// The type an API name names.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "main_frame" => Self::MainFrame,
            "sub_frame" => Self::SubFrame,
            "stylesheet" => Self::Stylesheet,
            "script" => Self::Script,
            "image" => Self::Image,
            "font" => Self::Font,
            "object" => Self::Object,
            "xmlhttprequest" => Self::XmlHttpRequest,
            "ping" => Self::Ping,
            "csp_report" => Self::CspReport,
            "media" => Self::Media,
            "websocket" => Self::WebSocket,
            "other" => Self::Other,
            _ => return None,
        })
    }

    /// The type of a fetch with this destination.
    pub fn from_destination(destination: Destination, navigation: bool) -> Self {
        match destination {
            Destination::Document if navigation => Self::MainFrame,
            Destination::Iframe => Self::SubFrame,
            Destination::Document => Self::MainFrame,
            Destination::Style => Self::Stylesheet,
            Destination::Script
            | Destination::Worker
            | Destination::SharedWorker
            | Destination::ServiceWorker => Self::Script,
            Destination::Image => Self::Image,
            Destination::Font => Self::Font,
            Destination::Audio | Destination::Video | Destination::Track => Self::Media,
            Destination::Ping => Self::Ping,
            Destination::Empty => Self::XmlHttpRequest,
            Destination::WebSocket => Self::WebSocket,
        }
    }
}

/// The request events.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Event {
    /// Before the request is sent (may cancel or redirect).
    BeforeRequest,
    /// Before headers are sent (may change request headers).
    BeforeSendHeaders,
    /// Headers were sent.
    SendHeaders,
    /// Response headers arrived (may cancel, redirect or change them).
    HeadersReceived,
    /// The server asked for credentials (may answer).
    AuthRequired,
    /// A redirect is about to be followed.
    BeforeRedirect,
    /// The body started arriving.
    ResponseStarted,
    /// The request finished.
    Completed,
    /// The request failed.
    ErrorOccurred,
}

impl Event {
    /// The API name (`onBeforeRequest`…).
    pub fn name(self) -> &'static str {
        match self {
            Self::BeforeRequest => "onBeforeRequest",
            Self::BeforeSendHeaders => "onBeforeSendHeaders",
            Self::SendHeaders => "onSendHeaders",
            Self::HeadersReceived => "onHeadersReceived",
            Self::AuthRequired => "onAuthRequired",
            Self::BeforeRedirect => "onBeforeRedirect",
            Self::ResponseStarted => "onResponseStarted",
            Self::Completed => "onCompleted",
            Self::ErrorOccurred => "onErrorOccurred",
        }
    }

    /// The event an API name names.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "onBeforeRequest" => Self::BeforeRequest,
            "onBeforeSendHeaders" => Self::BeforeSendHeaders,
            "onSendHeaders" => Self::SendHeaders,
            "onHeadersReceived" => Self::HeadersReceived,
            "onAuthRequired" => Self::AuthRequired,
            "onBeforeRedirect" => Self::BeforeRedirect,
            "onResponseStarted" => Self::ResponseStarted,
            "onCompleted" => Self::Completed,
            "onErrorOccurred" => Self::ErrorOccurred,
            _ => return None,
        })
    }

    /// Whether listeners for this event may block.
    pub fn can_block(self) -> bool {
        matches!(
            self,
            Self::BeforeRequest
                | Self::BeforeSendHeaders
                | Self::HeadersReceived
                | Self::AuthRequired
        )
    }
}

/// What a listener does when it cannot answer in time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FailurePolicy {
    /// Let the request continue unchanged.
    #[default]
    Continue,
    /// Cancel the request (fail closed).
    Cancel,
}

/// `webRequest.RequestFilter`.
#[derive(Clone, Debug, Default)]
pub struct RequestFilter {
    /// URL patterns; a request must match one.
    pub urls: Vec<MatchPattern>,
    /// Resource types, or every type.
    pub types: Option<Vec<ResourceType>>,
    /// Only this tab.
    pub tab_id: Option<u64>,
}

impl RequestFilter {
    /// Parse a filter object.
    pub fn from_json(value: &Value) -> Result<Self, WebRequestError> {
        let urls = value
            .get("urls")
            .and_then(Value::as_array)
            .ok_or(WebRequestError::InvalidFilter)?
            .iter()
            .map(|url| {
                url.as_str()
                    .and_then(|text| MatchPattern::parse(text).ok())
                    .ok_or(WebRequestError::InvalidFilter)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if urls.is_empty() {
            return Err(WebRequestError::InvalidFilter);
        }
        let types = match value.get("types") {
            None => None,
            Some(types) => Some(
                types
                    .as_array()
                    .ok_or(WebRequestError::InvalidFilter)?
                    .iter()
                    .map(|name| {
                        name.as_str()
                            .and_then(ResourceType::from_name)
                            .ok_or(WebRequestError::InvalidFilter)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        };
        let tab_id = match value.get("tabId") {
            None => None,
            Some(tab) => Some(tab.as_u64().ok_or(WebRequestError::InvalidFilter)?),
        };
        Ok(Self {
            urls,
            types,
            tab_id,
        })
    }

    fn matches(&self, details: &RequestDetails) -> bool {
        self.urls
            .iter()
            .any(|pattern| pattern.matches(&details.url))
            && self
                .types
                .as_ref()
                .is_none_or(|types| types.contains(&details.resource_type))
            && self.tab_id.is_none_or(|tab| details.tab_id == Some(tab))
    }
}

/// A listener ID.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ListenerId(pub u64);

/// A registered listener.
#[derive(Clone, Debug)]
pub struct Listener {
    /// Its ID.
    pub id: ListenerId,
    /// The extension.
    pub extension: ExtensionId,
    /// The event.
    pub event: Event,
    /// The filter.
    pub filter: RequestFilter,
    /// Whether it blocks.
    pub blocking: bool,
    /// Whether it sees request or response headers.
    pub headers: bool,
    /// What happens if it misses its deadline or throws.
    pub failure: FailurePolicy,
    /// Its deadline.
    pub deadline: Duration,
}

/// The details of a request event.
#[derive(Clone, Debug)]
pub struct RequestDetails {
    /// A stable ID across this request's events.
    pub request_id: u64,
    /// The URL of this hop.
    pub url: Url,
    /// The method.
    pub method: String,
    /// The resource type.
    pub resource_type: ResourceType,
    /// The tab, or `None` for requests outside tabs.
    pub tab_id: Option<u64>,
    /// The frame (0 is the top frame).
    pub frame_id: u64,
    /// The initiator origin (serialized), if any.
    pub initiator: Option<String>,
    /// Whether the request belongs to a private session.
    pub private: bool,
    /// Whether the browser itself made the request (updates, list
    /// downloads, safe-browsing): never shown to extensions.
    pub browser_internal: bool,
    /// The frame document's navigation epoch, so stale answers can be
    /// recognized.
    pub document_epoch: u64,
    /// Request or response header fields, for header events.
    pub headers: Vec<(String, String)>,
    /// The response status, for response events.
    pub status_code: Option<u16>,
    /// The redirect target, for `onBeforeRedirect`.
    pub redirect_url: Option<Url>,
}

impl RequestDetails {
    /// The details as the JSON object listeners receive.
    pub fn to_json(&self, event: Event, with_headers: bool) -> Value {
        let mut members = vec![
            (
                "requestId".to_owned(),
                Value::string(self.request_id.to_string()),
            ),
            ("url".to_owned(), Value::string(self.url.serialize())),
            ("method".to_owned(), Value::string(self.method.clone())),
            ("type".to_owned(), Value::string(self.resource_type.name())),
            (
                "tabId".to_owned(),
                self.tab_id
                    .map_or(Value::Number(-1.0), |tab| Value::Number(tab as f64)),
            ),
            ("frameId".to_owned(), Value::Number(self.frame_id as f64)),
            ("incognito".to_owned(), Value::Bool(self.private)),
        ];
        if let Some(initiator) = &self.initiator {
            members.push(("initiator".to_owned(), Value::string(initiator.clone())));
        }
        if let Some(status) = self.status_code {
            members.push(("statusCode".to_owned(), Value::Number(f64::from(status))));
        }
        if let Some(url) = &self.redirect_url {
            members.push(("redirectUrl".to_owned(), Value::string(url.serialize())));
        }
        if with_headers {
            let key = match event {
                Event::HeadersReceived
                | Event::AuthRequired
                | Event::BeforeRedirect
                | Event::ResponseStarted
                | Event::Completed => "responseHeaders",
                _ => "requestHeaders",
            };
            members.push((key.to_owned(), headers_json(&self.headers)));
        }
        Value::Object(members)
    }
}

fn headers_json(headers: &[(String, String)]) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(name, value)| {
                Value::object([
                    ("name", Value::string(name.clone())),
                    ("value", Value::string(value.clone())),
                ])
            })
            .collect(),
    )
}

/// `webRequest.BlockingResponse`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BlockingResponse {
    /// Cancel the request.
    pub cancel: bool,
    /// Redirect it.
    pub redirect_url: Option<String>,
    /// Replace the request headers.
    pub request_headers: Option<Vec<(String, String)>>,
    /// Replace the response headers.
    pub response_headers: Option<Vec<(String, String)>>,
    /// Answer an authentication challenge.
    pub auth_credentials: Option<(String, String)>,
}

impl BlockingResponse {
    /// Parse a listener's return value (`undefined` is no change).
    pub fn from_json(value: &Value) -> Result<Self, WebRequestError> {
        if matches!(value, Value::Null) {
            return Ok(Self::default());
        }
        if !matches!(value, Value::Object(_)) {
            return Err(WebRequestError::InvalidResponse);
        }
        let headers = |key: &str| -> Result<Option<Vec<(String, String)>>, WebRequestError> {
            let Some(list) = value.get(key) else {
                return Ok(None);
            };
            let list = list.as_array().ok_or(WebRequestError::InvalidResponse)?;
            if list.len() > MAX_HEADERS {
                return Err(WebRequestError::InvalidResponse);
            }
            list.iter()
                .map(|header| {
                    let name = header.get("name").and_then(Value::as_str);
                    let value = header.get("value").and_then(Value::as_str);
                    match (name, value) {
                        (Some(name), Some(value))
                            if rustic_net::is_token(name.as_bytes())
                                && rustic_net::is_valid_header_value(value.as_bytes()) =>
                        {
                            Ok((name.to_owned(), value.to_owned()))
                        }
                        _ => Err(WebRequestError::InvalidResponse),
                    }
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some)
        };
        Ok(Self {
            cancel: value
                .get("cancel")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            redirect_url: match value.get("redirectUrl") {
                None => None,
                Some(url) => Some(
                    url.as_str()
                        .ok_or(WebRequestError::InvalidResponse)?
                        .to_owned(),
                ),
            },
            request_headers: headers("requestHeaders")?,
            response_headers: headers("responseHeaders")?,
            auth_credentials: value.get("authCredentials").and_then(|credentials| {
                Some((
                    credentials.get("username")?.as_str()?.to_owned(),
                    credentials.get("password")?.as_str()?.to_owned(),
                ))
            }),
        })
    }
}

/// Why a listener call failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallbackError {
    /// It did not answer before its deadline.
    Timeout,
    /// It threw, or its background could not run.
    Failed,
}

/// Why a registration or answer was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebRequestError {
    /// The extension lacks `webRequest`.
    NoPermission,
    /// A blocking listener without `webRequestBlocking`.
    NoBlockingPermission,
    /// The event cannot block.
    NotBlockable,
    /// An invalid filter.
    InvalidFilter,
    /// An invalid blocking response.
    InvalidResponse,
    /// Too many listeners.
    TooManyListeners,
}

impl fmt::Display for WebRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NoPermission => "the webRequest permission is required",
            Self::NoBlockingPermission => "the webRequestBlocking permission is required",
            Self::NotBlockable => "this event cannot block",
            Self::InvalidFilter => "invalid request filter",
            Self::InvalidResponse => "invalid blocking response",
            Self::TooManyListeners => "too many request listeners",
        })
    }
}

impl std::error::Error for WebRequestError {}

/// The merged outcome of the blocking listeners.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Decision {
    /// Cancel the request.
    pub cancel: bool,
    /// Redirect to this URL.
    pub redirect: Option<Url>,
    /// Redirect to this extension's packaged resource (extension, path).
    pub resource: Option<(ExtensionId, String)>,
    /// The request headers to send instead.
    pub request_headers: Option<Vec<(String, String)>>,
    /// The response headers to deliver instead.
    pub response_headers: Option<Vec<(String, String)>>,
    /// Credentials to answer a challenge.
    pub auth_credentials: Option<(String, String)>,
    /// What was ignored and why (developer diagnostics).
    pub notes: Vec<String>,
}

/// Where an extension is in the install order and what it may do.
pub trait GrantLookup {
    /// The extension's grant, if it is installed and enabled.
    fn grant(&self, extension: &ExtensionId) -> Option<&Grant>;
    /// The extension's install sequence number (higher is newer).
    fn install_order(&self, extension: &ExtensionId) -> u64;
    /// Whether `path` is a web-accessible resource of `extension`.
    fn web_accessible(&self, extension: &ExtensionId, path: &str) -> bool;
}

/// The listener registry.
#[derive(Clone, Debug, Default)]
pub struct WebRequestHub {
    listeners: Vec<Listener>,
    next: u64,
}

impl WebRequestHub {
    /// Register a listener (`addListener(callback, filter, extraInfoSpec)`).
    pub fn add_listener(
        &mut self,
        extension: &ExtensionId,
        grant: &Grant,
        event: Event,
        filter: RequestFilter,
        extra_info: &[&str],
    ) -> Result<ListenerId, WebRequestError> {
        if !grant.has(ApiPermission::WebRequest) {
            return Err(WebRequestError::NoPermission);
        }
        let blocking = extra_info.contains(&"blocking");
        if blocking && !event.can_block() {
            return Err(WebRequestError::NotBlockable);
        }
        if blocking && !grant.has(ApiPermission::WebRequestBlocking) {
            return Err(WebRequestError::NoBlockingPermission);
        }
        if self
            .listeners
            .iter()
            .filter(|listener| listener.extension == *extension)
            .count()
            >= MAX_LISTENERS_PER_EXTENSION
        {
            return Err(WebRequestError::TooManyListeners);
        }
        self.next += 1;
        let id = ListenerId(self.next);
        self.listeners.push(Listener {
            id,
            extension: extension.clone(),
            event,
            filter,
            blocking,
            headers: extra_info
                .iter()
                .any(|info| matches!(*info, "requestHeaders" | "responseHeaders")),
            failure: if extra_info.contains(&"rusticFailClosed") {
                FailurePolicy::Cancel
            } else {
                FailurePolicy::Continue
            },
            deadline: DEFAULT_BLOCKING_DEADLINE,
        });
        Ok(id)
    }

    /// Remove one listener.
    pub fn remove_listener(&mut self, id: ListenerId) -> bool {
        let before = self.listeners.len();
        self.listeners.retain(|listener| listener.id != id);
        before != self.listeners.len()
    }

    /// Remove every listener of an extension (unload, disable, revocation).
    pub fn remove_extension(&mut self, extension: &ExtensionId) {
        self.listeners
            .retain(|listener| listener.extension != *extension);
    }

    /// Every listener.
    pub fn listeners(&self) -> &[Listener] {
        &self.listeners
    }

    /// The listeners that see `details` for `event`, checked against the
    /// live grants, blocking ones in install order (oldest first).
    pub fn audience<'a>(
        &'a self,
        event: Event,
        details: &RequestDetails,
        grants: &dyn GrantLookup,
    ) -> Vec<&'a Listener> {
        if details.browser_internal || details.url.scheme() == "rustic-extension" {
            return Vec::new();
        }
        let mut audience: Vec<&Listener> = self
            .listeners
            .iter()
            .filter(|listener| listener.event == event && listener.filter.matches(details))
            .filter(|listener| {
                let Some(grant) = grants.grant(&listener.extension) else {
                    return false;
                };
                grant.has(ApiPermission::WebRequest)
                    && (!listener.blocking || grant.has(ApiPermission::WebRequestBlocking))
                    && grant.allows_url(&details.url, details.tab_id)
                    && (!details.private || grant.private_allowed())
            })
            .collect();
        audience.sort_by_key(|listener| (grants.install_order(&listener.extension), listener.id));
        audience
    }

    /// Run `event` for `details`: call each blocking listener through
    /// `call` (which enforces the listener's deadline) and merge the
    /// answers. Non-blocking listeners are passed to `notify`.
    pub fn dispatch(
        &self,
        event: Event,
        details: &RequestDetails,
        grants: &dyn GrantLookup,
        call: &mut dyn FnMut(&Listener, &Value) -> Result<Value, CallbackError>,
        notify: &mut dyn FnMut(&Listener, &Value),
    ) -> Decision {
        let mut decision = Decision::default();
        let mut redirect_order = 0;
        for listener in self.audience(event, details, grants) {
            let json = details.to_json(event, listener.headers);
            if !listener.blocking {
                notify(listener, &json);
                continue;
            }
            let answer = match call(listener, &json) {
                Ok(value) => BlockingResponse::from_json(&value),
                Err(error) => {
                    decision.notes.push(format!(
                        "{}: {} listener {}",
                        listener.extension,
                        event.name(),
                        match error {
                            CallbackError::Timeout => "missed its deadline",
                            CallbackError::Failed => "failed",
                        }
                    ));
                    if listener.failure == FailurePolicy::Cancel {
                        decision.cancel = true;
                    }
                    continue;
                }
            };
            let Ok(answer) = answer else {
                decision.notes.push(format!(
                    "{}: invalid blocking response ignored",
                    listener.extension
                ));
                continue;
            };
            if answer.cancel {
                decision.cancel = true;
            }
            if let Some(target) = answer.redirect_url {
                if event == Event::BeforeRequest || event == Event::HeadersReceived {
                    let order = grants.install_order(&listener.extension);
                    match resolve_redirect(&target, &listener.extension, &details.url, grants) {
                        Some(resolved) if order >= redirect_order => {
                            if decision.redirect.is_some() || decision.resource.is_some() {
                                decision.notes.push(format!(
                                    "redirect conflict: {} wins",
                                    listener.extension
                                ));
                            }
                            redirect_order = order;
                            match resolved {
                                Redirect::Url(url) => {
                                    decision.redirect = Some(url);
                                    decision.resource = None;
                                }
                                Redirect::Resource(path) => {
                                    decision.resource = Some((listener.extension.clone(), path));
                                    decision.redirect = None;
                                }
                            }
                        }
                        Some(_) => decision
                            .notes
                            .push(format!("redirect conflict: {} loses", listener.extension)),
                        None => decision
                            .notes
                            .push(format!("{}: redirect target refused", listener.extension)),
                    }
                }
            }
            if let Some(headers) = answer.request_headers {
                if event == Event::BeforeSendHeaders {
                    decision.request_headers = Some(merge_header_list(
                        decision
                            .request_headers
                            .as_deref()
                            .unwrap_or(&details.headers),
                        &headers,
                        is_protected_request_header,
                        &mut decision.notes,
                    ));
                }
            }
            if let Some(headers) = answer.response_headers {
                if event == Event::HeadersReceived {
                    decision.response_headers = Some(merge_header_list(
                        decision
                            .response_headers
                            .as_deref()
                            .unwrap_or(&details.headers),
                        &headers,
                        is_protected_response_header,
                        &mut decision.notes,
                    ));
                }
            }
            if event == Event::AuthRequired && answer.auth_credentials.is_some() {
                decision.auth_credentials = answer.auth_credentials;
            }
        }
        if decision.cancel {
            decision.redirect = None;
            decision.resource = None;
        }
        decision
    }
}

enum Redirect {
    Url(Url),
    Resource(String),
}

/// A redirect target: http(s) and `data:` URLs (but never the request's
/// own URL, which would loop), or one of the extension's own
/// web-accessible resources.
fn resolve_redirect(
    target: &str,
    extension: &ExtensionId,
    current: &Url,
    grants: &dyn GrantLookup,
) -> Option<Redirect> {
    let url = Url::parse(target, None).ok()?;
    match url.scheme() {
        "http" | "https" if url != *current => Some(Redirect::Url(url)),
        "rustic-extension" => {
            let host = crate::pattern::host_of(&url);
            let path = url.pathname();
            let path = path.trim_start_matches('/');
            (host == extension.as_str() && grants.web_accessible(extension, path))
                .then(|| Redirect::Resource(path.to_owned()))
        }
        _ => None,
    }
}

/// Apply a listener's full header list over `current`: protected fields
/// keep their current values whatever the listener returned.
fn merge_header_list(
    current: &[(String, String)],
    replacement: &[(String, String)],
    protected: fn(&str) -> bool,
    notes: &mut Vec<String>,
) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = current
        .iter()
        .filter(|(name, _)| protected(name))
        .cloned()
        .collect();
    for (name, value) in replacement {
        if protected(name) {
            let unchanged = current
                .iter()
                .any(|(n, v)| n.eq_ignore_ascii_case(name) && v == value);
            if !unchanged {
                notes.push(format!("protected header {name} not changed"));
            }
            continue;
        }
        merged.push((name.clone(), value.clone()));
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_mapping_covers_worker_media_and_ping() {
        assert_eq!(
            ResourceType::from_destination(Destination::Audio, false),
            ResourceType::Media
        );
        assert_eq!(
            ResourceType::from_destination(Destination::Video, false),
            ResourceType::Media
        );
        assert_eq!(
            ResourceType::from_destination(Destination::Track, false),
            ResourceType::Media
        );
        assert_eq!(
            ResourceType::from_destination(Destination::Worker, false),
            ResourceType::Script
        );
        assert_eq!(
            ResourceType::from_destination(Destination::SharedWorker, false),
            ResourceType::Script
        );
        assert_eq!(
            ResourceType::from_destination(Destination::ServiceWorker, false),
            ResourceType::Script
        );
        assert_eq!(
            ResourceType::from_destination(Destination::Ping, false),
            ResourceType::Ping
        );
    }
}
