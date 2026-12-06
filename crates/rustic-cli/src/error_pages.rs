//! Page-level error classification and trusted HTML error views
//! (`resilience.errors_named`, `web.errors`).
//!
//! Structured engine and network failures are classified into specific
//! [`PageErrorKind`] and [`NetworkErrorPageKind`] variants with stable error
//! codes, real human-readable causes (never collapsed into an opaque IPC
//! protocol error), diagnostic hints, and an interactive Retry control. All
//! untrusted text (URLs, error details) is strictly HTML-escaped and rendered
//! with a CSP-safe, script-free trusted document.

use std::fmt::Write as _;
use std::io::ErrorKind;

use rustic_harness::tokens::{Role, Theme, metrics};
use rustic_net::TransportError;
use rustic_net::fetch::NetworkError;
use rustic_net::navigation::NavigationError;

use crate::loader::LoadError;
use crate::network::NetworkLoadError;

/// Prefix of the bounded renderer-to-broker error envelope carried inside
/// `RendererMessage::Done::output` when a renderer exits with a structured
/// [`LoadError`].
const ERROR_ENVELOPE_PREFIX: &[u8] = b"\x00RUSTIC_ERR_V1\n";

/// Maximum encoded bytes for a renderer error envelope across IPC.
const MAX_ENVELOPE_BYTES: usize = 4096;

/// Maximum UTF-8 bytes kept for a single cause line in the envelope.
const MAX_CAUSE_BYTES: usize = 2048;

const ERROR_MARGIN: f64 = 48.0;
const ERROR_MAX_CONTENT: f64 = 680.0;
const RETRY_TOP: f64 = 160.0;
const RETRY_WIDTH: f64 = 112.0;
const RETRY_HEIGHT: f64 = 34.0;

/// Specific network failure categories that receive dedicated error pages
/// (`web.errors`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkErrorPageKind {
    /// DNS name resolution failed (`ERR_NAME_NOT_RESOLVED`).
    DnsNotFound,
    /// TLS certificate verification or handshake failed (`ERR_CERT_INVALID`).
    /// Rustic never offers a silent certificate bypass.
    TlsCertificate,
    /// Browser is offline or the network is unreachable (`ERR_INTERNET_DISCONNECTED`).
    Offline,
    /// Connecting or waiting for response headers/body timed out (`ERR_TIMED_OUT`).
    TimedOut,
    /// Remote host refused or reset the connection (`ERR_CONNECTION_REFUSED`).
    ConnectionRefused,
    /// Any other network, policy, or protocol failure (`ERR_NETWORK_FAILED`).
    GenericNetwork,
}

impl NetworkErrorPageKind {
    /// The stable machine-readable error code displayed on the error page.
    pub fn code(self) -> &'static str {
        match self {
            Self::DnsNotFound => "ERR_NAME_NOT_RESOLVED",
            Self::TlsCertificate => "ERR_CERT_INVALID",
            Self::Offline => "ERR_INTERNET_DISCONNECTED",
            Self::TimedOut => "ERR_TIMED_OUT",
            Self::ConnectionRefused => "ERR_CONNECTION_REFUSED",
            Self::GenericNetwork => "ERR_NETWORK_FAILED",
        }
    }

    /// The clear user-facing heading for this network error page.
    pub fn title(self) -> &'static str {
        match self {
            Self::DnsNotFound => "Server not found",
            Self::TlsCertificate => "Your connection is not private",
            Self::Offline => "You are offline",
            Self::TimedOut => "This site took too long to respond",
            Self::ConnectionRefused => "This site can't be reached",
            Self::GenericNetwork => "This page could not be loaded",
        }
    }

    /// Actionable diagnostic hint for this network error page.
    pub fn hint(self) -> &'static str {
        match self {
            Self::DnsNotFound => {
                "Check the web address for typing errors and verify your DNS or network connection."
            }
            Self::TlsCertificate => {
                "Rustic could not verify this site's security certificate and refuses to bypass \
                 TLS verification. Check your system clock or contact the site owner."
            }
            Self::Offline => {
                "Check your network connection or offline mode setting, then try again."
            }
            Self::TimedOut => {
                "The server did not respond in time. It may be busy, temporarily unavailable, or \
                 blocked by a firewall."
            }
            Self::ConnectionRefused => {
                "The server refused or closed the connection. Verify the server is running and \
                 accepting connections."
            }
            Self::GenericNetwork => {
                "Check the address and your per-site network controls, then try again."
            }
        }
    }
}

