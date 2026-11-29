//! The separately reviewed response-body filter (`rustic.webRequest.
//! filterResponseData`, EXT-06, ADR 0096).
//!
//! A filter sees a response body only when its extension holds the
//! `rustic.responseFilter` permission and a host permission for the
//! response URL. The body passes through in chunks; the extension writes
//! what the page receives instead. The filter is bounded: it buffers at
//! most [`MAX_BUFFERED_BYTES`] of input the extension has not consumed and
//! of output it wrote, and a filter that fails, overflows or is
//! disconnected delivers the *unfiltered remainder* of the body, because
//! a response filter is a content transformation, never an access control
//! (blocking belongs to request filtering). The page only ever receives
//! bytes from this response.

use std::collections::VecDeque;

use rustic_url::Url;

use crate::permissions::{ApiPermission, Grant};

/// Most bytes buffered in either direction.
pub const MAX_BUFFERED_BYTES: usize = 8 << 20;

/// The filter's state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterStatus {
    /// Passing data to the extension.
    Transferring,
    /// The extension closed its output: the rest is discarded.
    Closed,
    /// The extension let go: the rest passes through unfiltered.
    Disconnected,
    /// A limit was exceeded or the extension failed: pass-through.
    Failed,
    /// The body ended.
    Finished,
}

/// Why a filter could not be created or used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterError {
    /// The extension lacks `rustic.responseFilter` or host access.
    NotPermitted,
    /// The filter is no longer transferring.
    NotTransferring,
}

impl std::fmt::Display for FilterError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::NotPermitted => "response filtering is not permitted for this URL",
            Self::NotTransferring => "the response filter is not transferring",
        })
    }
}

impl std::error::Error for FilterError {}

/// One response's filter.
#[derive(Debug)]
pub struct StreamFilter {
    status: FilterStatus,
    to_extension: VecDeque<Vec<u8>>,
    to_extension_bytes: usize,
    output: Vec<u8>,
}

impl StreamFilter {
    /// A filter for a response at `url`, if `grant` allows one.
    pub fn new(grant: &Grant, url: &Url, tab: Option<u64>) -> Result<Self, FilterError> {
        if !grant.has(ApiPermission::ResponseFilter)
            || !grant.has(ApiPermission::WebRequestBlocking)
            || !grant.allows_url(url, tab)
        {
            return Err(FilterError::NotPermitted);
        }
        Ok(Self {
            status: FilterStatus::Transferring,
            to_extension: VecDeque::new(),
            to_extension_bytes: 0,
            output: Vec::new(),
        })
    }

    /// The status.
    pub fn status(&self) -> FilterStatus {
        self.status
    }

    /// A body chunk from the network. Returns bytes to deliver to the page
    /// at once (when the filter no longer transforms).
    pub fn network_data(&mut self, chunk: &[u8]) -> Vec<u8> {
        match self.status {
            FilterStatus::Transferring => {
                if self.to_extension_bytes + chunk.len() > MAX_BUFFERED_BYTES {
                    return self.fail(chunk);
                }
                self.to_extension_bytes += chunk.len();
                self.to_extension.push_back(chunk.to_vec());
                Vec::new()
            }
            FilterStatus::Closed | FilterStatus::Finished => Vec::new(),
            FilterStatus::Disconnected | FilterStatus::Failed => chunk.to_vec(),
        }
    }

    fn fail(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.status = FilterStatus::Failed;
        let mut out = std::mem::take(&mut self.output);
        for pending in self.to_extension.drain(..) {
            out.extend_from_slice(&pending);
        }
        self.to_extension_bytes = 0;
        out.extend_from_slice(chunk);
        out
    }

    /// The chunks waiting for the extension's `ondata`.
    pub fn take_for_extension(&mut self) -> Vec<Vec<u8>> {
        self.to_extension_bytes = 0;
        self.to_extension.drain(..).collect()
    }

    /// The extension's `filter.write(bytes)`.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), FilterError> {
        if self.status != FilterStatus::Transferring {
            return Err(FilterError::NotTransferring);
        }
        if self.output.len() + bytes.len() > MAX_BUFFERED_BYTES {
            self.fail(&[]);
            return Err(FilterError::NotTransferring);
        }
        self.output.extend_from_slice(bytes);
        Ok(())
    }

    /// Bytes the extension wrote, ready for the page.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// `filter.close()`: nothing more reaches the page.
    pub fn close(&mut self) {
        if self.status == FilterStatus::Transferring {
            self.status = FilterStatus::Closed;
            self.to_extension.clear();
            self.to_extension_bytes = 0;
        }
    }

    /// `filter.disconnect()`, a crash or revocation: what the extension has
    /// not consumed passes through unfiltered, and so does the rest.
    pub fn disconnect(&mut self) -> Vec<u8> {
        if self.status != FilterStatus::Transferring {
            return Vec::new();
        }
        self.status = FilterStatus::Disconnected;
        let mut out = std::mem::take(&mut self.output);
        for pending in self.to_extension.drain(..) {
            out.extend_from_slice(&pending);
        }
        self.to_extension_bytes = 0;
        out
    }

    /// The network body ended.
    pub fn network_finished(&mut self) {
        if self.status == FilterStatus::Transferring {
            self.status = FilterStatus::Finished;
        }
    }
}

/// An extension's body transformation: the output, or `Err` when it failed.
pub type Transform<'a> = dyn FnMut(&[u8]) -> Result<Vec<u8>, ()> + 'a;

/// Run a whole buffered body through `transform` (one `ondata` with the
/// whole body), as the CLI and tests use it: the output, or the original
/// body when the filter failed.
pub fn filter_body(
    filter: &mut StreamFilter,
    body: &[u8],
    transform: &mut Transform<'_>,
) -> Vec<u8> {
    let mut delivered = filter.network_data(body);
    for chunk in filter.take_for_extension() {
        match transform(&chunk) {
            Ok(bytes) => {
                if filter.write(&bytes).is_err() {
                    delivered.extend_from_slice(&chunk);
                    return delivered;
                }
            }
            Err(()) => {
                // The extension failed: the original chunk passes through.
                filter.output.clear();
                filter.status = FilterStatus::Failed;
                delivered.extend_from_slice(&chunk);
                return delivered;
            }
        }
    }
    filter.network_finished();
    delivered.extend(filter.take_output());
    delivered
}
