//! WebTransport over HTTP/3 (RFC 9297 / draft-ietf-webtrans-http3),
//! Fetch Priorities (WHATWG Fetch `priority` + RFC 9218 HTTP `Priority`
//! header), and HTTP `103 Early Hints` (RFC 8297).
//!
//! This module implements:
//! - [`WebTransportSession`]: a bounded, deterministic state machine for
//!   WebTransport sessions negotiated over HTTP/3 Extended `CONNECT`
//!   (`:protocol = webtransport`, `SETTINGS_ENABLE_WEBTRANSPORT = 0x2b603742`,
//!   `SETTINGS_H3_DATAGRAM = 0x33`), with bidirectional and unidirectional
//!   stream multiplexing, QUIC varint session-ID framing (`0x41` / `0x54`),
//!   RFC 9297 datagram framing (Quarter-Stream-ID prefix) with bounded ring
//!   queues, `CLOSE_WEBTRANSPORT_SESSION` capsules (`0x2843`), SHA-256
//!   server-certificate pinning (max 14-day validity), HTTPS-only validation,
//!   [`NetworkPolicy`] checks, and CSP `connect-src` integration.
//! - [`WebTransportPair`]: an in-memory loopback pair exercising real framing,
//!   streams, datagrams, flow-control backpressure, and graceful close
//!   end-to-end.
//! - [`FetchPriority`], [`ResourceDestination`], [`HttpPriority`],
//!   [`format_priority_header`], and [`parse_priority_header`]: WHATWG Fetch
//!   priority hints mapped to RFC 9218 structured-field `Priority` headers.
//! - [`EarlyHint`], [`EarlyHintRel`], [`EarlyHintsLimits`], and
//!   [`parse_early_hints`]: RFC 8297 / RFC 8288 `103 Early Hints` `Link`
//!   header parsing with relative URL resolution, scheme filtering, and
//!   explicit budgets.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::Duration;

use ring::digest;
use rustic_url::{Origin, Url};

use crate::csp::{CspList, FetchDirective, Verdict};
use crate::fetch::Destination;
use crate::h3::frame::{MAX_VARINT, get_varint, parse_settings, put_settings, put_varint};
use crate::policy::{NetworkPolicy, PolicyError, Resolver};

/// HTTP/3 setting enabling Extended CONNECT (RFC 9220 §3).
pub const SETTINGS_ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
/// HTTP/3 setting enabling HTTP Datagrams (RFC 9297 §2.1.1).
pub const SETTINGS_H3_DATAGRAM: u64 = 0x33;
/// HTTP/3 setting enabling WebTransport over HTTP/3 (draft-ietf-webtrans-http3).
pub const SETTINGS_ENABLE_WEBTRANSPORT: u64 = 0x2b60_3742;

/// Signal value prefixed to every WebTransport bidirectional stream
/// (draft-ietf-webtrans-http3 §4.2).
pub const WEBTRANSPORT_BIDI_STREAM_SIGNAL: u64 = 0x41;
/// Unidirectional stream type for WebTransport streams
/// (draft-ietf-webtrans-http3 §4.1).
pub const WEBTRANSPORT_UNI_STREAM_TYPE: u64 = 0x54;
/// Capsule type for `CLOSE_WEBTRANSPORT_SESSION`
/// (draft-ietf-webtrans-http3 §5).
pub const CLOSE_WEBTRANSPORT_SESSION_CAPSULE_TYPE: u64 = 0x2843;

/// `:protocol` pseudo-header value for WebTransport Extended CONNECT.
pub const WEBTRANSPORT_PROTOCOL: &str = "webtransport";
/// Draft negotiation header name for WebTransport over HTTP/3.
pub const WEBTRANSPORT_DRAFT_HEADER: &str = "Sec-WebTransport-Http3-Draft02";

/// Maximum UTF-8 byte length of a `CLOSE_WEBTRANSPORT_SESSION` reason string
/// (draft-ietf-webtrans-http3 §5).
pub const MAX_CLOSE_REASON_BYTES: usize = 1024;
/// Maximum allowed validity duration (14 days) for pinned server certificates
/// (W3C WebTransport §5.2).
pub const MAX_CERT_HASH_VALIDITY_SECS: u64 = 14 * 24 * 60 * 60;
/// Maximum number of pinned server certificate hashes accepted in one config.
pub const MAX_CERT_HASHES: usize = 16;

/// Error returned by WebTransport, Fetch Priority, and Early Hints operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebTransportError {
    /// The URL does not use `https:`, lacks a host, or carries a fragment.
    InvalidUrl(&'static str),
    /// A configuration or limit parameter is out of bounds or inconsistent.
    InvalidConfig(&'static str),
    /// `allow_pooling` cannot be combined with `server_certificate_hashes`.
    PoolingWithCertificateHashes,
    /// A pinned server certificate hash has an unsupported algorithm or
    /// exceeds the 14-day maximum validity window.
    InvalidCertificateHash(&'static str),
    /// The peer certificate did not match any configured SHA-256 pin.
    CertificatePinMismatch,
    /// The destination origin is denied by [`NetworkPolicy`].
    PolicyDenied(PolicyError),
    /// The destination URL is blocked by Content Security Policy `connect-src`.
    CspBlocked,
    /// The operation is not valid in the current [`WebTransportState`].
    InvalidState(&'static str),
    /// Peer HTTP/3 settings or Extended CONNECT handshake failed validation.
    HandshakeFailed(&'static str),
    /// Wire framing (varint, stream header, datagram, or capsule) is malformed.
    InvalidFrame(&'static str),
    /// A stream or datagram referenced a different WebTransport session ID.
    SessionIdMismatch {
        /// Expected session ID.
        expected: u64,
        /// Received session ID.
        actual: u64,
    },
    /// Opening another stream would exceed the configured concurrency limit.
    StreamLimitExceeded {
        /// Whether the limit was on bidirectional or unidirectional streams.
        direction: StreamDirection,
        /// Configured limit.
        limit: usize,
    },
    /// The referenced stream ID does not exist on this session.
    UnknownStream(u64),
    /// Writing to a stream would exceed its bounded buffer / flow-control window.
    BufferFull {
        /// Available bytes in the buffer.
        available: usize,
        /// Bytes the caller attempted to write.
        attempted: usize,
    },
    /// The stream is closed or read/write direction is not permitted.
    StreamClosed(&'static str),
    /// A datagram exceeds the configured `max_datagram_size`.
    DatagramTooLarge {
        /// Maximum permitted datagram frame size in bytes.
        max_bytes: usize,
        /// Actual framed size in bytes.
        actual_bytes: usize,
    },
    /// The datagram queue is full and the drop policy is [`DatagramDropPolicy::Reject`].
    DatagramQueueFull {
        /// Configured maximum buffered datagrams.
        limit: usize,
    },
    /// A close reason exceeded the maximum allowed UTF-8 byte length.
    CloseReasonTooLong {
        /// Configured maximum bytes.
        max_bytes: usize,
        /// Actual bytes supplied.
        actual_bytes: usize,
    },
    /// An RFC 9218 `Priority` header could not be parsed.
    InvalidPriorityHeader(&'static str),
    /// `parse_early_hints` was called with an HTTP status other than `103`.
    UnexpectedStatus(u16),
    /// An Early Hints `Link` header exceeded `max_header_bytes`.
    EarlyHintsHeaderTooLarge {
        /// Configured byte budget.
        limit: usize,
    },
    /// More Early Hints were present than `EarlyHintsLimits::max_hints`.
    TooManyEarlyHints {
        /// Configured hint count budget.
        limit: usize,
    },
    /// An Early Hints `Link` header was syntactically invalid.
    InvalidEarlyHint(&'static str),
    /// An Early Hint targeted a disallowed or unsafe URL scheme.
    UnsafeEarlyHintScheme(String),
}

impl fmt::Display for WebTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid WebTransport URL: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid WebTransport config: {msg}"),
            Self::PoolingWithCertificateHashes => {
                f.write_str("allow_pooling cannot be enabled with server_certificate_hashes")
            }
            Self::InvalidCertificateHash(msg) => write!(f, "invalid certificate hash: {msg}"),
            Self::CertificatePinMismatch => {
                f.write_str("server certificate did not match any pinned SHA-256 hash")
            }
            Self::PolicyDenied(err) => write!(f, "network policy denied WebTransport: {err}"),
            Self::CspBlocked => f.write_str("CSP connect-src blocked WebTransport"),
            Self::InvalidState(msg) => write!(f, "invalid WebTransport state: {msg}"),
            Self::HandshakeFailed(msg) => write!(f, "WebTransport handshake failed: {msg}"),
            Self::InvalidFrame(msg) => write!(f, "invalid WebTransport frame: {msg}"),
            Self::SessionIdMismatch { expected, actual } => {
                write!(f, "session ID mismatch: expected {expected}, got {actual}")
            }
            Self::StreamLimitExceeded { direction, limit } => {
                write!(f, "{direction:?} stream limit exceeded (max {limit})")
            }
            Self::UnknownStream(id) => write!(f, "unknown WebTransport stream {id}"),
            Self::BufferFull {
                available,
                attempted,
            } => write!(
                f,
                "stream buffer full: {available} bytes available, attempted {attempted}"
            ),
            Self::StreamClosed(msg) => write!(f, "WebTransport stream closed: {msg}"),
            Self::DatagramTooLarge {
                max_bytes,
                actual_bytes,
            } => write!(
                f,
                "datagram too large: {actual_bytes} bytes exceeds limit {max_bytes}"
            ),
            Self::DatagramQueueFull { limit } => {
                write!(f, "datagram queue full (max {limit})")
            }
            Self::CloseReasonTooLong {
                max_bytes,
                actual_bytes,
            } => write!(
                f,
                "close reason too long: {actual_bytes} bytes exceeds limit {max_bytes}"
            ),
            Self::InvalidPriorityHeader(msg) => write!(f, "invalid Priority header: {msg}"),
            Self::UnexpectedStatus(status) => {
                write!(f, "expected HTTP 103 Early Hints, got {status}")
            }
            Self::EarlyHintsHeaderTooLarge { limit } => {
                write!(f, "Early Hints Link headers exceed {limit} bytes")
            }
            Self::TooManyEarlyHints { limit } => {
                write!(f, "Early Hints count exceeds limit {limit}")
            }
            Self::InvalidEarlyHint(msg) => write!(f, "invalid Early Hint: {msg}"),
            Self::UnsafeEarlyHintScheme(scheme) => {
                write!(f, "unsafe Early Hint URL scheme: {scheme}")
            }
        }
    }
}

impl std::error::Error for WebTransportError {}

/// Congestion-control preference for a WebTransport session (W3C WebTransport §5.2).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CongestionControl {
    /// Browser/transport default congestion controller.
    #[default]
    Default,
    /// Optimize for high bulk throughput.
    Throughput,
    /// Optimize for low queueing delay and latency.
    LowLatency,
}

impl CongestionControl {
    /// Serialize as the W3C WebTransport enum string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Throughput => "throughput",
            Self::LowLatency => "low-latency",
        }
    }

    /// Parse a W3C WebTransport congestion control string.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "throughput" => Some(Self::Throughput),
            "low-latency" => Some(Self::LowLatency),
            _ => None,
        }
    }
}