/// Classify a [`TransportError`] into a [`NetworkErrorPageKind`].
pub fn classify_transport_error(error: &TransportError) -> NetworkErrorPageKind {
    match error {
        TransportError::NameNotResolved => NetworkErrorPageKind::DnsNotFound,
        TransportError::Certificate(_) | TransportError::Tls | TransportError::TlsUnavailable => {
            NetworkErrorPageKind::TlsCertificate
        }
        TransportError::ConnectTimeout | TransportError::Timeout(_) => {
            NetworkErrorPageKind::TimedOut
        }
        TransportError::Connect(kind) | TransportError::Io(kind) => match kind {
            ErrorKind::TimedOut => NetworkErrorPageKind::TimedOut,
            ErrorKind::NetworkUnreachable
            | ErrorKind::HostUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::AddrNotAvailable => NetworkErrorPageKind::Offline,
            ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe => NetworkErrorPageKind::ConnectionRefused,
            _ => NetworkErrorPageKind::GenericNetwork,
        },
        TransportError::Blocked
        | TransportError::Cancelled
        | TransportError::Protocol(_)
        | TransportError::NetworkProcess
        | TransportError::NotPublic => NetworkErrorPageKind::GenericNetwork,
    }
}

/// Classify a [`rustic_net::fetch::NetworkError`] into a [`NetworkErrorPageKind`].
pub fn classify_fetch_network_error(error: &NetworkError) -> NetworkErrorPageKind {
    match error {
        NetworkError::Transport(transport) => classify_transport_error(transport),
        NetworkError::HeadTimeout | NetworkError::BodyTimeout => NetworkErrorPageKind::TimedOut,
        _ => NetworkErrorPageKind::GenericNetwork,
    }
}

/// Classify a [`NavigationError`] into a [`NetworkErrorPageKind`].
pub fn classify_navigation_error(error: &NavigationError) -> NetworkErrorPageKind {
    match error {
        NavigationError::Network(net) => classify_fetch_network_error(net),
        _ => NetworkErrorPageKind::GenericNetwork,
    }
}

/// Classify a [`NetworkLoadError`] into a specific [`NetworkErrorPageKind`]
/// for rendering dedicated network error pages (`web.errors`).
pub fn classify_network_error(error: &NetworkLoadError) -> NetworkErrorPageKind {
    match error {
        NetworkLoadError::Offline => NetworkErrorPageKind::Offline,
        NetworkLoadError::Tls(_) => NetworkErrorPageKind::TlsCertificate,
        NetworkLoadError::Navigation(nav) => classify_navigation_error(nav),
        NetworkLoadError::Body(net) => classify_fetch_network_error(net),
        NetworkLoadError::BodyFailed(message) => classify_network_message(message),
        NetworkLoadError::InvalidUrl
        | NetworkLoadError::NoGrants
        | NetworkLoadError::Download(_)
        | NetworkLoadError::Saved(_)
        | NetworkLoadError::DownloadFailed(_)
        | NetworkLoadError::NoContent
        | NetworkLoadError::NotHtml(_)
        | NetworkLoadError::TooLarge(_)
        | NetworkLoadError::Profile(_) => NetworkErrorPageKind::GenericNetwork,
    }
}

