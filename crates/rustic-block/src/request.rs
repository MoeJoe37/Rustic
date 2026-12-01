//! The facts about a request that filters decide on.

use rustic_net::site::PublicSuffixList;
use rustic_url::Url;

use crate::filter::{TypeMask, types};

/// A request as the matchers see it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockRequest {
    /// The URL as serialized.
    pub url: String,
    /// The URL lowercased (for case-insensitive patterns).
    pub url_lower: String,
    /// The request's host (lowercase, no brackets for IPv6).
    pub host: String,
    /// The request host's registrable domain (or the host).
    pub domain: String,
    /// The requesting document's URL (the request itself for a top-level
    /// navigation).
    pub document_url: String,
    /// The document's host.
    pub document_host: String,
    /// The document host's registrable domain.
    pub document_domain: String,
    /// The request type bit.
    pub kind: TypeMask,
    /// Whether the request is to another site than the document.
    pub third_party: bool,
    /// The method (uppercase).
    pub method: String,
}

/// The host of a URL in matcher form.
pub fn host_text(url: &Url) -> String {
    let host = url.host().map(|host| host.serialize()).unwrap_or_default();
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

/// The registrable domain of `host`, or `host` itself (IP addresses,
/// single labels, public suffixes).
pub fn domain_of(psl: &PublicSuffixList, host: &str) -> String {
    psl.registrable_domain(host).unwrap_or(host).to_owned()
}

impl BlockRequest {
    /// The facts for a request to `url` of type `kind` made by the document
    /// at `document` (`None`: a browser-initiated top-level navigation).
    pub fn new(
        psl: &PublicSuffixList,
        url: &Url,
        document: Option<&Url>,
        kind: TypeMask,
        method: &str,
    ) -> Self {
        let host = host_text(url);
        let domain = domain_of(psl, &host);
        let (document_url, document_host) = match document {
            Some(document) => (document.serialize(), host_text(document)),
            None => (url.serialize(), host.clone()),
        };
        let document_domain = domain_of(psl, &document_host);
        let third_party =
            kind != types::DOCUMENT && document.is_some() && domain != document_domain;
        Self {
            url: url.serialize(),
            url_lower: url.serialize().to_ascii_lowercase(),
            domain,
            host,
            document_url,
            document_host,
            document_domain,
            kind,
            third_party,
            method: method.to_ascii_uppercase(),
        }
    }

    /// The same request with another URL (after an internal redirect).
    pub fn with_url(&self, psl: &PublicSuffixList, url: &Url) -> Self {
        let host = host_text(url);
        let domain = domain_of(psl, &host);
        let third_party = self.kind != types::DOCUMENT && domain != self.document_domain;
        Self {
            url: url.serialize(),
            url_lower: url.serialize().to_ascii_lowercase(),
            domain,
            host,
            third_party,
            ..self.clone()
        }
    }
}
