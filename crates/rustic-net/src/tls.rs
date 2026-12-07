//! The TLS adapter (ADR 0051): rustls 0.23 with the `ring` provider,
//! TLS 1.2 and 1.3, and certificate verification by the platform
//! (`rustls-platform-verifier`) or by an explicit root set.
//!
//! There is deliberately no way to skip verification: every
//! [`TlsConfig`] verifies the chain, the validity period and the server
//! name. A failure ends the exchange with
//! [`TransportError::Certificate`](crate::TransportError::Certificate) and
//! is never retried over `http`.
//!
//! On Android the host must initialize the platform verifier's JNI bridge
//! before the first `https` request (MOBILE.md).

use std::fmt;
use std::sync::Arc;

use rustic_url::Url;
use rustls::client::{ResolvesClientCert, WantsClientCert};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, ConfigBuilder, NamedGroup, ProtocolVersion, RootCertStore,
};
use rustls_platform_verifier::BuilderVerifierExt;

use crate::pq_tls;

/// Negotiated TLS parameters inspected after a handshake completes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TlsHandshakeInfo {
    /// Negotiated protocol version (e.g. TLS 1.3 or TLS 1.2).
    pub protocol_version: Option<ProtocolVersion>,
    /// Negotiated key-exchange group (e.g. `NamedGroup::X25519MLKEM768` or
    /// `NamedGroup::X25519`).
    pub key_exchange_group: Option<NamedGroup>,
    /// Whether the negotiated key exchange is standardized post-quantum
    /// hybrid (e.g. `X25519MLKEM768`, FIPS 203 ML-KEM).
    pub is_post_quantum: bool,
}

impl TlsHandshakeInfo {
    /// Inspect a completed [`ClientConnection`].
    pub fn from_connection(conn: &ClientConnection) -> Self {
        let key_exchange_group = conn.negotiated_key_exchange_group().map(|kx| kx.name());
        let is_post_quantum = key_exchange_group.is_some_and(pq_tls::is_post_quantum_group);
        Self {
            protocol_version: conn.protocol_version(),
            key_exchange_group,
            is_post_quantum,
        }
    }
}

/// How `https` certificates are verified. Cheap to clone.
#[derive(Clone)]
pub struct TlsConfig {
    client: Arc<ClientConfig>,
    /// The same verification offering only `http/1.1` (WebSockets).
    http1: Arc<ClientConfig>,
    /// The same verification for QUIC, offering `h3` (ADR 0106).
    quic: Option<Arc<quinn_proto::crypto::rustls::QuicClientConfig>>,
    kind: &'static str,
    post_quantum: bool,
}

impl fmt::Debug for TlsConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsConfig")
            .field("roots", &self.kind)
            .field("post_quantum", &self.post_quantum)
            .finish()
    }
}

/// A TLS configuration could not be built.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TlsSetupError {
    /// The platform verifier is unavailable (for example, Android before
    /// its JNI bridge is initialized).
    Platform,
    /// No certificate could be read from the PEM input.
    NoCertificates,
    /// A PEM certificate is not a usable trust anchor.
    InvalidRoot,
}

impl fmt::Display for TlsSetupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Platform => "the platform certificate verifier is unavailable",
            Self::NoCertificates => "no PEM certificates found",
            Self::InvalidRoot => "a root certificate is not a valid trust anchor",
        })
    }
}

impl std::error::Error for TlsSetupError {}

fn builder(post_quantum: bool) -> rustls::ConfigBuilder<ClientConfig, rustls::WantsVerifier> {
    ClientConfig::builder_with_provider(Arc::new(pq_tls::crypto_provider(post_quantum)))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .expect("provider supports TLS 1.2 and 1.3")
}

