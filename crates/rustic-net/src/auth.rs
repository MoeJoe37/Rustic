//! HTTP authentication (`web.auth`: RFC 9110 §11.6, RFC 7617 Basic,
//! RFC 7616 Digest SHA-256 / MD5) and TLS client certificate selection prompts.
//!
//! Credentials are cached strictly per `(is_proxy, origin_key, realm)` with an
//! explicit entry bound and are never leaked across origins. Client
//! certificate selection uses a host-supplied [`ClientCertPromptHost`] wrapped
//! as a `rustls::client::ResolvesClientCert` adapter so the network layer
//! never auto-discloses a client certificate without host/user policy.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use rustic_url::Url;
use rustls::SignatureScheme;
use rustls::client::ResolvesClientCert;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;

/// Maximum number of cached HTTP auth realms per session.
pub const MAX_CACHED_REALMS: usize = 256;
/// Maximum challenge header length accepted for parsing.
pub const MAX_CHALLENGE_BYTES: usize = 8192;

/// Supported HTTP authentication schemes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthScheme {
    /// RFC 7617 Basic authentication.
    Basic,
    /// RFC 7616 Digest authentication.
    Digest,
}

/// Digest hash algorithm (RFC 7616 §3.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DigestAlgorithm {
    /// `SHA-256` (preferred).
    Sha256,
    /// `SHA-256-sess`.
    Sha256Sess,
    /// Legacy `MD5`.
    Md5,
    /// Legacy `MD5-sess`.
    Md5Sess,
}

impl DigestAlgorithm {
    fn from_token(value: &str) -> Option<Self> {
        match value.to_ascii_uppercase().as_str() {
            "SHA-256" => Some(Self::Sha256),
            "SHA-256-SESS" => Some(Self::Sha256Sess),
            "MD5" => Some(Self::Md5),
            "MD5-SESS" => Some(Self::Md5Sess),
            _ => None,
        }
    }

    fn as_header_token(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA-256",
            Self::Sha256Sess => "SHA-256-sess",
            Self::Md5 => "MD5",
            Self::Md5Sess => "MD5-sess",
        }
    }

    fn is_sess(self) -> bool {
        matches!(self, Self::Sha256Sess | Self::Md5Sess)
    }

    fn hash_hex(self, data: &[u8]) -> String {
        match self {
            Self::Sha256 | Self::Sha256Sess => {
                let d = digest::digest(&digest::SHA256, data);
                hex_lower(d.as_ref())
            }
            Self::Md5 | Self::Md5Sess => hex_lower(&md5(data)),
        }
    }
}

/// A parsed `WWW-Authenticate` or `Proxy-Authenticate` challenge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthChallenge {
    /// Authentication scheme (`Basic` or `Digest`).
    pub scheme: AuthScheme,
    /// Server-declared protection realm.
    pub realm: String,
    /// Digest nonce (empty for Basic).
    pub nonce: String,
    /// Optional Digest opaque token echoed back verbatim.
    pub opaque: Option<String>,
    /// Digest algorithm (defaults to MD5 per RFC 7616 §3.3 when omitted).
    pub algorithm: DigestAlgorithm,
    /// Whether `qop` includes `auth`.
    pub qop_auth: bool,
    /// Whether the server signaled `stale=true` (retry with cached credentials).
    pub stale: bool,
    /// Whether this challenge came from `Proxy-Authenticate` (HTTP 407).
    pub is_proxy: bool,
}

