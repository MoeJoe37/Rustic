//! Rustic-native Manifest V2 extensions (M9 EXT-01–10, ADR 0102).
//!
//! The crate is the browser side of the extension platform:
//!
//! - [`manifest`] and [`package`]: the Rustic MV2 manifest schema, the
//!   signed `.rpkg` package format and key-derived extension IDs;
//! - [`permissions`]: API and host permissions and the live, revocable grant;
//! - [`messaging`] and [`storage`]: attributed bounded messaging and
//!   `storage.local`;
//! - [`background`]: persistent and event background pages, suspension,
//!   crash restarts and OS suspension;
//! - [`web_request`] and [`response_filter`]: blocking `webRequest` with
//!   deterministic multi-extension precedence, and the reviewed body filter;
//! - [`broker`]: the network-broker interceptor that runs request hooks
//!   across threads with deadlines;
//! - [`updates`] and [`ui`]: signed updates, revocation, trusted prompts,
//!   actions and developer diagnostics;
//! - [`runtime`] and [`host`]: the `rustic.*` JavaScript API and the
//!   in-process extension host that runs background pages and content
//!   scripts in isolated worlds ([`rustic_engine::IsolatedWorld`]).
//!
//! Renderers never decide authority: every request is attributed to the
//! context the browser registered and checked against the live grant.

#![warn(missing_docs)]

pub mod api_surface;
pub mod background;
pub mod broker;
pub mod host;
pub mod manifest;
pub mod messaging;
pub mod package;
pub mod pattern;
pub mod permissions;
pub mod response_filter;
pub mod runtime;
pub mod storage;
pub mod system;
pub mod ui;
pub mod updates;
pub mod web_request;