fn finish(
    builder: ConfigBuilder<ClientConfig, WantsClientCert>,
    kind: &'static str,
    post_quantum: bool,
    client_cert: Option<Arc<dyn ResolvesClientCert>>,
) -> TlsConfig {
    let mut client = match client_cert {
        Some(resolver) => builder.with_client_cert_resolver(resolver),
        None => builder.with_no_client_auth(),
    };
    // HTTP/2 is preferred where the server offers it (ADR 0098).
    let mut http1 = client.clone();
    http1.alpn_protocols = vec![b"http/1.1".to_vec()];
    let mut quic = client.clone();
    quic.alpn_protocols = vec![b"h3".to_vec()];
    client.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    TlsConfig {
        client: Arc::new(client),
        http1: Arc::new(http1),
        quic: quinn_proto::crypto::rustls::QuicClientConfig::try_from(quic)
            .ok()
            .map(Arc::new),
        kind,
        post_quantum,
    }
}

fn parse_roots_pem(pem: &[u8]) -> Result<RootCertStore, TlsSetupError> {
    let mut roots = RootCertStore::empty();
    let mut count = 0;
    for certificate in CertificateDer::pem_slice_iter(pem) {
        let certificate = certificate.map_err(|_| TlsSetupError::NoCertificates)?;
        roots
            .add(certificate)
            .map_err(|_| TlsSetupError::InvalidRoot)?;
        count += 1;
    }
    if count == 0 {
        return Err(TlsSetupError::NoCertificates);
    }
    Ok(roots)
}

impl TlsConfig {
    /// Verify with the operating system's trust store and policy:
    /// Schannel on Windows, Security.framework on Apple platforms, the
    /// Android system verifier, and system roots with webpki elsewhere.
    ///
    /// Offers standardized post-quantum hybrid `X25519MLKEM768` by default
    /// (ADR 0123) with automatic zero-HRR fallback to classical `X25519`.
    pub fn platform() -> Result<Self, TlsSetupError> {
        Self::platform_with_post_quantum(true)
    }

    /// Like [`Self::platform`], with an explicit post-quantum toggle.
    pub fn platform_with_post_quantum(post_quantum: bool) -> Result<Self, TlsSetupError> {
        let builder = builder(post_quantum)
            .with_platform_verifier()
            .map_err(|_| TlsSetupError::Platform)?;
        Ok(finish(builder, "platform", post_quantum, None))
    }

    /// Verify against exactly the PEM certificates given (enterprise
    /// roots, or a test CA). The platform store is not consulted.
    ///
    /// Offers standardized post-quantum hybrid `X25519MLKEM768` by default
    /// (ADR 0123) with automatic fallback to classical groups.
    pub fn with_roots_pem(pem: &[u8]) -> Result<Self, TlsSetupError> {
        Self::with_roots_pem_post_quantum(pem, true)
    }

    /// Like [`Self::with_roots_pem`], with an explicit post-quantum toggle.
    pub fn with_roots_pem_post_quantum(
        pem: &[u8],
        post_quantum: bool,
    ) -> Result<Self, TlsSetupError> {
        let roots = parse_roots_pem(pem)?;
        Ok(finish(
            builder(post_quantum).with_root_certificates(roots),
            "custom",
            post_quantum,
            None,
        ))
    }

    /// Like [`Self::with_roots_pem`], attaching a TLS client certificate
    /// resolver (e.g. [`crate::auth::PromptingClientCertResolver`]) for mutual
    /// TLS `CertificateRequest` prompts (`web.auth`).
    pub fn with_roots_pem_and_client_cert(
        pem: &[u8],
        resolver: Arc<dyn ResolvesClientCert>,
    ) -> Result<Self, TlsSetupError> {
        let roots = parse_roots_pem(pem)?;
        Ok(finish(
            builder(true).with_root_certificates(roots),
            "custom+mtls",
            true,
            Some(resolver),
        ))
    }

    /// Whether this configuration offers post-quantum `X25519MLKEM768`.
    pub fn post_quantum_enabled(&self) -> bool {
        self.post_quantum
    }

    /// Return the underlying `rustls::ClientConfig` for direct handshake
    /// inspection and tests.
    pub fn client_config(&self) -> Arc<ClientConfig> {
        Arc::clone(&self.client)
    }

    /// Identifies this configuration (clones share it) in connection pool
    /// keys.
    pub(crate) fn id(&self) -> usize {
        Arc::as_ptr(&self.client) as usize
    }