/// User credentials supplied by an [`AuthPromptHost`] or cache.
#[derive(Clone, Eq, PartialEq)]
pub struct Credentials {
    /// Username (may be empty).
    pub username: String,
    /// Password (redacted in `Debug` output).
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Information presented to the browser UI when prompting for HTTP auth.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthPromptRequest {
    /// Target origin or proxy host (`scheme://host:port`).
    pub authority: String,
    /// Realm string from the server challenge (sanitized).
    pub realm: String,
    /// Scheme offered (`Basic` or `Digest`).
    pub scheme: AuthScheme,
    /// Whether this is proxy authentication (HTTP 407).
    pub is_proxy: bool,
    /// Number of prior failed attempts for this realm.
    pub prior_attempts: u32,
}

/// Host callback that prompts the user (or test harness) for HTTP credentials.
pub trait AuthPromptHost: Send + Sync + fmt::Debug {
    /// Prompt the user for credentials. Returning `None` cancels authentication.
    fn prompt_credentials(&self, request: &AuthPromptRequest) -> Option<Credentials>;
}

/// Parse one or more challenges from a `WWW-Authenticate` or
/// `Proxy-Authenticate` header value, selecting the strongest supported scheme
/// (`Digest` SHA-256 > `Digest` MD5 > `Basic`).
pub fn parse_auth_challenges(header: &str, is_proxy: bool) -> Vec<AuthChallenge> {
    if header.len() > MAX_CHALLENGE_BYTES {
        return Vec::new();
    }
    let mut challenges = Vec::new();
    let bytes = header.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        skip_ws_and_commas(bytes, &mut i);
        if i >= bytes.len() {
            break;
        }
        let scheme_start = i;
        while i < bytes.len() && is_token_byte(bytes[i]) {
            i += 1;
        }
        let scheme_raw = &header[scheme_start..i];
        skip_ws(bytes, &mut i);

        let mut params = BTreeMap::new();
        while i < bytes.len() {
            skip_ws(bytes, &mut i);
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b',' {
                i += 1;
                skip_ws(bytes, &mut i);
                // Peek if the next token starts a new scheme (not followed by '=').
                let look = i;
                let mut probe = look;
                while probe < bytes.len() && is_token_byte(bytes[probe]) {
                    probe += 1;
                }
                skip_ws(bytes, &mut probe);
                if probe < bytes.len() && bytes[probe] != b'=' {
                    break;
                }
                continue;
            }
            let key_start = i;
            while i < bytes.len() && is_token_byte(bytes[i]) {
                i += 1;
            }
            let key = header[key_start..i].to_ascii_lowercase();
            skip_ws(bytes, &mut i);
            if i >= bytes.len() || bytes[i] != b'=' {
                // Skip malformed token until comma.
                while i < bytes.len() && bytes[i] != b',' {
                    i += 1;
                }
                continue;
            }
            i += 1; // skip '='
            skip_ws(bytes, &mut i);
            let value = parse_param_value(header, bytes, &mut i);
            if !key.is_empty() {
                params.insert(key, value);
            }
        }

        if scheme_raw.eq_ignore_ascii_case("basic") {
            challenges.push(AuthChallenge {
                scheme: AuthScheme::Basic,
                realm: sanitize_realm(params.get("realm").map(String::as_str).unwrap_or("")),
                nonce: String::new(),
                opaque: None,
                algorithm: DigestAlgorithm::Sha256,
                qop_auth: false,
                stale: false,
                is_proxy,
            });
        } else if scheme_raw.eq_ignore_ascii_case("digest") {
            let Some(nonce) = params.get("nonce").cloned() else {
                continue;
            };
            let algorithm = match params.get("algorithm") {
                Some(raw) => match DigestAlgorithm::from_token(raw) {
                    Some(alg) => alg,
                    None => continue,
                },
                None => DigestAlgorithm::Md5,
            };
            let qop_auth = params.get("qop").is_some_and(|q| {
                q.split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("auth"))
            });
            let stale = params
                .get("stale")
                .is_some_and(|s| s.eq_ignore_ascii_case("true"));
            challenges.push(AuthChallenge {
                scheme: AuthScheme::Digest,
                realm: sanitize_realm(params.get("realm").map(String::as_str).unwrap_or("")),
                nonce,
                opaque: params.get("opaque").cloned(),
                algorithm,
                qop_auth,
                stale,
                is_proxy,
            });
        }
    }

    // Prefer Digest SHA-256 > Digest MD5 > Basic.
    challenges.sort_by_key(|c| match (c.scheme, c.algorithm) {
        (AuthScheme::Digest, DigestAlgorithm::Sha256 | DigestAlgorithm::Sha256Sess) => 0u8,
        (AuthScheme::Digest, DigestAlgorithm::Md5 | DigestAlgorithm::Md5Sess) => 1u8,
        (AuthScheme::Basic, _) => 2u8,
    });
    challenges
}