/// What to do when a bounded datagram queue reaches `max_buffered_datagrams`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DatagramDropPolicy {
    /// Evict the oldest queued datagram and enqueue the new one.
    #[default]
    DropOldest,
    /// Reject the new datagram with [`WebTransportError::DatagramQueueFull`].
    Reject,
}

/// A pinned server certificate SHA-256 hash (W3C WebTransport §5.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerCertificateHash {
    /// Hash algorithm name; only `"sha-256"` (ASCII case-insensitive) is valid.
    pub algorithm: String,
    /// 32-byte SHA-256 digest of the leaf certificate DER.
    pub value: [u8; 32],
    /// Certificate validity period in seconds; must be in `1..=14 days`.
    pub validity_secs: u64,
}

impl ServerCertificateHash {
    /// Construct a SHA-256 pin from a raw digest and validity duration in seconds.
    pub fn sha256(value: [u8; 32], validity_secs: u64) -> Self {
        Self {
            algorithm: "sha-256".to_owned(),
            value,
            validity_secs,
        }
    }

    /// Compute a SHA-256 pin from a DER-encoded certificate and its validity window.
    pub fn from_cert_der(cert_der: &[u8], validity_secs: u64) -> Self {
        let hash = digest::digest(&digest::SHA256, cert_der);
        let mut value = [0u8; 32];
        value.copy_from_slice(hash.as_ref());
        Self::sha256(value, validity_secs)
    }

    /// Validate algorithm and the 14-day maximum validity policy (W3C WebTransport §5.2).
    pub fn validate(&self) -> Result<(), WebTransportError> {
        if !self.algorithm.eq_ignore_ascii_case("sha-256") {
            return Err(WebTransportError::InvalidCertificateHash(
                "only sha-256 is supported",
            ));
        }
        if self.validity_secs == 0 {
            return Err(WebTransportError::InvalidCertificateHash(
                "certificate validity must be positive",
            ));
        }
        if self.validity_secs > MAX_CERT_HASH_VALIDITY_SECS {
            return Err(WebTransportError::InvalidCertificateHash(
                "certificate validity exceeds 14-day maximum",
            ));
        }
        Ok(())
    }

    /// Whether `cert_der`'s SHA-256 digest matches this pin.
    pub fn matches_cert_der(&self, cert_der: &[u8]) -> bool {
        let actual = digest::digest(&digest::SHA256, cert_der);
        actual.as_ref() == self.value.as_slice()
    }
}

/// Resource and flow-control limits for a [`WebTransportSession`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebTransportLimits {
    /// Maximum concurrent bidirectional streams.
    pub max_concurrent_bidi_streams: usize,
    /// Maximum concurrent unidirectional streams per direction.
    pub max_concurrent_uni_streams: usize,
    /// Maximum framed datagram size in bytes (including quarter-stream-ID prefix).
    pub max_datagram_size: usize,
    /// Maximum buffered datagrams in each ingress/egress ring queue.
    pub max_buffered_datagrams: usize,
    /// Maximum buffered bytes per stream direction (flow-control window).
    pub max_stream_buffer_bytes: usize,
    /// Maximum UTF-8 bytes allowed in a `CLOSE_WEBTRANSPORT_SESSION` reason.
    pub max_close_reason_bytes: usize,
    /// Idle timeout for the session.
    pub idle_timeout: Duration,
    /// Queue overflow policy for datagrams.
    pub datagram_drop_policy: DatagramDropPolicy,
}

impl Default for WebTransportLimits {
    fn default() -> Self {
        Self {
            max_concurrent_bidi_streams: 64,
            max_concurrent_uni_streams: 64,
            max_datagram_size: 1200,
            max_buffered_datagrams: 128,
            max_stream_buffer_bytes: 64 * 1024,
            max_close_reason_bytes: MAX_CLOSE_REASON_BYTES,
            idle_timeout: Duration::from_secs(30),
            datagram_drop_policy: DatagramDropPolicy::DropOldest,
        }
    }
}

impl WebTransportLimits {
    /// Validate that all limits are positive and within protocol ceilings.
    pub fn validate(&self) -> Result<(), WebTransportError> {
        if self.max_concurrent_bidi_streams == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_concurrent_bidi_streams must be positive",
            ));
        }
        if self.max_concurrent_uni_streams == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_concurrent_uni_streams must be positive",
            ));
        }
        if self.max_datagram_size == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_datagram_size must be positive",
            ));
        }
        if self.max_buffered_datagrams == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_buffered_datagrams must be positive",
            ));
        }
        if self.max_stream_buffer_bytes == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_stream_buffer_bytes must be positive",
            ));
        }
        if self.max_close_reason_bytes > MAX_CLOSE_REASON_BYTES {
            return Err(WebTransportError::InvalidConfig(
                "max_close_reason_bytes exceeds 1024-byte protocol ceiling",
            ));
        }
        if self.idle_timeout.is_zero() {
            return Err(WebTransportError::InvalidConfig(
                "idle_timeout must be positive",
            ));
        }
        Ok(())
    }
}

/// Configuration for a [`WebTransportSession`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WebTransportConfig {
    /// Whether this session may share an underlying HTTP/3 connection.
    pub allow_pooling: bool,
    /// Whether unreliable datagram support is required for session establishment.
    pub require_unreliable: bool,
    /// Congestion control preference.
    pub congestion_control: CongestionControl,
    /// Optional SHA-256 server certificate pins (disallowed when `allow_pooling` is true).
    pub server_certificate_hashes: Vec<ServerCertificateHash>,
    /// Explicit resource and flow-control limits.
    pub limits: WebTransportLimits,
}

impl WebTransportConfig {
    /// Validate all configuration options, certificate pins, and limits.
    pub fn validate(&self) -> Result<(), WebTransportError> {
        self.limits.validate()?;
        if self.server_certificate_hashes.len() > MAX_CERT_HASHES {
            return Err(WebTransportError::InvalidCertificateHash(
                "too many server certificate hashes",
            ));
        }
        if self.allow_pooling && !self.server_certificate_hashes.is_empty() {
            return Err(WebTransportError::PoolingWithCertificateHashes);
        }
        for hash in &self.server_certificate_hashes {
            hash.validate()?;
        }
        Ok(())
    }
}

/// Direction of a WebTransport stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamDirection {
    /// Bidirectional stream (`0x41` signal).
    Bidirectional,
    /// Unidirectional stream (`0x54` stream type).
    Unidirectional,
}

/// Endpoint role of a [`WebTransportSession`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionRole {
    /// Client endpoint (initiates Extended CONNECT).
    Client,
    /// Server endpoint (accepts Extended CONNECT).
    Server,
}

/// Graceful close payload carried in `CLOSE_WEBTRANSPORT_SESSION` (`0x2843`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WebTransportCloseInfo {
    /// Application error code (0 = normal close).
    pub error_code: u32,
    /// UTF-8 close reason (at most 1024 bytes).
    pub reason: String,
}

impl WebTransportCloseInfo {
    /// Build a close info, rejecting reasons longer than `max_bytes` (capped at 1024).
    pub fn new(error_code: u32, reason: &str, max_bytes: usize) -> Result<Self, WebTransportError> {
        let cap = max_bytes.min(MAX_CLOSE_REASON_BYTES);
        if reason.len() > cap {
            return Err(WebTransportError::CloseReasonTooLong {
                max_bytes: cap,
                actual_bytes: reason.len(),
            });
        }
        Ok(Self {
            error_code,
            reason: reason.to_owned(),
        })
    }

    /// Build a close info by truncating `reason` at a UTF-8 character boundary
    /// so it fits within `max_bytes` (capped at 1024).
    pub fn new_truncated(error_code: u32, reason: &str, max_bytes: usize) -> Self {
        let cap = max_bytes.min(MAX_CLOSE_REASON_BYTES);
        let truncated = truncate_utf8(reason, cap);
        Self {
            error_code,
            reason: truncated.to_owned(),
        }
    }

    /// Encode as an RFC 9297 `CLOSE_WEBTRANSPORT_SESSION` (`0x2843`) capsule.
    pub fn encode_capsule(&self) -> Result<Vec<u8>, WebTransportError> {
        if self.reason.len() > MAX_CLOSE_REASON_BYTES {
            return Err(WebTransportError::CloseReasonTooLong {
                max_bytes: MAX_CLOSE_REASON_BYTES,
                actual_bytes: self.reason.len(),
            });
        }
        let payload_len = 4usize
            .checked_add(self.reason.len())
            .ok_or(WebTransportError::InvalidFrame("capsule length overflow"))?;
        let mut out = Vec::with_capacity(16 + payload_len);
        put_varint(CLOSE_WEBTRANSPORT_SESSION_CAPSULE_TYPE, &mut out);
        put_varint(payload_len as u64, &mut out);
        out.extend_from_slice(&self.error_code.to_be_bytes());
        out.extend_from_slice(self.reason.as_bytes());
        Ok(out)
    }

    /// Decode a `CLOSE_WEBTRANSPORT_SESSION` (`0x2843`) capsule, returning
    /// `(info, bytes_consumed)`.
    pub fn decode_capsule(input: &[u8]) -> Result<(Self, usize), WebTransportError> {
        let mut pos = 0usize;
        let capsule_type = get_varint(input, &mut pos)
            .ok_or(WebTransportError::InvalidFrame("truncated capsule type"))?;
        if capsule_type != CLOSE_WEBTRANSPORT_SESSION_CAPSULE_TYPE {
            return Err(WebTransportError::InvalidFrame("unexpected capsule type"));
        }
        let length = get_varint(input, &mut pos)
            .ok_or(WebTransportError::InvalidFrame("truncated capsule length"))?;
        let length = usize::try_from(length)
            .map_err(|_| WebTransportError::InvalidFrame("capsule length overflow"))?;
        if length < 4 {
            return Err(WebTransportError::InvalidFrame(
                "close capsule shorter than 4-byte error code",
            ));
        }
        let reason_len = length - 4;
        if reason_len > MAX_CLOSE_REASON_BYTES {
            return Err(WebTransportError::CloseReasonTooLong {
                max_bytes: MAX_CLOSE_REASON_BYTES,
                actual_bytes: reason_len,
            });
        }
        let end = pos
            .checked_add(length)
            .ok_or(WebTransportError::InvalidFrame("capsule end overflow"))?;
        let payload = input
            .get(pos..end)
            .ok_or(WebTransportError::InvalidFrame("truncated capsule payload"))?;
        let error_code = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let reason = std::str::from_utf8(&payload[4..])
            .map_err(|_| WebTransportError::InvalidFrame("close reason is not valid UTF-8"))?
            .to_owned();
        Ok((Self { error_code, reason }, end))
    }
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

/// Lifecycle state of a [`WebTransportSession`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebTransportState {
    /// Waiting for HTTP/3 settings and Extended CONNECT `200` response.
    Connecting,
    /// Session is active and may exchange streams and datagrams.
    Ready,
    /// Local close initiated; waiting for final teardown.
    Closing,
    /// Session closed cleanly with close info.
    Closed(WebTransportCloseInfo),
    /// Session terminated due to a protocol, security, or transport error.
    Failed(WebTransportError),
}

