//! HTTP/3 (RFC 9114) over QUIC (ADR 0106): QUIC is the reviewed
//! `quinn-proto` state machine driven by a Rustic thread over a UDP
//! socket; HTTP/3 framing, QPACK (RFC 9204, static table only) and
//! `Alt-Svc` discovery (RFC 7838) are Rustic code.

pub(crate) mod alt_svc;
pub(crate) mod driver;
pub(crate) mod frame;
pub(crate) mod qpack;