fn classify_network_message(message: &str) -> NetworkErrorPageKind {
    let lower = message.to_ascii_lowercase();
    if lower.contains("not resolve") || lower.contains("dns") {
        NetworkErrorPageKind::DnsNotFound
    } else if lower.contains("certificate") || lower.contains("tls") {
        NetworkErrorPageKind::TlsCertificate
    } else if lower.contains("offline")
        || lower.contains("network unreachable")
        || lower.contains("host unreachable")
        || lower.contains("network down")
    {
        NetworkErrorPageKind::Offline
    } else if lower.contains("timed out") || lower.contains("timeout") {
        NetworkErrorPageKind::TimedOut
    } else if lower.contains("connection refused") || lower.contains("connection reset") {
        NetworkErrorPageKind::ConnectionRefused
    } else {
        NetworkErrorPageKind::GenericNetwork
    }
}

/// Category of a structured page-level failure (`resilience.errors_named`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageErrorKind {
    /// The page used a paint feature Rustic does not yet support.
    UnsupportedPaint,
    /// The page used a layout or formatting flow feature Rustic does not yet support.
    UnsupportedFlow,
    /// A page script failed, stalled, or hit its execution budget.
    ScriptError,
    /// A bounded resource limit (file size, DOM, layout, raster, or output) was exceeded.
    BudgetExceeded,
    /// A network navigation, DNS, TLS, offline, timeout, or transport failure.
    Network(NetworkErrorPageKind),
    /// Another document loading, parsing, or local I/O failure.
    PageLoad,
    /// The isolated renderer process crashed, hung, or stopped unexpectedly.
    RendererCrashed,
    /// A genuine IPC protocol violation by a misbehaving renderer.
    IpcProtocol,
}

impl PageErrorKind {
    fn defaults(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::UnsupportedPaint => (
                "ERR_UNSUPPORTED_PAINT",
                "Unsupported page feature",
                "This page relies on a CSS painting feature Rustic does not yet implement.",
            ),
            Self::UnsupportedFlow => (
                "ERR_UNSUPPORTED_FLOW",
                "Unsupported layout feature",
                "This page relies on a CSS layout or formatting feature Rustic does not yet \
                 implement.",
            ),
            Self::ScriptError => (
                "ERR_SCRIPT_FAILED",
                "Page script error",
                "A script on this page stopped or exceeded its execution budget.",
            ),
            Self::BudgetExceeded => (
                "ERR_BUDGET_EXCEEDED",
                "Page resource limit exceeded",
                "This page exceeded Rustic's bounded memory, DOM, layout, or payload budget.",
            ),
            Self::Network(net) => (net.code(), net.title(), net.hint()),
            Self::PageLoad => (
                "ERR_PAGE_LOAD",
                "This page could not be loaded",
                "Check that the address or file is valid and try again.",
            ),
            Self::RendererCrashed => (
                "ERR_RENDERER_CRASHED",
                "This tab's renderer stopped",
                "The isolated renderer process ended unexpectedly. Select Retry to reload.",
            ),
            Self::IpcProtocol => (
                "ERR_IPC_PROTOCOL",
                "Renderer communication error",
                "The renderer violated the browser IPC contract and was terminated.",
            ),
        }
    }

    fn wire_tag(self) -> &'static str {
        match self {
            Self::UnsupportedPaint => "unsupported_paint",
            Self::UnsupportedFlow => "unsupported_flow",
            Self::ScriptError => "script_error",
            Self::BudgetExceeded => "budget_exceeded",
            Self::Network(NetworkErrorPageKind::DnsNotFound) => "net_dns",
            Self::Network(NetworkErrorPageKind::TlsCertificate) => "net_tls",
            Self::Network(NetworkErrorPageKind::Offline) => "net_offline",
            Self::Network(NetworkErrorPageKind::TimedOut) => "net_timeout",
            Self::Network(NetworkErrorPageKind::ConnectionRefused) => "net_refused",
            Self::Network(NetworkErrorPageKind::GenericNetwork) => "net_generic",
            Self::PageLoad => "page_load",
            Self::RendererCrashed => "renderer_crashed",
            Self::IpcProtocol => "ipc_protocol",
        }
    }

    fn from_wire_tag(tag: &str) -> Option<Self> {
        Some(match tag {
            "unsupported_paint" => Self::UnsupportedPaint,
            "unsupported_flow" => Self::UnsupportedFlow,
            "script_error" => Self::ScriptError,
            "budget_exceeded" => Self::BudgetExceeded,
            "net_dns" => Self::Network(NetworkErrorPageKind::DnsNotFound),
            "net_tls" => Self::Network(NetworkErrorPageKind::TlsCertificate),
            "net_offline" => Self::Network(NetworkErrorPageKind::Offline),
            "net_timeout" => Self::Network(NetworkErrorPageKind::TimedOut),
            "net_refused" => Self::Network(NetworkErrorPageKind::ConnectionRefused),
            "net_generic" => Self::Network(NetworkErrorPageKind::GenericNetwork),
            "page_load" => Self::PageLoad,
            "renderer_crashed" => Self::RendererCrashed,
            "ipc_protocol" => Self::IpcProtocol,
            _ => return None,
        })
    }
}