/// HTTP/3 Extended CONNECT handshake request for WebTransport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebTransportHandshakeRequest {
    /// Target `https:` URL.
    pub url: Url,
    /// Optional `Origin` header value.
    pub origin: Option<String>,
    /// Encoded HTTP/3 `SETTINGS` payload (without frame header) advertised by the client.
    pub settings_payload: Vec<u8>,
    /// Pseudo-headers and HTTP/3 request headers for Extended CONNECT.
    pub headers: Vec<(String, String)>,
}

/// HTTP/3 Extended CONNECT handshake response for WebTransport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebTransportHandshakeResponse {
    /// HTTP status code (`200` indicates WebTransport session established).
    pub status: u16,
    /// Encoded HTTP/3 `SETTINGS` payload (without frame header) advertised by the server.
    pub settings_payload: Vec<u8>,
    /// Negotiated draft header value, if echoed by the server.
    pub draft_version: Option<String>,
}

/// Build the raw HTTP/3 `SETTINGS` payload advertising WebTransport and HTTP/3 datagrams.
pub fn encode_webtransport_settings_payload() -> Vec<u8> {
    let mut payload = Vec::new();
    put_varint(SETTINGS_ENABLE_CONNECT_PROTOCOL, &mut payload);
    put_varint(1, &mut payload);
    put_varint(SETTINGS_H3_DATAGRAM, &mut payload);
    put_varint(1, &mut payload);
    put_varint(SETTINGS_ENABLE_WEBTRANSPORT, &mut payload);
    put_varint(1, &mut payload);
    payload
}

/// Build a full HTTP/3 `SETTINGS` frame advertising WebTransport and HTTP/3 datagrams.
pub fn encode_webtransport_settings_frame() -> Vec<u8> {
    let mut frame = Vec::new();
    put_settings(
        &[
            (SETTINGS_ENABLE_CONNECT_PROTOCOL, 1),
            (SETTINGS_H3_DATAGRAM, 1),
            (SETTINGS_ENABLE_WEBTRANSPORT, 1),
        ],
        &mut frame,
    );
    frame
}

/// Validate a peer's HTTP/3 `SETTINGS` payload for WebTransport capability.
pub fn validate_webtransport_settings(
    settings_payload: &[u8],
    require_datagrams: bool,
) -> Result<(), WebTransportError> {
    let settings = parse_settings(settings_payload)
        .map_err(|_| WebTransportError::HandshakeFailed("malformed HTTP/3 SETTINGS payload"))?;
    let mut wt_enabled = false;
    let mut datagram_enabled = false;
    for (id, value) in settings {
        if id == SETTINGS_ENABLE_WEBTRANSPORT {
            if value > 1 {
                return Err(WebTransportError::HandshakeFailed(
                    "SETTINGS_ENABLE_WEBTRANSPORT must be 0 or 1",
                ));
            }
            wt_enabled = value == 1;
        } else if id == SETTINGS_H3_DATAGRAM {
            if value > 1 {
                return Err(WebTransportError::HandshakeFailed(
                    "SETTINGS_H3_DATAGRAM must be 0 or 1",
                ));
            }
            datagram_enabled = value == 1;
        }
    }
    if !wt_enabled {
        return Err(WebTransportError::HandshakeFailed(
            "peer did not enable SETTINGS_ENABLE_WEBTRANSPORT (0x2b603742)",
        ));
    }
    if require_datagrams && !datagram_enabled {
        return Err(WebTransportError::HandshakeFailed(
            "peer did not enable SETTINGS_H3_DATAGRAM (0x33)",
        ));
    }
    Ok(())
}

/// Validate that a URL is eligible for WebTransport (`https:` only, host present, no fragment).
pub fn validate_webtransport_url(url: &Url) -> Result<(), WebTransportError> {
    if url.scheme() != "https" {
        return Err(WebTransportError::InvalidUrl(
            "WebTransport requires the https scheme",
        ));
    }
    let has_host = match url.host() {
        Some(host) => !host.serialize().is_empty(),
        None => false,
    };
    if !has_host {
        return Err(WebTransportError::InvalidUrl(
            "WebTransport URL must have a host",
        ));
    }
    if url.fragment().is_some() {
        return Err(WebTransportError::InvalidUrl(
            "WebTransport URL must not contain a fragment",
        ));
    }
    Ok(())
}

/// Check that `url` is both a valid WebTransport URL and permitted by `policy`.
pub fn check_origin_policy(
    url: &Url,
    policy: &NetworkPolicy,
    resolve: Option<&Resolver>,
) -> Result<(), WebTransportError> {
    validate_webtransport_url(url)?;
    if policy.route(url).is_some() {
        return Ok(());
    }
    match resolve {
        Some(resolver) => policy
            .address(url, resolver)
            .map(|_| ())
            .map_err(WebTransportError::PolicyDenied),
        None => Err(WebTransportError::PolicyDenied(PolicyError::NotAllowed)),
    }
}

/// Evaluate CSP `connect-src` for a WebTransport target URL.
pub fn check_csp_connect(url: &Url, csp: &CspList, self_origin: &Origin) -> Verdict {
    csp.check_request(url, FetchDirective::Connect, self_origin, 0)
}

/// Enforce CSP `connect-src` for a WebTransport target URL, returning
/// [`WebTransportError::CspBlocked`] if an enforced policy blocks it.
pub fn ensure_csp_connect(
    url: &Url,
    csp: &CspList,
    self_origin: &Origin,
) -> Result<Verdict, WebTransportError> {
    let verdict = check_csp_connect(url, csp, self_origin);
    if verdict.blocked {
        return Err(WebTransportError::CspBlocked);
    }
    Ok(verdict)
}

/// Encode the wire header for a WebTransport bidirectional stream:
/// `[varint(0x41), varint(session_id)]`.
pub fn encode_bidi_stream_header(session_id: u64) -> Result<Vec<u8>, WebTransportError> {
    if session_id > MAX_VARINT {
        return Err(WebTransportError::InvalidFrame(
            "session ID exceeds QUIC varint",
        ));
    }
    let mut out = Vec::with_capacity(16);
    put_varint(WEBTRANSPORT_BIDI_STREAM_SIGNAL, &mut out);
    put_varint(session_id, &mut out);
    Ok(out)
}

/// Decode a WebTransport bidirectional stream header, returning
/// `(session_id, bytes_consumed)`.
pub fn decode_bidi_stream_header(input: &[u8]) -> Result<(u64, usize), WebTransportError> {
    let mut pos = 0usize;
    let signal = get_varint(input, &mut pos).ok_or(WebTransportError::InvalidFrame(
        "truncated bidi stream signal",
    ))?;
    if signal != WEBTRANSPORT_BIDI_STREAM_SIGNAL {
        return Err(WebTransportError::InvalidFrame(
            "expected 0x41 bidi stream signal",
        ));
    }
    let session_id = get_varint(input, &mut pos)
        .ok_or(WebTransportError::InvalidFrame("truncated bidi session ID"))?;
    Ok((session_id, pos))
}

/// Encode the wire header for a WebTransport unidirectional stream:
/// `[varint(0x54), varint(session_id)]`.
pub fn encode_uni_stream_header(session_id: u64) -> Result<Vec<u8>, WebTransportError> {
    if session_id > MAX_VARINT {
        return Err(WebTransportError::InvalidFrame(
            "session ID exceeds QUIC varint",
        ));
    }
    let mut out = Vec::with_capacity(16);
    put_varint(WEBTRANSPORT_UNI_STREAM_TYPE, &mut out);
    put_varint(session_id, &mut out);
    Ok(out)
}

/// Decode a WebTransport unidirectional stream header, returning
/// `(session_id, bytes_consumed)`.
pub fn decode_uni_stream_header(input: &[u8]) -> Result<(u64, usize), WebTransportError> {
    let mut pos = 0usize;
    let stream_type = get_varint(input, &mut pos)
        .ok_or(WebTransportError::InvalidFrame("truncated uni stream type"))?;
    if stream_type != WEBTRANSPORT_UNI_STREAM_TYPE {
        return Err(WebTransportError::InvalidFrame(
            "expected 0x54 uni stream type",
        ));
    }
    let session_id = get_varint(input, &mut pos)
        .ok_or(WebTransportError::InvalidFrame("truncated uni session ID"))?;
    Ok((session_id, pos))
}

/// Encode an HTTP/3 WebTransport datagram (RFC 9297 §2.1):
/// `[varint(session_id / 4), payload...]`, enforcing `max_datagram_size`.
pub fn encode_datagram(
    session_id: u64,
    payload: &[u8],
    max_datagram_size: usize,
) -> Result<Vec<u8>, WebTransportError> {
    if session_id % 4 != 0 || session_id > MAX_VARINT {
        return Err(WebTransportError::InvalidFrame(
            "session ID must be a multiple of 4 within QUIC varint range",
        ));
    }
    let quarter_stream_id = session_id / 4;
    let mut header = Vec::with_capacity(8);
    put_varint(quarter_stream_id, &mut header);
    let total_len = header
        .len()
        .checked_add(payload.len())
        .ok_or(WebTransportError::InvalidFrame("datagram length overflow"))?;
    if total_len > max_datagram_size {
        return Err(WebTransportError::DatagramTooLarge {
            max_bytes: max_datagram_size,
            actual_bytes: total_len,
        });
    }
    let mut frame = Vec::with_capacity(total_len);
    frame.extend_from_slice(&header);
    frame.extend_from_slice(payload);
    Ok(frame)
}

/// Decode an HTTP/3 WebTransport datagram (RFC 9297 §2.1), returning
/// `(session_id, payload)`.
pub fn decode_datagram(
    frame: &[u8],
    max_datagram_size: usize,
) -> Result<(u64, Vec<u8>), WebTransportError> {
    if frame.len() > max_datagram_size {
        return Err(WebTransportError::DatagramTooLarge {
            max_bytes: max_datagram_size,
            actual_bytes: frame.len(),
        });
    }
    let mut pos = 0usize;
    let quarter_stream_id = get_varint(frame, &mut pos).ok_or(WebTransportError::InvalidFrame(
        "truncated datagram quarter-stream-ID",
    ))?;
    let session_id = quarter_stream_id
        .checked_mul(4)
        .filter(|&id| id <= MAX_VARINT)
        .ok_or(WebTransportError::InvalidFrame(
            "quarter-stream-ID overflow",
        ))?;
    Ok((session_id, frame[pos..].to_vec()))
}

/// A bidirectional WebTransport stream with bounded send/receive buffers and
/// explicit flow-control backpressure.
#[derive(Clone, Debug)]
pub struct WebTransportBidiStream {
    stream_id: u64,
    session_id: u64,
    max_buffer_bytes: usize,
    send_buf: VecDeque<u8>,
    recv_buf: VecDeque<u8>,
    send_finished: bool,
    recv_finished: bool,
    reset_error_code: Option<u32>,
}

