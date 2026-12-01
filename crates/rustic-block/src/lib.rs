//! Rustic Block: an original Rust implementation of the uBlock Origin
//! filtering model for Rustic (BLK-01 to BLK-08, ADR 0102).
//!
//! The filter syntax and decision semantics follow uBlock Origin's
//! documentation at the pinned upstream revision ([`matrix::UPSTREAM`]); no
//! upstream code, filter list or resource is copied. The engine runs in the
//! network broker as a [`rustic_net::intercept::RequestInterceptor`]
//! ([`engine::BlockEngine`]), so every hop of every fetch (documents,
//! subresources, workers, WebSockets and redirects) is decided before it is
//! sent, and cosmetic filters and scriptlets are applied to documents
//! through an isolated world and the page world ([`content`]).
//!
//! Filter lists are hostile data: every line is bounded, parse failures
//! skip the line, regular expressions use the engine's bounded matcher,
//! list updates are authenticated, compiled into a new index and published
//! atomically, and a failed update keeps the last known good lists
//! ([`lists`]).

pub mod content;
pub mod cosmetic;
pub mod dashboard;
pub mod dynamic;
pub mod engine;
pub mod filter;
pub mod lists;
pub mod logger;
pub mod matrix;
pub mod network;
pub mod procedural;
pub mod request;
pub mod resources;