/// Structured page-level error preserving the real cause across IPC boundaries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageError {
    /// Categorized failure kind.
    pub kind: PageErrorKind,
    /// Stable error code (e.g. `ERR_NAME_NOT_RESOLVED`, `ERR_UNSUPPORTED_PAINT`).
    pub code: String,
    /// Clear user-facing heading.
    pub title: String,
    /// Real human-readable cause of the failure.
    pub cause: String,
    /// Actionable diagnostic hint.
    pub hint: String,
}

impl PageError {
    /// Construct a [`PageError`] from a [`PageErrorKind`] and real human-readable cause.
    pub fn new(kind: PageErrorKind, cause: impl Into<String>) -> Self {
        let (code, title, hint) = kind.defaults();
        Self {
            kind,
            code: code.to_owned(),
            title: title.to_owned(),
            cause: cause.into(),
            hint: hint.to_owned(),
        }
    }

    /// Classify a [`LoadError`] into a structured [`PageError`] preserving its real cause.
    pub fn from_load_error(error: &LoadError) -> Self {
        match error {
            LoadError::Paint(paint) => match paint {
                rustic_paint::PaintError::Unsupported { .. } => {
                    Self::new(PageErrorKind::UnsupportedPaint, paint.to_string())
                }
                rustic_paint::PaintError::ItemLimit | rustic_paint::PaintError::OutputLimit => {
                    Self::new(PageErrorKind::BudgetExceeded, paint.to_string())
                }
                other => Self::new(PageErrorKind::PageLoad, other.to_string()),
            },
            LoadError::Flow(flow) => match flow {
                rustic_layout::FlowError::Unsupported { .. } => {
                    Self::new(PageErrorKind::UnsupportedFlow, flow.to_string())
                }
                rustic_layout::FlowError::NodeLimit
                | rustic_layout::FlowError::BoxLimit
                | rustic_layout::FlowError::DepthLimit
                | rustic_layout::FlowError::TextLimit
                | rustic_layout::FlowError::WorkLimit => {
                    Self::new(PageErrorKind::BudgetExceeded, flow.to_string())
                }
                other => Self::new(PageErrorKind::PageLoad, other.to_string()),
            },
            LoadError::Formatting(formatting) => match formatting {
                rustic_layout::FormattingError::Unsupported { source } => Self::new(
                    PageErrorKind::UnsupportedFlow,
                    format!("unsupported formatting at principal box {source}"),
                ),
                rustic_layout::FormattingError::BoxLimit
                | rustic_layout::FormattingError::DepthLimit
                | rustic_layout::FormattingError::WorkLimit
                | rustic_layout::FormattingError::OutputLimit => {
                    Self::new(PageErrorKind::BudgetExceeded, formatting.to_string())
                }
                other => Self::new(PageErrorKind::PageLoad, other.to_string()),
            },
            LoadError::Layout(layout) => match layout {
                rustic_layout::LayoutError::NodeLimit
                | rustic_layout::LayoutError::BoxLimit
                | rustic_layout::LayoutError::TextLimit
                | rustic_layout::LayoutError::DepthLimit
                | rustic_layout::LayoutError::OutputLimit => {
                    Self::new(PageErrorKind::BudgetExceeded, layout.to_string())
                }
                other => Self::new(PageErrorKind::PageLoad, other.to_string()),
            },
            LoadError::Raster(raster) => match raster {
                rustic_raster::RasterError::SurfaceSize
                | rustic_raster::RasterError::WorkLimit
                | rustic_raster::RasterError::MemoryLimit => {
                    Self::new(PageErrorKind::BudgetExceeded, raster.to_string())
                }
                other => Self::new(PageErrorKind::PageLoad, other.to_string()),
            },
            LoadError::Script(_)
            | LoadError::ScriptStalled
            | LoadError::ScriptTurnLimit
            | LoadError::ScriptClock(_) => Self::new(PageErrorKind::ScriptError, error.to_string()),
            LoadError::FileTooLarge { .. } | LoadError::Dump(_) => {
                Self::new(PageErrorKind::BudgetExceeded, error.to_string())
            }
            LoadError::Network(net_err) => Self::from_network_error(net_err),
            LoadError::NotLocalPath
            | LoadError::InvalidLimits
            | LoadError::NotRegularFile
            | LoadError::Io(_)
            | LoadError::Cancelled
            | LoadError::Engine(_)
            | LoadError::Css(_)
            | LoadError::Parse(_)
            | LoadError::Png(_)
            | LoadError::Broker(_) => Self::new(PageErrorKind::PageLoad, error.to_string()),
        }
    }