impl WebTransportBidiStream {
    fn new(stream_id: u64, session_id: u64, max_buffer_bytes: usize) -> Self {
        Self {
            stream_id,
            session_id,
            max_buffer_bytes,
            send_buf: VecDeque::new(),
            recv_buf: VecDeque::new(),
            send_finished: false,
            recv_finished: false,
            reset_error_code: None,
        }
    }

    /// QUIC stream identifier.
    pub fn stream_id(&self) -> u64 {
        self.stream_id
    }

    /// Owning WebTransport session identifier.
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Bytes currently queued in the outbound buffer.
    pub fn buffered_send_bytes(&self) -> usize {
        self.send_buf.len()
    }

    /// Bytes currently queued in the inbound buffer.
    pub fn buffered_recv_bytes(&self) -> usize {
        self.recv_buf.len()
    }

    /// Remaining outbound flow-control window in bytes.
    pub fn available_send_window(&self) -> usize {
        self.max_buffer_bytes.saturating_sub(self.send_buf.len())
    }

    /// Remaining inbound flow-control window in bytes.
    pub fn available_recv_window(&self) -> usize {
        self.max_buffer_bytes.saturating_sub(self.recv_buf.len())
    }

    /// Whether the outbound half has been finished (FIN).
    pub fn is_send_finished(&self) -> bool {
        self.send_finished
    }

    /// Whether the inbound half has received FIN.
    pub fn is_recv_finished(&self) -> bool {
        self.recv_finished
    }

    /// Reset error code if the stream was aborted.
    pub fn reset_error_code(&self) -> Option<u32> {
        self.reset_error_code
    }

    /// Queue `data` for transmission. Atomically fails with
    /// [`WebTransportError::BufferFull`] without mutating the buffer if `data`
    /// exceeds the remaining send window.
    pub fn write(&mut self, data: &[u8]) -> Result<usize, WebTransportError> {
        if self.reset_error_code.is_some() {
            return Err(WebTransportError::StreamClosed("stream was reset"));
        }
        if self.send_finished {
            return Err(WebTransportError::StreamClosed(
                "send half already finished",
            ));
        }
        let available = self.available_send_window();
        if data.len() > available {
            return Err(WebTransportError::BufferFull {
                available,
                attempted: data.len(),
            });
        }
        self.send_buf.extend(data.iter().copied());
        Ok(data.len())
    }

    /// Read up to `max_len` bytes from the inbound buffer.
    pub fn read(&mut self, max_len: usize) -> Result<Vec<u8>, WebTransportError> {
        if self.reset_error_code.is_some() {
            return Err(WebTransportError::StreamClosed("stream was reset"));
        }
        let count = max_len.min(self.recv_buf.len());
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(byte) = self.recv_buf.pop_front() {
                out.push(byte);
            }
        }
        Ok(out)
    }

    /// Mark the outbound half as finished (FIN).
    pub fn finish_send(&mut self) {
        self.send_finished = true;
    }

    /// Reset both directions with an application error code.
    pub fn reset(&mut self, error_code: u32) {
        self.reset_error_code = Some(error_code);
        self.send_finished = true;
        self.recv_finished = true;
        self.send_buf.clear();
        self.recv_buf.clear();
    }

    /// Drain up to `max_len` bytes from the outbound buffer for wire transport.
    pub fn take_outbound(&mut self, max_len: usize) -> Vec<u8> {
        let count = max_len.min(self.send_buf.len());
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(byte) = self.send_buf.pop_front() {
                out.push(byte);
            }
        }
        out
    }

    /// Deliver inbound bytes from the peer, enforcing the inbound buffer bound.
    pub fn push_inbound(&mut self, data: &[u8]) -> Result<usize, WebTransportError> {
        if self.reset_error_code.is_some() {
            return Err(WebTransportError::StreamClosed("stream was reset"));
        }
        if self.recv_finished {
            return Err(WebTransportError::StreamClosed(
                "receive half already finished",
            ));
        }
        let available = self.available_recv_window();
        if data.len() > available {
            return Err(WebTransportError::BufferFull {
                available,
                attempted: data.len(),
            });
        }
        self.recv_buf.extend(data.iter().copied());
        Ok(data.len())
    }

    /// Mark the inbound half as finished (peer sent FIN).
    pub fn mark_recv_finished(&mut self) {
        self.recv_finished = true;
    }
}

/// A unidirectional WebTransport stream (either outbound send-only or inbound
/// receive-only) with a bounded buffer.
#[derive(Clone, Debug)]
pub struct WebTransportUniStream {
    stream_id: u64,
    session_id: u64,
    outbound: bool,
    max_buffer_bytes: usize,
    buf: VecDeque<u8>,
    finished: bool,
    reset_error_code: Option<u32>,
}

impl WebTransportUniStream {
    fn new(stream_id: u64, session_id: u64, outbound: bool, max_buffer_bytes: usize) -> Self {
        Self {
            stream_id,
            session_id,
            outbound,
            max_buffer_bytes,
            buf: VecDeque::new(),
            finished: false,
            reset_error_code: None,
        }
    }

    /// QUIC stream identifier.
    pub fn stream_id(&self) -> u64 {
        self.stream_id
    }

    /// Owning WebTransport session identifier.
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// `true` for locally-opened send streams; `false` for peer-opened receive streams.
    pub fn is_outbound(&self) -> bool {
        self.outbound
    }

    /// Bytes currently buffered in this stream.
    pub fn buffered_bytes(&self) -> usize {
        self.buf.len()
    }

    /// Remaining buffer capacity in bytes.
    pub fn available_window(&self) -> usize {
        self.max_buffer_bytes.saturating_sub(self.buf.len())
    }

    /// Whether FIN has been sent (outbound) or received (inbound).
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Queue `data` on an outbound unidirectional stream.
    pub fn write(&mut self, data: &[u8]) -> Result<usize, WebTransportError> {
        if !self.outbound {
            return Err(WebTransportError::StreamClosed(
                "cannot write to an inbound unidirectional stream",
            ));
        }
        if self.reset_error_code.is_some() {
            return Err(WebTransportError::StreamClosed("stream was reset"));
        }
        if self.finished {
            return Err(WebTransportError::StreamClosed("stream already finished"));
        }
        let available = self.available_window();
        if data.len() > available {
            return Err(WebTransportError::BufferFull {
                available,
                attempted: data.len(),
            });
        }
        self.buf.extend(data.iter().copied());
        Ok(data.len())
    }

    /// Read up to `max_len` bytes from an inbound unidirectional stream.
    pub fn read(&mut self, max_len: usize) -> Result<Vec<u8>, WebTransportError> {
        if self.outbound {
            return Err(WebTransportError::StreamClosed(
                "cannot read from an outbound unidirectional stream",
            ));
        }
        if self.reset_error_code.is_some() {
            return Err(WebTransportError::StreamClosed("stream was reset"));
        }
        let count = max_len.min(self.buf.len());
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(byte) = self.buf.pop_front() {
                out.push(byte);
            }
        }
        Ok(out)
    }

    /// Mark the stream as finished (FIN).
    pub fn finish(&mut self) {
        self.finished = true;
    }

    /// Reset the stream with an application error code.
    pub fn reset(&mut self, error_code: u32) {
        self.reset_error_code = Some(error_code);
        self.finished = true;
        self.buf.clear();
    }

    /// Drain up to `max_len` bytes from an outbound stream for transport.
    pub fn take_outbound(&mut self, max_len: usize) -> Result<Vec<u8>, WebTransportError> {
        if !self.outbound {
            return Err(WebTransportError::StreamClosed(
                "not an outbound unidirectional stream",
            ));
        }
        let count = max_len.min(self.buf.len());
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(byte) = self.buf.pop_front() {
                out.push(byte);
            }
        }
        Ok(out)
    }

    /// Deliver inbound bytes from the peer into an inbound unidirectional stream.
    pub fn push_inbound(&mut self, data: &[u8]) -> Result<usize, WebTransportError> {
        if self.outbound {
            return Err(WebTransportError::StreamClosed(
                "not an inbound unidirectional stream",
            ));
        }
        if self.reset_error_code.is_some() {
            return Err(WebTransportError::StreamClosed("stream was reset"));
        }
        if self.finished {
            return Err(WebTransportError::StreamClosed("stream already finished"));
        }
        let available = self.available_window();
        if data.len() > available {
            return Err(WebTransportError::BufferFull {
                available,
                attempted: data.len(),
            });
        }
        self.buf.extend(data.iter().copied());
        Ok(data.len())
    }
}

/// WebTransport session state machine over HTTP/3.
#[derive(Clone, Debug)]
pub struct WebTransportSession {
    session_id: u64,
    role: SessionRole,
    url: Url,
    config: WebTransportConfig,
    state: WebTransportState,
    bidi_streams: BTreeMap<u64, WebTransportBidiStream>,
    outbound_uni_streams: BTreeMap<u64, WebTransportUniStream>,
    inbound_uni_streams: BTreeMap<u64, WebTransportUniStream>,
    next_bidi_stream_id: u64,
    next_uni_stream_id: u64,
    egress_datagrams: VecDeque<Vec<u8>>,
    ingress_datagrams: VecDeque<Vec<u8>>,
    dropped_datagrams: u64,
}

impl WebTransportSession {
    /// Create a new client-side session in [`WebTransportState::Connecting`].
    pub fn new_client(url: Url, config: WebTransportConfig) -> Result<Self, WebTransportError> {
        validate_webtransport_url(&url)?;
        config.validate()?;
        Ok(Self {
            session_id: 0,
            role: SessionRole::Client,
            url,
            config,
            state: WebTransportState::Connecting,
            bidi_streams: BTreeMap::new(),
            outbound_uni_streams: BTreeMap::new(),
            inbound_uni_streams: BTreeMap::new(),
            // Stream 0 is the Extended CONNECT request stream; client bidi
            // WebTransport streams start at 4, uni streams start at 2.
            next_bidi_stream_id: 4,
            next_uni_stream_id: 2,
            egress_datagrams: VecDeque::new(),
            ingress_datagrams: VecDeque::new(),
            dropped_datagrams: 0,
        })
    }

    /// Create a new server-side session in [`WebTransportState::Connecting`].
    pub fn new_server(
        session_id: u64,
        url: Url,
        config: WebTransportConfig,
    ) -> Result<Self, WebTransportError> {
        validate_webtransport_url(&url)?;
        config.validate()?;
        if session_id % 4 != 0 || session_id > MAX_VARINT {
            return Err(WebTransportError::InvalidFrame(
                "session ID must be a multiple of 4 within QUIC varint range",
            ));
        }
        Ok(Self {
            session_id,
            role: SessionRole::Server,
            url,
            config,
            state: WebTransportState::Connecting,
            bidi_streams: BTreeMap::new(),
            outbound_uni_streams: BTreeMap::new(),
            inbound_uni_streams: BTreeMap::new(),
            // Server-initiated bidi streams: 1, 5, 9...; uni streams: 3, 7, 11...
            next_bidi_stream_id: 1,
            next_uni_stream_id: 3,
            egress_datagrams: VecDeque::new(),
            ingress_datagrams: VecDeque::new(),
            dropped_datagrams: 0,
        })
    }