/// Build an RFC 7617 `Basic` authorization header value.
pub fn format_basic_authorization(credentials: &Credentials) -> String {
    let joined = format!("{}:{}", credentials.username, credentials.password);
    format!("Basic {}", base64_encode(joined.as_bytes()))
}

/// Build an RFC 7616 `Digest` authorization header value.
pub fn format_digest_authorization(
    challenge: &AuthChallenge,
    credentials: &Credentials,
    method: &str,
    request_uri: &str,
    nc: u32,
    cnonce: &str,
) -> String {
    let alg = challenge.algorithm;
    let mut ha1 = alg.hash_hex(
        format!(
            "{}:{}:{}",
            credentials.username, challenge.realm, credentials.password
        )
        .as_bytes(),
    );
    if alg.is_sess() {
        ha1 = alg.hash_hex(format!("{ha1}:{}:{cnonce}", challenge.nonce).as_bytes());
    }
    let ha2 = alg.hash_hex(format!("{method}:{request_uri}").as_bytes());
    let nc_hex = format!("{nc:08x}");

    let response = if challenge.qop_auth {
        alg.hash_hex(format!("{ha1}:{}:{nc_hex}:{cnonce}:auth:{ha2}", challenge.nonce).as_bytes())
    } else {
        alg.hash_hex(format!("{ha1}:{}:{ha2}", challenge.nonce).as_bytes())
    };

    let mut out = format!(
        "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", algorithm={}, response=\"{}\"",
        escape_quoted(&credentials.username),
        escape_quoted(&challenge.realm),
        escape_quoted(&challenge.nonce),
        escape_quoted(request_uri),
        alg.as_header_token(),
        response,
    );
    if challenge.qop_auth {
        out.push_str(&format!(
            ", qop=auth, nc={nc_hex}, cnonce=\"{}\"",
            escape_quoted(cnonce)
        ));
    }
    if let Some(opaque) = &challenge.opaque {
        out.push_str(&format!(", opaque=\"{}\"", escape_quoted(opaque)));
    }
    out
}