    /// The QUIC client configuration offering `h3`, and its identity for
    /// pool keys. `None` only if the provider lacks the QUIC initial
    /// cipher suite (never with `ring`).
    pub(crate) fn quic(
        &self,
    ) -> Option<(Arc<quinn_proto::crypto::rustls::QuicClientConfig>, usize)> {
        let quic = self.quic.as_ref()?;
        Some((Arc::clone(quic), Arc::as_ptr(quic) as usize))
    }

    /// A client connection for `url`, with the URL host as server name
    /// (SNI for domains; IP addresses are verified against IP SANs).
    pub(crate) fn connect(&self, url: &Url) -> Result<ClientConnection, CertificateError> {
        Self::connect_with(&self.client, url)
    }

    /// Like [`Self::connect`], offering only HTTP/1.1 (the WebSocket
    /// handshake needs an HTTP/1.1 connection).
    pub(crate) fn connect_http1(&self, url: &Url) -> Result<ClientConnection, CertificateError> {
        Self::connect_with(&self.http1, url)
    }

    fn connect_with(
        config: &Arc<ClientConfig>,
        url: &Url,
    ) -> Result<ClientConnection, CertificateError> {
        let host = url.host().ok_or(CertificateError::Other)?;
        let name = match (host.ipv4(), host.ipv6()) {
            (Some(octets), _) => ServerName::IpAddress(std::net::IpAddr::from(octets).into()),
            (_, Some(segments)) => ServerName::IpAddress(std::net::IpAddr::from(segments).into()),
            _ => ServerName::try_from(host.serialize())
                .map_err(|_| CertificateError::NotValidForName)?,
        };
        ClientConnection::new(Arc::clone(config), name).map_err(|_| CertificateError::Other)
    }
}

/// Why a server's certificate was refused. There is no override.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CertificateError {
    /// The chain does not lead to a trusted root.
    UnknownIssuer,
    /// The certificate is expired or not yet valid.
    Expired,
    /// The certificate does not cover the requested host.
    NotValidForName,
    /// The certificate was revoked.
    Revoked,
    /// The certificate is malformed or unsuitable for a TLS server.
    Invalid,
    /// Another verification failure.
    Other,
}

impl fmt::Display for CertificateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::UnknownIssuer => "certificate issuer is not trusted",
            Self::Expired => "certificate is expired or not yet valid",
            Self::NotValidForName => "certificate is not valid for this host",
            Self::Revoked => "certificate was revoked",
            Self::Invalid => "certificate is invalid",
            Self::Other => "certificate verification failed",
        })
    }
}

impl std::error::Error for CertificateError {}

/// What a TLS-level `io::Error` means for the transport.
pub(crate) enum TlsFailure {
    /// Certificate verification failed.
    Certificate(CertificateError),
    /// Any other handshake or record-layer failure.
    Handshake,
}

/// Classify an I/O error raised by rustls, or `None` for a plain socket
/// error.
pub(crate) fn classify(error: &std::io::Error) -> Option<TlsFailure> {
    let tls = error.get_ref()?.downcast_ref::<rustls::Error>()?;
    Some(match tls {
        rustls::Error::InvalidCertificate(reason) => {
            use rustls::CertificateError as Reason;
            TlsFailure::Certificate(match reason {
                Reason::UnknownIssuer
                | Reason::BadSignature
                | Reason::UnhandledCriticalExtension => CertificateError::UnknownIssuer,
                Reason::Expired
                | Reason::ExpiredContext { .. }
                | Reason::NotValidYet
                | Reason::NotValidYetContext { .. } => CertificateError::Expired,
                Reason::NotValidForName | Reason::NotValidForNameContext { .. } => {
                    CertificateError::NotValidForName
                }
                Reason::Revoked => CertificateError::Revoked,
                Reason::BadEncoding
                | Reason::InvalidPurpose
                | Reason::InvalidPurposeContext { .. } => CertificateError::Invalid,
                _ => CertificateError::Other,
            })
        }
        _ => TlsFailure::Handshake,
    })
}