    /// The HTTP/3 CONNECT stream ID acting as the WebTransport session ID.
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Endpoint role.
    pub fn role(&self) -> SessionRole {
        self.role
    }

    /// Target HTTPS URL.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Session configuration.
    pub fn config(&self) -> &WebTransportConfig {
        &self.config
    }

    /// Current lifecycle state.
    pub fn state(&self) -> &WebTransportState {
        &self.state
    }

    /// Number of currently tracked bidirectional streams.
    pub fn active_bidi_count(&self) -> usize {
        self.bidi_streams.len()
    }

    /// Number of currently tracked outbound unidirectional streams.
    pub fn active_outbound_uni_count(&self) -> usize {
        self.outbound_uni_streams.len()
    }

    /// Number of currently tracked inbound unidirectional streams.
    pub fn active_inbound_uni_count(&self) -> usize {
        self.inbound_uni_streams.len()
    }

    /// Count of datagrams evicted due to bounded queue overflow.
    pub fn dropped_datagrams(&self) -> u64 {
        self.dropped_datagrams
    }

    /// Verify a peer leaf certificate DER against `server_certificate_hashes`.
    /// When no pins are configured, returns `Ok(())` (standard WebPKI applies).
    pub fn verify_server_certificate(&self, cert_der: &[u8]) -> Result<(), WebTransportError> {
        if self.config.server_certificate_hashes.is_empty() {
            return Ok(());
        }
        for pin in &self.config.server_certificate_hashes {
            if pin.matches_cert_der(cert_der) {
                return Ok(());
            }
        }
        Err(WebTransportError::CertificatePinMismatch)
    }

    /// Build the client's HTTP/3 Extended CONNECT request and SETTINGS payload.
    pub fn build_connect_request(
        &self,
        origin: Option<&str>,
    ) -> Result<WebTransportHandshakeRequest, WebTransportError> {
        if self.role != SessionRole::Client {
            return Err(WebTransportError::InvalidState(
                "only clients build Extended CONNECT requests",
            ));
        }
        if self.state != WebTransportState::Connecting {
            return Err(WebTransportError::InvalidState(
                "session must be in Connecting state",
            ));
        }
        let authority = format_authority(&self.url);
        let path = format_path_and_query(&self.url);
        let mut headers = vec![
            (":method".to_owned(), "CONNECT".to_owned()),
            (":protocol".to_owned(), WEBTRANSPORT_PROTOCOL.to_owned()),
            (":scheme".to_owned(), "https".to_owned()),
            (":authority".to_owned(), authority),
            (":path".to_owned(), path),
            (WEBTRANSPORT_DRAFT_HEADER.to_owned(), "1".to_owned()),
        ];
        if let Some(orig) = origin {
            headers.push(("origin".to_owned(), orig.to_owned()));
        }
        Ok(WebTransportHandshakeRequest {
            url: self.url.clone(),
            origin: origin.map(str::to_owned),
            settings_payload: encode_webtransport_settings_payload(),
            headers,
        })
    }

    /// Server-side: validate a client's Extended CONNECT request and transition
    /// from `Connecting` to `Ready`.
    pub fn accept_connect_request(
        &mut self,
        request: &WebTransportHandshakeRequest,
    ) -> Result<WebTransportHandshakeResponse, WebTransportError> {
        if self.role != SessionRole::Server {
            return Err(WebTransportError::InvalidState(
                "only servers accept Extended CONNECT requests",
            ));
        }
        if self.state != WebTransportState::Connecting {
            return Err(WebTransportError::InvalidState(
                "session must be in Connecting state",
            ));
        }
        validate_webtransport_url(&request.url)?;
        validate_webtransport_settings(&request.settings_payload, self.config.require_unreliable)?;
        let has_method = header_equals(&request.headers, ":method", "CONNECT");
        let has_protocol = header_equals(&request.headers, ":protocol", WEBTRANSPORT_PROTOCOL);
        let has_scheme = header_equals(&request.headers, ":scheme", "https");
        if !has_method || !has_protocol || !has_scheme {
            return Err(WebTransportError::HandshakeFailed(
                "missing required Extended CONNECT pseudo-headers",
            ));
        }
        self.state = WebTransportState::Ready;
        Ok(WebTransportHandshakeResponse {
            status: 200,
            settings_payload: encode_webtransport_settings_payload(),
            draft_version: Some("1".to_owned()),
        })
    }

    /// Client-side: validate the server's Extended CONNECT response and
    /// transition from `Connecting` to `Ready`.
    pub fn accept_connect_response(
        &mut self,
        response: &WebTransportHandshakeResponse,
    ) -> Result<(), WebTransportError> {
        if self.role != SessionRole::Client {
            return Err(WebTransportError::InvalidState(
                "only clients accept Extended CONNECT responses",
            ));
        }
        if self.state != WebTransportState::Connecting {
            return Err(WebTransportError::InvalidState(
                "session must be in Connecting state",
            ));
        }
        if response.status != 200 {
            let err = WebTransportError::HandshakeFailed("non-200 Extended CONNECT response");
            self.state = WebTransportState::Failed(err.clone());
            return Err(err);
        }
        if let Err(err) = validate_webtransport_settings(
            &response.settings_payload,
            self.config.require_unreliable,
        ) {
            self.state = WebTransportState::Failed(err.clone());
            return Err(err);
        }
        self.state = WebTransportState::Ready;
        Ok(())
    }

    fn ensure_ready(&self) -> Result<(), WebTransportError> {
        if self.state != WebTransportState::Ready {
            return Err(WebTransportError::InvalidState("session is not Ready"));
        }
        Ok(())
    }

    /// Open a new bidirectional stream, returning `(stream_id, wire_header)`.
    pub fn open_bidi_stream(&mut self) -> Result<(u64, Vec<u8>), WebTransportError> {
        self.ensure_ready()?;
        if self.bidi_streams.len() >= self.config.limits.max_concurrent_bidi_streams {
            return Err(WebTransportError::StreamLimitExceeded {
                direction: StreamDirection::Bidirectional,
                limit: self.config.limits.max_concurrent_bidi_streams,
            });
        }
        let stream_id = self.next_bidi_stream_id;
        let next = stream_id
            .checked_add(4)
            .ok_or(WebTransportError::InvalidFrame("stream ID overflow"))?;
        let header = encode_bidi_stream_header(self.session_id)?;
        let stream = WebTransportBidiStream::new(
            stream_id,
            self.session_id,
            self.config.limits.max_stream_buffer_bytes,
        );
        self.next_bidi_stream_id = next;
        self.bidi_streams.insert(stream_id, stream);
        Ok((stream_id, header))
    }

    /// Accept a peer-initiated bidirectional stream after validating its
    /// `[0x41, session_id]` wire header.
    pub fn accept_bidi_stream(
        &mut self,
        stream_id: u64,
        wire_header: &[u8],
    ) -> Result<u64, WebTransportError> {
        self.ensure_ready()?;
        let (session_id, _) = decode_bidi_stream_header(wire_header)?;
        if session_id != self.session_id {
            return Err(WebTransportError::SessionIdMismatch {
                expected: self.session_id,
                actual: session_id,
            });
        }
        if self.bidi_streams.contains_key(&stream_id) {
            return Err(WebTransportError::InvalidFrame("duplicate stream ID"));
        }
        if self.bidi_streams.len() >= self.config.limits.max_concurrent_bidi_streams {
            return Err(WebTransportError::StreamLimitExceeded {
                direction: StreamDirection::Bidirectional,
                limit: self.config.limits.max_concurrent_bidi_streams,
            });
        }
        let stream = WebTransportBidiStream::new(
            stream_id,
            self.session_id,
            self.config.limits.max_stream_buffer_bytes,
        );
        self.bidi_streams.insert(stream_id, stream);
        Ok(stream_id)
    }

    /// Open a new outbound unidirectional stream, returning `(stream_id, wire_header)`.
    pub fn open_uni_stream(&mut self) -> Result<(u64, Vec<u8>), WebTransportError> {
        self.ensure_ready()?;
        if self.outbound_uni_streams.len() >= self.config.limits.max_concurrent_uni_streams {
            return Err(WebTransportError::StreamLimitExceeded {
                direction: StreamDirection::Unidirectional,
                limit: self.config.limits.max_concurrent_uni_streams,
            });
        }
        let stream_id = self.next_uni_stream_id;
        let next = stream_id
            .checked_add(4)
            .ok_or(WebTransportError::InvalidFrame("stream ID overflow"))?;
        let header = encode_uni_stream_header(self.session_id)?;
        let stream = WebTransportUniStream::new(
            stream_id,
            self.session_id,
            true,
            self.config.limits.max_stream_buffer_bytes,
        );
        self.next_uni_stream_id = next;
        self.outbound_uni_streams.insert(stream_id, stream);
        Ok((stream_id, header))
    }

    /// Accept a peer-initiated unidirectional stream after validating its
    /// `[0x54, session_id]` wire header.
    pub fn accept_uni_stream(
        &mut self,
        stream_id: u64,
        wire_header: &[u8],
    ) -> Result<u64, WebTransportError> {
        self.ensure_ready()?;
        let (session_id, _) = decode_uni_stream_header(wire_header)?;
        if session_id != self.session_id {
            return Err(WebTransportError::SessionIdMismatch {
                expected: self.session_id,
                actual: session_id,
            });
        }
        if self.inbound_uni_streams.contains_key(&stream_id) {
            return Err(WebTransportError::InvalidFrame("duplicate stream ID"));
        }
        if self.inbound_uni_streams.len() >= self.config.limits.max_concurrent_uni_streams {
            return Err(WebTransportError::StreamLimitExceeded {
                direction: StreamDirection::Unidirectional,
                limit: self.config.limits.max_concurrent_uni_streams,
            });
        }
        let stream = WebTransportUniStream::new(
            stream_id,
            self.session_id,
            false,
            self.config.limits.max_stream_buffer_bytes,
        );
        self.inbound_uni_streams.insert(stream_id, stream);
        Ok(stream_id)
    }

    /// Borrow a bidirectional stream by ID.
    pub fn bidi_stream(&self, stream_id: u64) -> Option<&WebTransportBidiStream> {
        self.bidi_streams.get(&stream_id)
    }

    /// Mutably borrow a bidirectional stream by ID.
    pub fn bidi_stream_mut(&mut self, stream_id: u64) -> Option<&mut WebTransportBidiStream> {
        self.bidi_streams.get_mut(&stream_id)
    }

    /// Borrow an outbound unidirectional stream by ID.
    pub fn outbound_uni_stream(&self, stream_id: u64) -> Option<&WebTransportUniStream> {
        self.outbound_uni_streams.get(&stream_id)
    }

    /// Mutably borrow an outbound unidirectional stream by ID.
    pub fn outbound_uni_stream_mut(
        &mut self,
        stream_id: u64,
    ) -> Option<&mut WebTransportUniStream> {
        self.outbound_uni_streams.get_mut(&stream_id)
    }