    /// Classify a [`NetworkLoadError`] into a structured [`PageError`].
    pub fn from_network_error(error: &NetworkLoadError) -> Self {
        let net_kind = classify_network_error(error);
        Self::new(PageErrorKind::Network(net_kind), error.to_string())
    }

    /// Construct a renderer crash / timeout error.
    pub fn renderer_crashed(detail: impl Into<String>) -> Self {
        Self::new(PageErrorKind::RendererCrashed, detail)
    }

    /// Construct a genuine IPC protocol violation error.
    pub fn ipc_protocol(detail: impl Into<String>) -> Self {
        Self::new(PageErrorKind::IpcProtocol, detail)
    }

    /// Best-effort classification from a flat error message when a structured
    /// [`PageError`] was not separately attached.
    pub fn from_message(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        let kind = if lower.contains("unsupported paint") {
            PageErrorKind::UnsupportedPaint
        } else if lower.contains("unsupported layout")
            || lower.contains("unsupported flow")
            || lower.contains("unsupported formatting")
        {
            PageErrorKind::UnsupportedFlow
        } else if lower.contains("broke the ipc protocol") {
            PageErrorKind::IpcProtocol
        } else if lower.contains("replaced") && lower.contains("renderer")
            || lower.contains("renderer ended")
            || lower.contains("did not answer within")
        {
            PageErrorKind::RendererCrashed
        } else if lower.contains("not resolve") || lower.contains("err_name_not_resolved") {
            PageErrorKind::Network(NetworkErrorPageKind::DnsNotFound)
        } else if lower.contains("certificate")
            || lower.contains("tls")
            || lower.contains("err_cert_invalid")
        {
            PageErrorKind::Network(NetworkErrorPageKind::TlsCertificate)
        } else if lower.contains("offline")
            || lower.contains("network unreachable")
            || lower.contains("host unreachable")
            || lower.contains("err_internet_disconnected")
        {
            PageErrorKind::Network(NetworkErrorPageKind::Offline)
        } else if lower.contains("timed out")
            || lower.contains("timeout")
            || lower.contains("err_timed_out")
        {
            PageErrorKind::Network(NetworkErrorPageKind::TimedOut)
        } else if lower.contains("connection refused")
            || lower.contains("connection reset")
            || lower.contains("err_connection_refused")
        {
            PageErrorKind::Network(NetworkErrorPageKind::ConnectionRefused)
        } else if lower.contains("script") {
            PageErrorKind::ScriptError
        } else if lower.contains("limit") || lower.contains("budget") || lower.contains("exceeds") {
            PageErrorKind::BudgetExceeded
        } else {
            PageErrorKind::PageLoad
        };
        Self::new(kind, message.to_owned())
    }