/// Generate a random 16-byte lowercase hex `cnonce` using `ring::rand::SystemRandom`.
pub fn generate_cnonce() -> String {
    let mut buf = [0u8; 16];
    let _ = SystemRandom::new().fill(&mut buf);
    hex_lower(&buf)
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct CacheKey {
    is_proxy: bool,
    authority: String,
    realm: String,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    credentials: Credentials,
    nonce_count: u32,
}

/// Bounded per-origin/realm HTTP credential cache.
#[derive(Debug, Default)]
pub struct AuthCredentialCache {
    entries: Mutex<BTreeMap<CacheKey, CacheEntry>>,
}

impl AuthCredentialCache {
    /// Create an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Canonical authority key (`scheme://host:port`) for a URL.
    pub fn authority_key(url: &Url) -> String {
        let scheme = url.scheme();
        let host = url.host().map(|h| h.serialize()).unwrap_or_default();
        let port = url.port().unwrap_or(match scheme {
            "https" => 443,
            "http" => 80,
            _ => 0,
        });
        format!("{scheme}://{host}:{port}")
    }

    /// Store credentials for `(is_proxy, authority, realm)`. Evicts the oldest
    /// lexicographic key if at [`MAX_CACHED_REALMS`].
    pub fn insert(&self, is_proxy: bool, authority: &str, realm: &str, credentials: Credentials) {
        let Ok(mut map) = self.entries.lock() else {
            return;
        };
        let key = CacheKey {
            is_proxy,
            authority: authority.to_owned(),
            realm: realm.to_owned(),
        };
        if !map.contains_key(&key) && map.len() >= MAX_CACHED_REALMS {
            if let Some(first) = map.keys().next().cloned() {
                map.remove(&first);
            }
        }
        map.insert(
            key,
            CacheEntry {
                credentials,
                nonce_count: 0,
            },
        );
    }

    /// Look up cached credentials and increment the Digest `nc` counter.
    pub fn lookup(
        &self,
        is_proxy: bool,
        authority: &str,
        realm: &str,
    ) -> Option<(Credentials, u32)> {
        let Ok(mut map) = self.entries.lock() else {
            return None;
        };
        let key = CacheKey {
            is_proxy,
            authority: authority.to_owned(),
            realm: realm.to_owned(),
        };
        let entry = map.get_mut(&key)?;
        entry.nonce_count = entry.nonce_count.saturating_add(1);
        Some((entry.credentials.clone(), entry.nonce_count))
    }

    /// Remove cached credentials for a realm (e.g. after a non-stale 401/407).
    pub fn remove(&self, is_proxy: bool, authority: &str, realm: &str) {
        if let Ok(mut map) = self.entries.lock() {
            map.remove(&CacheKey {
                is_proxy,
                authority: authority.to_owned(),
                realm: realm.to_owned(),
            });
        }
    }

    /// Clear all cached credentials.
    pub fn clear(&self) {
        if let Ok(mut map) = self.entries.lock() {
            map.clear();
        }
    }

    /// Respond to a 401/407 challenge using cached credentials (on `stale=true`
    /// or first try) or by prompting `host`. Returns the formatted
    /// `Authorization` / `Proxy-Authorization` header value.
    pub fn authorize_challenge(
        &self,
        challenge: &AuthChallenge,
        authority: &str,
        method: &str,
        request_uri: &str,
        prior_attempts: u32,
        host: Option<&dyn AuthPromptHost>,
    ) -> Option<String> {
        let (creds, nc) = if prior_attempts == 0 || challenge.stale {
            if let Some(cached) = self.lookup(challenge.is_proxy, authority, &challenge.realm) {
                cached
            } else {
                let prompt = AuthPromptRequest {
                    authority: authority.to_owned(),
                    realm: challenge.realm.clone(),
                    scheme: challenge.scheme,
                    is_proxy: challenge.is_proxy,
                    prior_attempts,
                };
                let creds = host?.prompt_credentials(&prompt)?;
                self.insert(
                    challenge.is_proxy,
                    authority,
                    &challenge.realm,
                    creds.clone(),
                );
                (creds, 1)
            }
        } else {
            self.remove(challenge.is_proxy, authority, &challenge.realm);
            let prompt = AuthPromptRequest {
                authority: authority.to_owned(),
                realm: challenge.realm.clone(),
                scheme: challenge.scheme,
                is_proxy: challenge.is_proxy,
                prior_attempts,
            };
            let creds = host?.prompt_credentials(&prompt)?;
            self.insert(
                challenge.is_proxy,
                authority,
                &challenge.realm,
                creds.clone(),
            );
            (creds, 1)
        };

        Some(match challenge.scheme {
            AuthScheme::Basic => format_basic_authorization(&creds),
            AuthScheme::Digest => {
                let cnonce = generate_cnonce();
                format_digest_authorization(challenge, &creds, method, request_uri, nc, &cnonce)
            }
        })
    }
}

// ---------------------------------------------------------------------------
// TLS client certificate prompt & rustls ResolvesClientCert adapter
// ---------------------------------------------------------------------------

/// A client identity (certificate chain + private key in PEM) eligible for
/// mutual TLS authentication.
#[derive(Clone)]
pub struct ClientIdentity {
    /// Human-readable label shown in the certificate chooser prompt.
    pub label: String,
    /// PEM-encoded certificate chain (leaf first).
    pub cert_chain_pem: Vec<u8>,
    /// PEM-encoded PKCS#8 / EC / RSA private key.
    pub private_key_pem: Vec<u8>,
}

impl fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientIdentity")
            .field("label", &self.label)
            .field("cert_bytes", &self.cert_chain_pem.len())
            .finish()
    }
}

/// Request delivered to [`ClientCertPromptHost`] when a TLS server sends a
/// `CertificateRequest`.
#[derive(Clone, Debug)]
pub struct ClientCertPromptRequest {
    /// DER-encoded Distinguished Names of CAs accepted by the server.
    pub acceptable_issuers: Vec<Vec<u8>>,
    /// Candidate identities available in the profile/OS key store.
    pub candidates: Vec<String>,
}