    /// Borrow an inbound unidirectional stream by ID.
    pub fn inbound_uni_stream(&self, stream_id: u64) -> Option<&WebTransportUniStream> {
        self.inbound_uni_streams.get(&stream_id)
    }

    /// Mutably borrow an inbound unidirectional stream by ID.
    pub fn inbound_uni_stream_mut(&mut self, stream_id: u64) -> Option<&mut WebTransportUniStream> {
        self.inbound_uni_streams.get_mut(&stream_id)
    }

    /// Remove a finished or reset bidirectional stream, freeing its concurrency slot.
    pub fn remove_bidi_stream(&mut self, stream_id: u64) -> Option<WebTransportBidiStream> {
        self.bidi_streams.remove(&stream_id)
    }

    /// Frame and enqueue an outbound datagram, returning the encoded RFC 9297
    /// datagram bytes (quarter-stream-ID prefix + payload).
    pub fn send_datagram(&mut self, payload: &[u8]) -> Result<Vec<u8>, WebTransportError> {
        self.ensure_ready()?;
        let frame = encode_datagram(
            self.session_id,
            payload,
            self.config.limits.max_datagram_size,
        )?;
        let cap = self.config.limits.max_buffered_datagrams;
        if self.egress_datagrams.len() >= cap {
            match self.config.limits.datagram_drop_policy {
                DatagramDropPolicy::DropOldest => {
                    self.egress_datagrams.pop_front();
                    self.dropped_datagrams = self.dropped_datagrams.saturating_add(1);
                }
                DatagramDropPolicy::Reject => {
                    return Err(WebTransportError::DatagramQueueFull { limit: cap });
                }
            }
        }
        self.egress_datagrams.push_back(frame.clone());
        Ok(frame)
    }

    /// Pop the next framed datagram from the egress ring queue.
    pub fn take_egress_datagram(&mut self) -> Option<Vec<u8>> {
        self.egress_datagrams.pop_front()
    }

    /// Decode and enqueue an inbound RFC 9297 datagram frame.
    pub fn receive_datagram_frame(&mut self, frame: &[u8]) -> Result<(), WebTransportError> {
        self.ensure_ready()?;
        let (session_id, payload) = decode_datagram(frame, self.config.limits.max_datagram_size)?;
        if session_id != self.session_id {
            return Err(WebTransportError::SessionIdMismatch {
                expected: self.session_id,
                actual: session_id,
            });
        }
        let cap = self.config.limits.max_buffered_datagrams;
        if self.ingress_datagrams.len() >= cap {
            match self.config.limits.datagram_drop_policy {
                DatagramDropPolicy::DropOldest => {
                    self.ingress_datagrams.pop_front();
                    self.dropped_datagrams = self.dropped_datagrams.saturating_add(1);
                }
                DatagramDropPolicy::Reject => {
                    return Err(WebTransportError::DatagramQueueFull { limit: cap });
                }
            }
        }
        self.ingress_datagrams.push_back(payload);
        Ok(())
    }

    /// Pop the next decoded datagram payload from the ingress ring queue.
    pub fn poll_datagram(&mut self) -> Option<Vec<u8>> {
        self.ingress_datagrams.pop_front()
    }

    /// Initiate graceful close, encoding a `CLOSE_WEBTRANSPORT_SESSION` (`0x2843`)
    /// capsule and transitioning to [`WebTransportState::Closing`]. Rejects
    /// reasons exceeding `limits.max_close_reason_bytes` without mutating state.
    pub fn close(&mut self, error_code: u32, reason: &str) -> Result<Vec<u8>, WebTransportError> {
        if !matches!(
            self.state,
            WebTransportState::Connecting | WebTransportState::Ready
        ) {
            return Err(WebTransportError::InvalidState(
                "session cannot be closed from current state",
            ));
        }
        let info = WebTransportCloseInfo::new(
            error_code,
            reason,
            self.config.limits.max_close_reason_bytes,
        )?;
        let capsule = info.encode_capsule()?;
        self.state = WebTransportState::Closing;
        Ok(capsule)
    }

    /// Initiate graceful close, truncating `reason` at a UTF-8 char boundary
    /// to `limits.max_close_reason_bytes`.
    pub fn close_with_truncated_reason(
        &mut self,
        error_code: u32,
        reason: &str,
    ) -> Result<Vec<u8>, WebTransportError> {
        if !matches!(
            self.state,
            WebTransportState::Connecting | WebTransportState::Ready
        ) {
            return Err(WebTransportError::InvalidState(
                "session cannot be closed from current state",
            ));
        }
        let info = WebTransportCloseInfo::new_truncated(
            error_code,
            reason,
            self.config.limits.max_close_reason_bytes,
        );
        let capsule = info.encode_capsule()?;
        self.state = WebTransportState::Closing;
        Ok(capsule)
    }

    /// Process a peer's `CLOSE_WEBTRANSPORT_SESSION` capsule and transition to
    /// [`WebTransportState::Closed`].
    pub fn receive_close_capsule(
        &mut self,
        capsule: &[u8],
    ) -> Result<WebTransportCloseInfo, WebTransportError> {
        let (info, _) = WebTransportCloseInfo::decode_capsule(capsule)?;
        self.state = WebTransportState::Closed(info.clone());
        Ok(info)
    }

    /// Complete a local close (transitions `Closing` -> `Closed`).
    pub fn complete_close(&mut self, info: WebTransportCloseInfo) -> Result<(), WebTransportError> {
        if self.state != WebTransportState::Closing {
            return Err(WebTransportError::InvalidState(
                "complete_close requires Closing state",
            ));
        }
        self.state = WebTransportState::Closed(info);
        Ok(())
    }

    /// Transition the session to [`WebTransportState::Failed`].
    pub fn fail(&mut self, error: WebTransportError) {
        self.state = WebTransportState::Failed(error);
    }
}

fn header_equals(headers: &[(String, String)], name: &str, expected: &str) -> bool {
    headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case(name) && v == expected)
}

fn format_authority(url: &Url) -> String {
    let mut authority = match url.host() {
        Some(host) => host.serialize(),
        None => String::new(),
    };
    if let Some(port) = url.port() {
        authority.push(':');
        authority.push_str(&port.to_string());
    }
    authority
}

fn format_path_and_query(url: &Url) -> String {
    let mut path = url.pathname();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    path
}

/// An in-memory loopback pair of client and server [`WebTransportSession`]s
/// exercising real HTTP/3 Extended CONNECT settings, stream framing,
/// datagrams, flow-control backpressure, and graceful close capsules.
#[derive(Clone, Debug)]
pub struct WebTransportPair {
    client: WebTransportSession,
    server: WebTransportSession,
}

impl WebTransportPair {
    /// Perform an end-to-end loopback WebTransport handshake over HTTP/3
    /// Extended CONNECT, returning a pair with both sides in
    /// [`WebTransportState::Ready`].
    pub fn connect_pair(
        url: Url,
        client_config: WebTransportConfig,
        server_config: WebTransportConfig,
    ) -> Result<Self, WebTransportError> {
        let mut client = WebTransportSession::new_client(url.clone(), client_config)?;
        let mut server = WebTransportSession::new_server(client.session_id(), url, server_config)?;
        let origin = client.url().origin().serialize();
        let req = client.build_connect_request(Some(&origin))?;
        let resp = server.accept_connect_request(&req)?;
        client.accept_connect_response(&resp)?;
        Ok(Self { client, server })
    }

    /// Borrow the client session.
    pub fn client(&self) -> &WebTransportSession {
        &self.client
    }

    /// Mutably borrow the client session.
    pub fn client_mut(&mut self) -> &mut WebTransportSession {
        &mut self.client
    }

    /// Borrow the server session.
    pub fn server(&self) -> &WebTransportSession {
        &self.server
    }

    /// Mutably borrow the server session.
    pub fn server_mut(&mut self) -> &mut WebTransportSession {
        &mut self.server
    }

    /// Open a client-initiated bidirectional stream and deliver its `0x41` wire
    /// header to the server.
    pub fn open_client_bidi(&mut self) -> Result<u64, WebTransportError> {
        let (stream_id, header) = self.client.open_bidi_stream()?;
        if let Err(err) = self.server.accept_bidi_stream(stream_id, &header) {
            self.client.remove_bidi_stream(stream_id);
            return Err(err);
        }
        Ok(stream_id)
    }

    /// Open a server-initiated bidirectional stream and deliver its `0x41` wire
    /// header to the client.
    pub fn open_server_bidi(&mut self) -> Result<u64, WebTransportError> {
        let (stream_id, header) = self.server.open_bidi_stream()?;
        if let Err(err) = self.client.accept_bidi_stream(stream_id, &header) {
            self.server.remove_bidi_stream(stream_id);
            return Err(err);
        }
        Ok(stream_id)
    }

    /// Open a client-initiated unidirectional stream and deliver its `0x54`
    /// wire header to the server.
    pub fn open_client_uni(&mut self) -> Result<u64, WebTransportError> {
        let (stream_id, header) = self.client.open_uni_stream()?;
        if let Err(err) = self.server.accept_uni_stream(stream_id, &header) {
            self.client.outbound_uni_streams.remove(&stream_id);
            return Err(err);
        }
        Ok(stream_id)
    }

    /// Open a server-initiated unidirectional stream and deliver its `0x54`
    /// wire header to the client.
    pub fn open_server_uni(&mut self) -> Result<u64, WebTransportError> {
        let (stream_id, header) = self.server.open_uni_stream()?;
        if let Err(err) = self.client.accept_uni_stream(stream_id, &header) {
            self.server.outbound_uni_streams.remove(&stream_id);
            return Err(err);
        }
        Ok(stream_id)
    }

    /// Pump buffered bytes (and FIN) on a bidirectional stream from client to server.
    pub fn pump_bidi_client_to_server(
        &mut self,
        stream_id: u64,
    ) -> Result<usize, WebTransportError> {
        let (bytes, fin) = {
            let stream = self
                .client
                .bidi_stream_mut(stream_id)
                .ok_or(WebTransportError::UnknownStream(stream_id))?;
            let max = self
                .server
                .bidi_stream(stream_id)
                .ok_or(WebTransportError::UnknownStream(stream_id))?
                .available_recv_window();
            let data = stream.take_outbound(max);
            let fin = stream.is_send_finished() && stream.buffered_send_bytes() == 0;
            (data, fin)
        };
        let server_stream = self
            .server
            .bidi_stream_mut(stream_id)
            .ok_or(WebTransportError::UnknownStream(stream_id))?;
        let delivered = if bytes.is_empty() {
            0
        } else {
            server_stream.push_inbound(&bytes)?
        };
        if fin {
            server_stream.mark_recv_finished();
        }
        Ok(delivered)
    }