    /// Single-line summary combining the real cause and error code.
    pub fn summary(&self) -> String {
        format!("{} ({})", self.cause, self.code)
    }
}

/// Encode a [`PageError`] for transport from the renderer to the broker inside
/// `RendererMessage::Done::output` when a command exits with a non-zero status.
pub fn encode_renderer_error(error: &PageError) -> Vec<u8> {
    let mut sanitized = String::with_capacity(error.cause.len().min(MAX_CAUSE_BYTES));
    for ch in error.cause.chars() {
        let mapped = if ch == '\n' || ch == '\r' || ch == '\t' {
            ' '
        } else if ch.is_control() {
            continue;
        } else {
            ch
        };
        if sanitized.len() + mapped.len_utf8() > MAX_CAUSE_BYTES {
            break;
        }
        sanitized.push(mapped);
    }
    if sanitized.trim().is_empty() {
        sanitized = error.title.clone();
    }
    let mut bytes = Vec::with_capacity(
        ERROR_ENVELOPE_PREFIX.len() + error.kind.wire_tag().len() + 1 + sanitized.len(),
    );
    bytes.extend_from_slice(ERROR_ENVELOPE_PREFIX);
    bytes.extend_from_slice(error.kind.wire_tag().as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(sanitized.as_bytes());
    bytes
}

/// Decode a bounded [`PageError`] envelope produced by [`encode_renderer_error`].
///
/// The broker reconstructs the trusted title, error code, and diagnostic hint
/// from the validated [`PageErrorKind`] tag rather than trusting arbitrary text
/// for those fields.
pub fn decode_renderer_error(bytes: &[u8]) -> Option<PageError> {
    if bytes.len() > MAX_ENVELOPE_BYTES {
        return None;
    }
    let rest = bytes.strip_prefix(ERROR_ENVELOPE_PREFIX)?;
    let text = std::str::from_utf8(rest).ok()?;
    let (tag, cause) = text.split_once('\n')?;
    let kind = PageErrorKind::from_wire_tag(tag)?;
    let cause = cause.trim();
    if cause.is_empty() || cause.chars().any(char::is_control) {
        return None;
    }
    Some(PageError::new(kind, cause.to_owned()))
}

/// Strictly HTML-escape untrusted text (URLs, error causes, codes) and remove
/// control characters so hostile URLs cannot inject markup or scripts.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// The CSS-pixel hit rectangle `(left, top, width, height)` of the Retry
/// control rendered by [`render_error_page`].
pub fn error_retry_rect(width: f64) -> (f64, f64, f64, f64) {
    let left = if width >= 2.0 * ERROR_MARGIN + RETRY_WIDTH {
        ERROR_MARGIN
    } else {
        16.0_f64.min((width - RETRY_WIDTH).max(0.0))
    };
    (left, RETRY_TOP, RETRY_WIDTH, RETRY_HEIGHT)
}

/// Whether a click at page CSS coordinates `(x, y)` hits the Retry button on
/// the error page rendered for `width`.
pub fn error_page_hit(width: f64, x: f64, y: f64) -> bool {
    let (left, top, w, h) = error_retry_rect(width);
    x >= left && x < left + w && y >= top && y < top + h
}

/// Render an accessible, CSP-safe page-level error HTML document for `error`
/// at `url` in `theme` (`resilience.errors_named`, `web.errors`).
///
/// The generated page contains no scripts or inline event handlers, strictly
/// HTML-escapes the failing URL and cause, displays the exact error code and
/// diagnostic hint, and includes a Retry link (`href="rustic://retry"`) at
/// [`error_retry_rect`].
pub fn render_error_page(
    url: &str,
    error: &PageError,
    width: f64,
    height: f64,
    theme: &Theme,
) -> String {
    let surface = theme.color(Role::Surface);
    let raised = theme.color(Role::Raised);
    let ink = theme.color(Role::Ink);
    let muted = theme.color(Role::InkMuted);
    let accent = theme.color(Role::Accent);
    let accent_ink = theme.color(Role::AccentInk);
    let border_accent = match error.kind {
        PageErrorKind::Network(NetworkErrorPageKind::TlsCertificate)
        | PageErrorKind::RendererCrashed
        | PageErrorKind::IpcProtocol => theme.color(Role::Danger),
        PageErrorKind::Network(NetworkErrorPageKind::Offline | NetworkErrorPageKind::TimedOut)
        | PageErrorKind::UnsupportedPaint
        | PageErrorKind::UnsupportedFlow
        | PageErrorKind::BudgetExceeded => theme.color(Role::Warning),
        _ => accent,
    };
    let radius = metrics::RADIUS_CONTROL;
    let width = width.max(200.0);
    let height = height.max(360.0);
    let (rl, rt, rw, rh) = error_retry_rect(width);
    let left = rl;
    let content = (width - 2.0 * left).clamp(160.0, ERROR_MAX_CONTENT);

    let escaped_title = escape_html(&error.title);
    let escaped_url = escape_html(url);
    let escaped_code = escape_html(&error.code);
    let escaped_cause = escape_html(&error.cause);
    let escaped_hint = escape_html(&error.hint);

    let mut html = String::with_capacity(1400);
    let _ = write!(
        html,
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\">\
         <title>{escaped_title}</title><style>\
         html,body{{margin:0;background:{surface};color:{ink};font:14px/22px system-ui,sans-serif;}}\
         main{{position:relative;width:{width}px;height:{height}px;overflow:hidden;}}\
         h1{{position:absolute;left:{left}px;top:48px;width:{content}px;height:32px;margin:0;\
         overflow:hidden;font:600 22px/32px system-ui,sans-serif;color:{ink};}}\
         .url{{position:absolute;left:{left}px;top:88px;width:{content}px;height:24px;margin:0;\
         overflow:hidden;white-space:pre;color:{muted};font:13px/24px system-ui,sans-serif;}}\
         .code{{position:absolute;left:{left}px;top:118px;width:{content}px;height:24px;margin:0;\
         overflow:hidden;color:{border_accent};font:600 12px/24px monospace;}}\
         a.retry{{position:absolute;left:{rl}px;top:{rt}px;width:{rw}px;height:{rh}px;\
         line-height:{rh}px;text-align:center;text-decoration:none;background:{accent};\
         color:{accent_ink};border-radius:{radius}px;font:500 14px/{rh}px system-ui,sans-serif;}}\
         .cause{{position:absolute;left:{left}px;top:216px;width:{content}px;margin:0;\
         padding:12px 16px;box-sizing:border-box;background:{raised};\
         border-left:4px solid {border_accent};color:{ink};white-space:pre-wrap;}}\
         .hint{{position:absolute;left:{left}px;top:312px;width:{content}px;margin:0;\
         color:{muted};white-space:pre-wrap;}}\
         </style></head><body>\
         <main role=\"alert\" aria-labelledby=\"error-title\">\
         <h1 id=\"error-title\">{escaped_title}</h1>\
         <p class=\"url\">{escaped_url}</p>\
         <p class=\"code\"><code>{escaped_code}</code></p>\
         <a class=\"retry\" href=\"rustic://retry\">Retry</a>\
         <p class=\"cause\">{escaped_cause}</p>\
         <p class=\"hint\">{escaped_hint}</p>\
         </main></body></html>"
    );
    html
}

/// Convenience helper to classify a [`NetworkLoadError`] and render its
/// dedicated error page HTML.
pub fn render_network_error_page(
    url: &str,
    error: &NetworkLoadError,
    width: f64,
    height: f64,
    theme: &Theme,
) -> String {
    let page_error = PageError::from_network_error(error);
    render_error_page(url, &page_error, width, height, theme)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustic_harness::tokens::ThemeName;
    use rustic_net::tls::CertificateError;

    #[test]
    fn renderer_error_envelope_round_trips_structured_cause() {
        let err = PageError::new(
            PageErrorKind::UnsupportedPaint,
            "unsupported paint feature: 3d-transform",
        );
        let wire = encode_renderer_error(&err);
        let decoded = decode_renderer_error(&wire).expect("valid envelope");
        assert_eq!(decoded.kind, PageErrorKind::UnsupportedPaint);
        assert_eq!(decoded.code, "ERR_UNSUPPORTED_PAINT");
        assert_eq!(decoded.cause, "unsupported paint feature: 3d-transform");
        assert!(!decoded.cause.to_ascii_lowercase().contains("ipc protocol"));
        assert_eq!(decode_renderer_error(b"not an envelope"), None);
    }

    #[test]
    fn network_error_classification_covers_dns_tls_offline_timeout_and_refused() {
        let dns = NetworkLoadError::Navigation(NavigationError::Network(NetworkError::Transport(
            TransportError::NameNotResolved,
        )));
        assert_eq!(
            classify_network_error(&dns),
            NetworkErrorPageKind::DnsNotFound
        );

        let tls = NetworkLoadError::Navigation(NavigationError::Network(NetworkError::Transport(
            TransportError::Certificate(CertificateError::Expired),
        )));
        assert_eq!(
            classify_network_error(&tls),
            NetworkErrorPageKind::TlsCertificate
        );

        assert_eq!(
            classify_network_error(&NetworkLoadError::Offline),
            NetworkErrorPageKind::Offline
        );

        let timeout = NetworkLoadError::Navigation(NavigationError::Network(
            NetworkError::Transport(TransportError::ConnectTimeout),
        ));
        assert_eq!(
            classify_network_error(&timeout),
            NetworkErrorPageKind::TimedOut
        );

        let refused = NetworkLoadError::Navigation(NavigationError::Network(
            NetworkError::Transport(TransportError::Connect(ErrorKind::ConnectionRefused)),
        ));
        assert_eq!(
            classify_network_error(&refused),
            NetworkErrorPageKind::ConnectionRefused
        );
    }

    #[test]
    fn error_page_escapes_hostile_urls_and_hits_retry() {
        let theme = Theme::get(ThemeName::Light);
        let err = PageError::new(
            PageErrorKind::Network(NetworkErrorPageKind::DnsNotFound),
            "navigation failed: the host name did not resolve",
        );
        let hostile = "https://bad.example/<script>alert(1)</script>?q=\"x\"&a='b'";
        let html = render_error_page(hostile, &err, 800.0, 600.0, &theme);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("ERR_NAME_NOT_RESOLVED"));
        assert!(html.contains("Server not found"));
        assert!(html.contains("href=\"rustic://retry\""));

        let (l, t, w, h) = error_retry_rect(800.0);
        assert!(error_page_hit(800.0, l + w / 2.0, t + h / 2.0));
        assert!(!error_page_hit(800.0, 1.0, 1.0));
    }
}