/// Host callback that prompts the user to select a TLS client certificate.
pub trait ClientCertPromptHost: Send + Sync + fmt::Debug {
    /// Return the index of the chosen identity from `request.candidates`, or
    /// `None` to decline client authentication (send an empty certificate list).
    fn choose_client_cert(&self, request: &ClientCertPromptRequest) -> Option<usize>;
}

/// `rustls::client::ResolvesClientCert` adapter backed by [`ClientCertPromptHost`].
#[derive(Debug)]
pub struct PromptingClientCertResolver {
    identities: Vec<(String, Arc<CertifiedKey>)>,
    prompt: Arc<dyn ClientCertPromptHost>,
}

impl PromptingClientCertResolver {
    /// Build a resolver from PEM client identities and a prompt host.
    /// Identities whose PEM cannot be loaded by `ring` are rejected with `Err`.
    pub fn new(
        identities: &[ClientIdentity],
        prompt: Arc<dyn ClientCertPromptHost>,
    ) -> Result<Self, &'static str> {
        let key_provider = rustls::crypto::ring::default_provider().key_provider;
        let mut loaded = Vec::with_capacity(identities.len());
        for id in identities {
            let mut chain = Vec::new();
            for cert in CertificateDer::pem_slice_iter(&id.cert_chain_pem) {
                chain.push(cert.map_err(|_| "invalid client certificate PEM")?);
            }
            if chain.is_empty() {
                return Err("client identity contains no certificates");
            }
            let key = PrivateKeyDer::from_pem_slice(&id.private_key_pem)
                .map_err(|_| "invalid client private key PEM")?;
            let signing_key = key_provider
                .load_private_key(key)
                .map_err(|_| "unsupported client private key")?;
            loaded.push((
                id.label.clone(),
                Arc::new(CertifiedKey::new(chain, signing_key)),
            ));
        }
        Ok(Self {
            identities: loaded,
            prompt,
        })
    }
}

impl ResolvesClientCert for PromptingClientCertResolver {
    fn resolve(
        &self,
        root_hint_subjects: &[&[u8]],
        sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        let mut eligible = Vec::new();
        for (label, ck) in &self.identities {
            if ck.key.choose_scheme(sigschemes).is_some() {
                eligible.push((label.clone(), Arc::clone(ck)));
            }
        }
        if eligible.is_empty() {
            return None;
        }
        let request = ClientCertPromptRequest {
            acceptable_issuers: root_hint_subjects.iter().map(|s| s.to_vec()).collect(),
            candidates: eligible.iter().map(|(l, _)| l.clone()).collect(),
        };
        let index = self.prompt.choose_client_cert(&request)?;
        eligible.get(index).map(|(_, ck)| Arc::clone(ck))
    }

    fn has_certs(&self) -> bool {
        !self.identities.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Helpers: header parsing, base64, hex, pure-Rust RFC 1321 MD5 (Digest legacy)
// ---------------------------------------------------------------------------

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t') {
        *i += 1;
    }
}

fn skip_ws_and_commas(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b',') {
        *i += 1;
    }
}

fn parse_param_value(header: &str, bytes: &[u8], i: &mut usize) -> String {
    if *i < bytes.len() && bytes[*i] == b'"' {
        *i += 1;
        let mut out = String::new();
        while *i < bytes.len() {
            let b = bytes[*i];
            *i += 1;
            if b == b'\\' && *i < bytes.len() {
                out.push(bytes[*i] as char);
                *i += 1;
            } else if b == b'"' {
                break;
            } else {
                out.push(b as char);
            }
        }
        out
    } else {
        let start = *i;
        while *i < bytes.len() && bytes[*i] != b',' && !matches!(bytes[*i], b' ' | b'\t') {
            *i += 1;
        }
        header[start..*i].to_owned()
    }
}

fn sanitize_realm(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).take(256).collect()
}

fn escape_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        if !c.is_control() {
            out.push(c);
        }
    }
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn base64_encode(input: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TBL[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TBL[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TBL[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Pure-Rust RFC 1321 MD5 strictly for legacy HTTP Digest (`algorithm=MD5`)
/// interoperability. Never used for TLS, certificates, or password storage.
fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut padded = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in padded.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (idx, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes(chunk[idx * 4..(idx + 1) * 4].try_into().expect("4 bytes"));
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}