    /// Pump buffered bytes (and FIN) on a bidirectional stream from server to client.
    pub fn pump_bidi_server_to_client(
        &mut self,
        stream_id: u64,
    ) -> Result<usize, WebTransportError> {
        let (bytes, fin) = {
            let stream = self
                .server
                .bidi_stream_mut(stream_id)
                .ok_or(WebTransportError::UnknownStream(stream_id))?;
            let max = self
                .client
                .bidi_stream(stream_id)
                .ok_or(WebTransportError::UnknownStream(stream_id))?
                .available_recv_window();
            let data = stream.take_outbound(max);
            let fin = stream.is_send_finished() && stream.buffered_send_bytes() == 0;
            (data, fin)
        };
        let client_stream = self
            .client
            .bidi_stream_mut(stream_id)
            .ok_or(WebTransportError::UnknownStream(stream_id))?;
        let delivered = if bytes.is_empty() {
            0
        } else {
            client_stream.push_inbound(&bytes)?
        };
        if fin {
            client_stream.mark_recv_finished();
        }
        Ok(delivered)
    }

    /// Pump buffered bytes (and FIN) on a client-to-server unidirectional stream.
    pub fn pump_uni_client_to_server(
        &mut self,
        stream_id: u64,
    ) -> Result<usize, WebTransportError> {
        let max = self
            .server
            .inbound_uni_stream(stream_id)
            .ok_or(WebTransportError::UnknownStream(stream_id))?
            .available_window();
        let (bytes, fin) = {
            let stream = self
                .client
                .outbound_uni_stream_mut(stream_id)
                .ok_or(WebTransportError::UnknownStream(stream_id))?;
            let data = stream.take_outbound(max)?;
            let fin = stream.is_finished() && stream.buffered_bytes() == 0;
            (data, fin)
        };
        let server_stream = self
            .server
            .inbound_uni_stream_mut(stream_id)
            .ok_or(WebTransportError::UnknownStream(stream_id))?;
        let delivered = if bytes.is_empty() {
            0
        } else {
            server_stream.push_inbound(&bytes)?
        };
        if fin {
            server_stream.finish();
        }
        Ok(delivered)
    }

    /// Pump buffered bytes (and FIN) on a server-to-client unidirectional stream.
    pub fn pump_uni_server_to_client(
        &mut self,
        stream_id: u64,
    ) -> Result<usize, WebTransportError> {
        let max = self
            .client
            .inbound_uni_stream(stream_id)
            .ok_or(WebTransportError::UnknownStream(stream_id))?
            .available_window();
        let (bytes, fin) = {
            let stream = self
                .server
                .outbound_uni_stream_mut(stream_id)
                .ok_or(WebTransportError::UnknownStream(stream_id))?;
            let data = stream.take_outbound(max)?;
            let fin = stream.is_finished() && stream.buffered_bytes() == 0;
            (data, fin)
        };
        let client_stream = self
            .client
            .inbound_uni_stream_mut(stream_id)
            .ok_or(WebTransportError::UnknownStream(stream_id))?;
        let delivered = if bytes.is_empty() {
            0
        } else {
            client_stream.push_inbound(&bytes)?
        };
        if fin {
            client_stream.finish();
        }
        Ok(delivered)
    }

    /// Send an RFC 9297 framed datagram from client to server.
    pub fn send_datagram_client_to_server(
        &mut self,
        payload: &[u8],
    ) -> Result<(), WebTransportError> {
        let frame = self.client.send_datagram(payload)?;
        self.client.take_egress_datagram();
        self.server.receive_datagram_frame(&frame)
    }

    /// Send an RFC 9297 framed datagram from server to client.
    pub fn send_datagram_server_to_client(
        &mut self,
        payload: &[u8],
    ) -> Result<(), WebTransportError> {
        let frame = self.server.send_datagram(payload)?;
        self.server.take_egress_datagram();
        self.client.receive_datagram_frame(&frame)
    }

    /// Gracefully close the session from the client side via a
    /// `CLOSE_WEBTRANSPORT_SESSION` (`0x2843`) capsule.
    pub fn close_from_client(
        &mut self,
        error_code: u32,
        reason: &str,
    ) -> Result<WebTransportCloseInfo, WebTransportError> {
        let capsule = self.client.close(error_code, reason)?;
        let info = self.server.receive_close_capsule(&capsule)?;
        self.client.complete_close(info.clone())?;
        Ok(info)
    }

    /// Gracefully close the session from the server side via a
    /// `CLOSE_WEBTRANSPORT_SESSION` (`0x2843`) capsule.
    pub fn close_from_server(
        &mut self,
        error_code: u32,
        reason: &str,
    ) -> Result<WebTransportCloseInfo, WebTransportError> {
        let capsule = self.server.close(error_code, reason)?;
        let info = self.client.receive_close_capsule(&capsule)?;
        self.server.complete_close(info.clone())?;
        Ok(info)
    }
}

// ============================================================================
// Fetch Priorities (WHATWG Fetch `priority` + RFC 9218 HTTP `Priority` header)
// ============================================================================

/// WHATWG Fetch `RequestPriority` / HTML `fetchpriority` hint.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FetchPriority {
    /// Higher relative priority than the destination's default.
    High,
    /// Lower relative priority than the destination's default.
    Low,
    /// Default browser priority for the destination.
    #[default]
    Auto,
}

impl FetchPriority {
    /// Parse a `fetchpriority` attribute or `RequestInit.priority` string
    /// (ASCII case-insensitive).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "high" => Some(Self::High),
            "low" => Some(Self::Low),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    /// Serialize as the canonical lowercase token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Low => "low",
            Self::Auto => "auto",
        }
    }
}

/// Resource destination used for RFC 9218 priority mapping and `103 Early Hints`
/// `as=...` classification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceDestination {
    /// HTML/XML document navigation.
    Document,
    /// Classic or module script.
    Script,
    /// Stylesheet.
    Style,
    /// Image resource.
    Image,
    /// Web font.
    Font,
    /// `fetch()` / XHR / generic data request.
    Fetch,
    /// Audio or video media.
    Media,
    /// Dedicated, shared, or service worker script.
    Worker,
}

impl ResourceDestination {
    /// Parse an Early Hints / `<link rel="preload" as="...">` destination token.
    pub fn parse_as(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "document" | "iframe" => Some(Self::Document),
            "script" => Some(Self::Script),
            "style" => Some(Self::Style),
            "image" => Some(Self::Image),
            "font" => Some(Self::Font),
            "fetch" | "" => Some(Self::Fetch),
            "audio" | "video" | "track" | "media" => Some(Self::Media),
            "worker" | "sharedworker" | "serviceworker" => Some(Self::Worker),
            _ => None,
        }
    }

    /// Convert from [`crate::fetch::Destination`].
    pub fn from_fetch_destination(dest: Destination) -> Self {
        match dest {
            Destination::Document | Destination::Iframe => Self::Document,
            Destination::Script => Self::Script,
            Destination::Style => Self::Style,
            Destination::Image => Self::Image,
            Destination::Font => Self::Font,
            Destination::Empty | Destination::Ping | Destination::WebSocket => Self::Fetch,
            Destination::Audio | Destination::Video | Destination::Track => Self::Media,
            Destination::Worker | Destination::SharedWorker | Destination::ServiceWorker => {
                Self::Worker
            }
        }
    }
}

/// RFC 9218 HTTP `Priority` structured-field parameters (`u=0..=7`, `i`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HttpPriority {
    /// Urgency level (`0` = highest, `7` = lowest, default `3`).
    pub urgency: u8,
    /// Whether the response can be processed incrementally (`i` boolean).
    pub incremental: bool,
}

impl Default for HttpPriority {
    fn default() -> Self {
        Self {
            urgency: 3,
            incremental: false,
        }
    }
}

impl HttpPriority {
    /// Default RFC 9218 urgency (`3`).
    pub const DEFAULT_URGENCY: u8 = 3;
    /// Maximum RFC 9218 urgency value (`7`, lowest priority).
    pub const MAX_URGENCY: u8 = 7;

    /// Construct an [`HttpPriority`], clamping `urgency` to `0..=7`.
    pub fn new(urgency: u8, incremental: bool) -> Self {
        Self {
            urgency: urgency.min(Self::MAX_URGENCY),
            incremental,
        }
    }

    /// Compute the RFC 9218 priority for a [`ResourceDestination`] and
    /// [`FetchPriority`] hint, clamping urgency to `0..=7`.
    pub fn for_resource(destination: ResourceDestination, priority: FetchPriority) -> Self {
        let (base_urgency, incremental): (u8, bool) = match destination {
            ResourceDestination::Document => (0, true),
            ResourceDestination::Style => (0, false),
            ResourceDestination::Font => (1, false),
            ResourceDestination::Script => (2, false),
            ResourceDestination::Worker => (2, false),
            ResourceDestination::Fetch => (3, true),
            ResourceDestination::Image => (4, true),
            ResourceDestination::Media => (5, true),
        };
        let urgency = match priority {
            FetchPriority::Auto => base_urgency,
            FetchPriority::High => base_urgency.saturating_sub(1),
            FetchPriority::Low => base_urgency.saturating_add(2).min(Self::MAX_URGENCY),
        };
        Self::new(urgency, incremental)
    }
}

/// Format an [`HttpPriority`] as an RFC 9218 structured-field `Priority` header
/// value (`u=0..=7` and optional `, i`), clamping urgency to `0..=7`.
pub fn format_priority_header(priority: HttpPriority) -> String {
    let u = priority.urgency.min(HttpPriority::MAX_URGENCY);
    if priority.incremental {
        format!("u={u}, i")
    } else {
        format!("u={u}")
    }
}

/// Parse an RFC 9218 structured-field `Priority` header value into
/// [`HttpPriority`].
///
/// Supports `u=<0..=7>`, `i`, `i=?1`, `i=?0`, optional whitespace, and ignores
/// unknown dictionary members per RFC 9218 §4. Rejects malformed syntax or
/// out-of-range urgency values.
pub fn parse_priority_header(header: &str) -> Result<HttpPriority, WebTransportError> {
    let trimmed = header.trim();
    if trimmed.is_empty() {
        return Ok(HttpPriority::default());
    }
    let mut urgency = HttpPriority::DEFAULT_URGENCY;
    let mut incremental = false;
    let mut members = 0usize;
    for raw_member in trimmed.split(',') {
        let member = raw_member.trim();
        if member.is_empty() {
            return Err(WebTransportError::InvalidPriorityHeader(
                "empty dictionary member",
            ));
        }
        members += 1;
        if members > 32 {
            return Err(WebTransportError::InvalidPriorityHeader(
                "too many dictionary members",
            ));
        }
        // Strip optional RFC 8941 member parameters (`;foo=bar`).
        let core = match member.split_once(';') {
            Some((head, _)) => head.trim(),
            None => member,
        };
        if let Some((key, value)) = core.split_once('=') {
            let key = key.trim();
            let value = value.trim();
            if !is_sf_key(key) {
                return Err(WebTransportError::InvalidPriorityHeader(
                    "invalid structured-field key",
                ));
            }
            if key == "u" {
                let parsed: i32 = value.parse().map_err(|_| {
                    WebTransportError::InvalidPriorityHeader("urgency is not an integer")
                })?;
                if !(0..=7).contains(&parsed) {
                    return Err(WebTransportError::InvalidPriorityHeader(
                        "urgency must be in 0..=7",
                    ));
                }
                urgency = parsed as u8;
            } else if key == "i" {
                match value {
                    "?1" => incremental = true,
                    "?0" => incremental = false,
                    _ => {
                        return Err(WebTransportError::InvalidPriorityHeader(
                            "incremental parameter must be ?0 or ?1",
                        ));
                    }
                }
            }
        } else {
            if !is_sf_key(core) {
                return Err(WebTransportError::InvalidPriorityHeader(
                    "invalid structured-field boolean key",
                ));
            }
            if core == "i" {
                incremental = true;
            } else if core == "u" {
                return Err(WebTransportError::InvalidPriorityHeader(
                    "urgency requires an integer value",
                ));
            }
        }
    }
    Ok(HttpPriority {
        urgency,
        incremental,
    })
}

