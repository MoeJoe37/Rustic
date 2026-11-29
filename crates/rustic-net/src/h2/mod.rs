//! HTTP/2 (RFC 9113) as Rustic code: HPACK (RFC 7541), framing and a
//! client connection that multiplexes exchanges over one pooled TLS
//! connection per origin and partition (ADR 0098).

pub(crate) mod client;
pub(crate) mod frame;
pub(crate) mod hpack;
pub(crate) mod pool;

pub use pool::Pool;