fn is_sf_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first == b'*') {
        return false;
    }
    bytes.iter().all(|&b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'*')
    })
}

// ============================================================================
// HTTP `103 Early Hints` (RFC 8297) + RFC 8288 `Link` header parsing
// ============================================================================

/// Link relation supported by `103 Early Hints`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EarlyHintRel {
    /// `rel=preload`
    Preload,
    /// `rel=preconnect`
    Preconnect,
    /// `rel=modulepreload`
    ModulePreload,
    /// `rel=dns-prefetch`
    DnsPrefetch,
}

impl EarlyHintRel {
    fn parse(token: &str) -> Option<Self> {
        match token.to_ascii_lowercase().as_str() {
            "preload" => Some(Self::Preload),
            "preconnect" => Some(Self::Preconnect),
            "modulepreload" => Some(Self::ModulePreload),
            "dns-prefetch" => Some(Self::DnsPrefetch),
            _ => None,
        }
    }
}

/// Budgets enforced by [`parse_early_hints`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EarlyHintsLimits {
    /// Maximum number of parsed [`EarlyHint`] entries returned.
    pub max_hints: usize,
    /// Maximum total byte length of all `Link` header values combined.
    pub max_header_bytes: usize,
    /// Maximum number of `;param=value` pairs per link item.
    pub max_params_per_link: usize,
}

impl Default for EarlyHintsLimits {
    fn default() -> Self {
        Self {
            max_hints: 64,
            max_header_bytes: 16 * 1024,
            max_params_per_link: 16,
        }
    }
}

impl EarlyHintsLimits {
    /// Validate that all Early Hints budgets are non-zero.
    pub fn validate(&self) -> Result<(), WebTransportError> {
        if self.max_hints == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_hints must be positive",
            ));
        }
        if self.max_header_bytes == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_header_bytes must be positive",
            ));
        }
        if self.max_params_per_link == 0 {
            return Err(WebTransportError::InvalidConfig(
                "max_params_per_link must be positive",
            ));
        }
        Ok(())
    }
}

/// One parsed `103 Early Hints` resource hint (RFC 8297 / RFC 8288).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EarlyHint {
    /// Relation type (`preload`, `preconnect`, `modulepreload`, `dns-prefetch`).
    pub rel: EarlyHintRel,
    /// Resolved target URL.
    pub href: Url,
    /// Optional `as` resource destination.
    pub as_dest: Option<ResourceDestination>,
    /// Optional `crossorigin` mode (`"anonymous"` or `"use-credentials"`).
    pub crossorigin: Option<String>,
    /// Optional Subresource Integrity `integrity` metadata.
    pub integrity: Option<String>,
    /// Optional MIME `type` attribute.
    pub type_attr: Option<String>,
    /// Optional `fetchpriority` hint (defaults to [`FetchPriority::Auto`]).
    pub fetch_priority: FetchPriority,
}

/// Parse RFC 8288 `Link` headers from an HTTP `103 Early Hints` response
/// (RFC 8297).
///
/// - Rejects any `status != 103` with [`WebTransportError::UnexpectedStatus`].
/// - Enforces `limits.max_header_bytes`, `limits.max_hints`, and
///   `limits.max_params_per_link`.
/// - Resolves relative URI references against `base_url`.
/// - Rejects non-`http`/`https` schemes (such as `javascript:`, `data:`,
///   `file:`) with [`WebTransportError::UnsafeEarlyHintScheme`].
pub fn parse_early_hints(
    status: u16,
    headers: &[(String, String)],
    base_url: &Url,
    limits: &EarlyHintsLimits,
) -> Result<Vec<EarlyHint>, WebTransportError> {
    if status != 103 {
        return Err(WebTransportError::UnexpectedStatus(status));
    }
    limits.validate()?;

    let mut total_header_bytes = 0usize;
    let mut hints = Vec::new();

    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("link") {
            continue;
        }
        total_header_bytes = total_header_bytes.checked_add(value.len()).ok_or(
            WebTransportError::EarlyHintsHeaderTooLarge {
                limit: limits.max_header_bytes,
            },
        )?;
        if total_header_bytes > limits.max_header_bytes {
            return Err(WebTransportError::EarlyHintsHeaderTooLarge {
                limit: limits.max_header_bytes,
            });
        }
        parse_link_header_value(value, base_url, limits, &mut hints)?;
    }

    Ok(hints)
}

fn parse_link_header_value(
    value: &str,
    base_url: &Url,
    limits: &EarlyHintsLimits,
    out: &mut Vec<EarlyHint>,
) -> Result<(), WebTransportError> {
    let bytes = value.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        skip_ows(bytes, &mut i);
        if i >= bytes.len() {
            break;
        }
        // Skip empty comma-separated elements.
        if bytes[i] == b',' {
            i += 1;
            continue;
        }
        if bytes[i] != b'<' {
            return Err(WebTransportError::InvalidEarlyHint(
                "expected '<' at start of Link URI-reference",
            ));
        }
        i += 1;
        let uri_start = i;
        while i < bytes.len() && bytes[i] != b'>' {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(WebTransportError::InvalidEarlyHint(
                "unterminated '<' in Link URI-reference",
            ));
        }
        let uri_ref = value[uri_start..i].trim();
        i += 1; // consume '>'

        let mut rels: Vec<EarlyHintRel> = Vec::new();
        let mut as_dest: Option<ResourceDestination> = None;
        let mut crossorigin: Option<String> = None;
        let mut integrity: Option<String> = None;
        let mut type_attr: Option<String> = None;
        let mut fetch_priority = FetchPriority::Auto;
        let mut param_count = 0usize;

        loop {
            skip_ows(bytes, &mut i);
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b',' {
                i += 1;
                break;
            }
            if bytes[i] != b';' {
                return Err(WebTransportError::InvalidEarlyHint(
                    "expected ';' or ',' after Link URI-reference",
                ));
            }
            i += 1; // consume ';'
            skip_ows(bytes, &mut i);
            if i >= bytes.len() || bytes[i] == b',' {
                if i < bytes.len() && bytes[i] == b',' {
                    i += 1;
                }
                break;
            }
            param_count += 1;
            if param_count > limits.max_params_per_link {
                return Err(WebTransportError::InvalidEarlyHint(
                    "too many Link parameters",
                ));
            }
            let name_start = i;
            while i < bytes.len() && !matches!(bytes[i], b'=' | b';' | b',' | b' ' | b'\t') {
                i += 1;
            }
            let param_name = &value[name_start..i];
            if param_name.is_empty() {
                return Err(WebTransportError::InvalidEarlyHint(
                    "empty Link parameter name",
                ));
            }
            skip_ows(bytes, &mut i);
            let param_value = if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                skip_ows(bytes, &mut i);
                if i < bytes.len() && bytes[i] == b'"' {
                    Some(parse_quoted_string(value, &mut i)?)
                } else {
                    let val_start = i;
                    while i < bytes.len() && !matches!(bytes[i], b';' | b',') {
                        i += 1;
                    }
                    Some(value[val_start..i].trim().to_owned())
                }
            } else {
                None
            };

            if param_name.eq_ignore_ascii_case("rel") {
                if let Some(ref rel_str) = param_value {
                    for token in rel_str.split_ascii_whitespace() {
                        if let Some(rel) = EarlyHintRel::parse(token) {
                            if !rels.contains(&rel) {
                                rels.push(rel);
                            }
                        }
                    }
                }
            } else if param_name.eq_ignore_ascii_case("as") {
                if let Some(ref as_str) = param_value {
                    as_dest = ResourceDestination::parse_as(as_str);
                }
            } else if param_name.eq_ignore_ascii_case("crossorigin") {
                crossorigin = match param_value {
                    None => Some("anonymous".to_owned()),
                    Some(val) if val.is_empty() => Some("anonymous".to_owned()),
                    Some(val) => Some(val.to_ascii_lowercase()),
                };
            } else if param_name.eq_ignore_ascii_case("integrity") {
                integrity = param_value;
            } else if param_name.eq_ignore_ascii_case("type") {
                type_attr = param_value;
            } else if param_name.eq_ignore_ascii_case("fetchpriority") {
                if let Some(ref fp_str) = param_value {
                    if let Some(parsed) = FetchPriority::parse(fp_str) {
                        fetch_priority = parsed;
                    }
                }
            }
        }

        if rels.is_empty() {
            continue;
        }
        if uri_ref.is_empty() {
            return Err(WebTransportError::InvalidEarlyHint(
                "empty Link URI-reference",
            ));
        }
        let resolved = Url::parse(uri_ref, Some(base_url))
            .map_err(|_| WebTransportError::InvalidEarlyHint("invalid Link URI-reference"))?;
        let scheme = resolved.scheme();
        if !matches!(scheme, "http" | "https") {
            return Err(WebTransportError::UnsafeEarlyHintScheme(scheme.to_owned()));
        }

        for rel in rels {
            if out.len() >= limits.max_hints {
                return Err(WebTransportError::TooManyEarlyHints {
                    limit: limits.max_hints,
                });
            }
            out.push(EarlyHint {
                rel,
                href: resolved.clone(),
                as_dest,
                crossorigin: crossorigin.clone(),
                integrity: integrity.clone(),
                type_attr: type_attr.clone(),
                fetch_priority,
            });
        }
    }

    Ok(())
}

fn skip_ows(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t') {
        *i += 1;
    }
}

fn parse_quoted_string(value: &str, i: &mut usize) -> Result<String, WebTransportError> {
    let bytes = value.as_bytes();
    if *i >= bytes.len() || bytes[*i] != b'"' {
        return Err(WebTransportError::InvalidEarlyHint(
            "expected opening quote",
        ));
    }
    *i += 1;
    let mut out = String::new();
    while *i < bytes.len() {
        let ch = value[*i..]
            .chars()
            .next()
            .ok_or(WebTransportError::InvalidEarlyHint(
                "unexpected end of string",
            ))?;
        *i += ch.len_utf8();
        if ch == '"' {
            return Ok(out);
        }
        if ch == '\\' {
            let escaped = value[*i..]
                .chars()
                .next()
                .ok_or(WebTransportError::InvalidEarlyHint(
                    "unterminated escape in quoted string",
                ))?;
            *i += escaped.len_utf8();
            out.push(escaped);
        } else {
            out.push(ch);
        }
    }
    Err(WebTransportError::InvalidEarlyHint(
        "unterminated quoted string in Link header",
    ))
}
