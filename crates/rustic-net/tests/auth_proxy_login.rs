//! Integration tests for P2 Getting Online capabilities:
//! - `web.auth`: HTTP Basic & Digest (SHA-256 / MD5 / stale nonce) challenges,
//!   401/407 credential caching, and TLS mutual-auth client certificate prompts
//! - `web.proxy`: system env / Windows proxy parsing, bypass CIDR/wildcard/`<local>`,
//!   PAC helpers & result parsing, HTTP `CONNECT` & SOCKS5 codecs
//! - `web.login`: third-party cookie policy, Storage Access API grants, and
//!   OAuth popup flow tracking

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustic_net::auth::{
    AuthChallenge, AuthCredentialCache, AuthPromptHost, AuthPromptRequest, AuthScheme,
    ClientCertPromptHost, ClientCertPromptRequest, ClientIdentity, Credentials, DigestAlgorithm,
    PromptingClientCertResolver, format_basic_authorization, format_digest_authorization,
    parse_auth_challenges,
};
use rustic_net::login::{
    CookieAccessDecision, DEFAULT_GRANT_TTL, GrantSource, OAuthPopupTracker,
    StorageAccessGrantStore, ThirdPartyCookiePolicy,
};
use rustic_net::proxy::{
    BypassRule, ConnectResponse, PacHelpers, PacScriptRunner, ProxyConfig, ProxyRoute,
    encode_socks5_auth, encode_socks5_connect, encode_socks5_greeting, format_http_connect,
    parse_http_connect_response, parse_pac_result, parse_socks5_connect_reply,
};
use rustic_net::site::PublicSuffixList;
use rustic_net::tls::TlsConfig;
use rustic_url::Url;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConnection, DigitallySignedStruct, DistinguishedName, Error as TlsError, ServerConfig,
    ServerConnection, SignatureScheme,
};

#[derive(Debug)]
struct AcceptingTestClientVerifier {
    expected_leaf: Vec<u8>,
}

impl ClientCertVerifier for AcceptingTestClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        if end_entity.as_ref() == self.expected_leaf.as_slice() {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(TlsError::General("unexpected client cert".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }
}

const CA_PEM: &[u8] = include_bytes!("fixtures/tls/ca.pem");
const GOOD_CERT_PEM: &[u8] = include_bytes!("fixtures/tls/good.pem");
const GOOD_KEY_PEM: &[u8] = include_bytes!("fixtures/tls/good.key");

#[derive(Debug)]
struct StaticAuthHost {
    creds: Option<Credentials>,
    calls: AtomicUsize,
}

impl AuthPromptHost for StaticAuthHost {
    fn prompt_credentials(&self, _request: &AuthPromptRequest) -> Option<Credentials> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.creds.clone()
    }
}

#[derive(Debug)]
struct TestClientCertHost {
    choice: Option<usize>,
    seen_candidates: Mutex<Vec<String>>,
}

impl ClientCertPromptHost for TestClientCertHost {
    fn choose_client_cert(&self, request: &ClientCertPromptRequest) -> Option<usize> {
        *self.seen_candidates.lock().unwrap() = request.candidates.clone();
        self.choice
    }
}

#[derive(Debug)]
struct MockPacRunner;

impl PacScriptRunner for MockPacRunner {
    fn find_proxy_for_url(&self, _script: &str, _url: &str, host: &str) -> Result<String, String> {
        if PacHelpers::is_plain_host_name(host) || PacHelpers::dns_domain_is(host, ".internal") {
            Ok("DIRECT".to_owned())
        } else {
            Ok("PROXY proxy.corp.example:8080; SOCKS5 10.0.0.5:1080; DIRECT".to_owned())
        }
    }
}

#[test]
fn http_auth_parses_basic_and_digest_challenges_and_caches_per_realm() {
    let header = r#"Basic realm="Fallback", Digest realm="Admin Area", qop="auth", nonce="abc123", opaque="xyz", algorithm=SHA-256"#;
    let challenges = parse_auth_challenges(header, false);
    assert_eq!(challenges.len(), 2);
    // Strongest scheme (Digest SHA-256) is ranked first.
    assert_eq!(challenges[0].scheme, AuthScheme::Digest);
    assert_eq!(challenges[0].algorithm, DigestAlgorithm::Sha256);
    assert_eq!(challenges[0].realm, "Admin Area");
    assert!(challenges[0].qop_auth);
    assert_eq!(challenges[1].scheme, AuthScheme::Basic);

    let creds = Credentials {
        username: "alice".to_owned(),
        password: "secret".to_owned(),
    };
    assert_eq!(format_basic_authorization(&creds), "Basic YWxpY2U6c2VjcmV0");

    let digest_hdr = format_digest_authorization(
        &challenges[0],
        &creds,
        "GET",
        "/protected/data",
        1,
        "0a4f113b",
    );
    assert!(digest_hdr.starts_with("Digest username=\"alice\""));
    assert!(digest_hdr.contains("algorithm=SHA-256"));
    assert!(digest_hdr.contains("qop=auth, nc=00000001"));
    assert!(digest_hdr.contains("opaque=\"xyz\""));

    // Cache prompts once per realm, reuses on stale=true, and re-prompts on failed attempt.
    let cache = AuthCredentialCache::new();
    let host = StaticAuthHost {
        creds: Some(creds),
        calls: AtomicUsize::new(0),
    };
    let authority = AuthCredentialCache::authority_key(
        &Url::parse("https://intranet.example/protected", None).unwrap(),
    );
    assert_eq!(authority, "https://intranet.example:443");

    let first = cache
        .authorize_challenge(
            &challenges[0],
            &authority,
            "GET",
            "/protected",
            0,
            Some(&host),
        )
        .expect("first auth");
    assert!(first.contains("nc=00000001"));
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);

    let mut stale_challenge: AuthChallenge = challenges[0].clone();
    stale_challenge.stale = true;
    stale_challenge.nonce = "fresh-nonce".to_owned();
    let second = cache
        .authorize_challenge(
            &stale_challenge,
            &authority,
            "GET",
            "/protected",
            1,
            Some(&host),
        )
        .expect("stale retry uses cache");
    assert!(second.contains("nonce=\"fresh-nonce\""));
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);

    // Non-stale failure invalidates cache and re-prompts.
    let _third = cache
        .authorize_challenge(
            &challenges[0],
            &authority,
            "GET",
            "/protected",
            1,
            Some(&host),
        )
        .expect("re-prompt");
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn mtls_client_certificate_prompt_selects_or_declines_identity() {
    let identity = ClientIdentity {
        label: "Alice Corporate Smartcard".to_owned(),
        cert_chain_pem: GOOD_CERT_PEM.to_vec(),
        private_key_pem: GOOD_KEY_PEM.to_vec(),
    };

    let server_certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(GOOD_CERT_PEM)
        .map(|r| r.unwrap())
        .collect();
    let client_verifier = Arc::new(AcceptingTestClientVerifier {
        expected_leaf: server_certs[0].as_ref().to_vec(),
    });
    let server_key = PrivateKeyDer::from_pem_slice(GOOD_KEY_PEM).unwrap();
    let server_cfg = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustic_net::pq_tls::crypto_provider(true)))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(client_verifier)
            .with_single_cert(server_certs, server_key)
            .unwrap(),
    );

    // 1. User picks identity 0 -> server receives the client certificate.
    let accept_host = Arc::new(TestClientCertHost {
        choice: Some(0),
        seen_candidates: Mutex::new(Vec::new()),
    });
    let resolver = Arc::new(
        PromptingClientCertResolver::new(std::slice::from_ref(&identity), accept_host.clone())
            .expect("resolver"),
    );
    let tls = TlsConfig::with_roots_pem_and_client_cert(CA_PEM, resolver).unwrap();
    let mut client =
        ClientConnection::new(tls.client_config(), ServerName::try_from("a.test").unwrap())
            .unwrap();
    let mut server = ServerConnection::new(server_cfg.clone()).unwrap();
    let mut buf = Vec::new();
    for _ in 0..32 {
        while client.wants_write() {
            client.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            let mut s = buf.as_slice();
            server.read_tls(&mut s).unwrap();
            server.process_new_packets().unwrap();
            buf.clear();
        }
        while server.wants_write() {
            server.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            let mut s = buf.as_slice();
            client.read_tls(&mut s).unwrap();
            client.process_new_packets().unwrap();
            buf.clear();
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            break;
        }
    }
    assert_eq!(
        *accept_host.seen_candidates.lock().unwrap(),
        vec!["Alice Corporate Smartcard".to_owned()]
    );
    assert!(
        server.peer_certificates().is_some_and(|c| !c.is_empty()),
        "server should receive selected client certificate"
    );

    // 2. User declines prompt -> handshake succeeds anonymously (no cert disclosed).
    let decline_host = Arc::new(TestClientCertHost {
        choice: None,
        seen_candidates: Mutex::new(Vec::new()),
    });
    let resolver =
        Arc::new(PromptingClientCertResolver::new(&[identity], decline_host).expect("resolver"));
    let tls = TlsConfig::with_roots_pem_and_client_cert(CA_PEM, resolver).unwrap();
    let mut client =
        ClientConnection::new(tls.client_config(), ServerName::try_from("a.test").unwrap())
            .unwrap();
    let mut server = ServerConnection::new(server_cfg).unwrap();
    for _ in 0..32 {
        while client.wants_write() {
            client.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            let mut s = buf.as_slice();
            server.read_tls(&mut s).unwrap();
            server.process_new_packets().unwrap();
            buf.clear();
        }
        while server.wants_write() {
            server.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            let mut s = buf.as_slice();
            client.read_tls(&mut s).unwrap();
            client.process_new_packets().unwrap();
            buf.clear();
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            break;
        }
    }
    assert!(server.peer_certificates().is_none_or(<[_]>::is_empty));
}

#[test]
fn system_proxy_bypass_pac_and_tunnel_codecs_work_end_to_end() {
    let cfg = ProxyConfig::from_env_lookup(|key| match key {
        "http_proxy" => Some("http://proxy.corp:8080".to_owned()),
        "https_proxy" => Some("https://tls-proxy.corp:8443".to_owned()),
        "no_proxy" => Some("localhost, .corp.local, 10.0.0.0/8, <local>".to_owned()),
        _ => None,
    });

    assert_eq!(
        cfg.resolve(&Url::parse("https://example.org/", None).unwrap(), None),
        vec![ProxyRoute::Https {
            host: "tls-proxy.corp".to_owned(),
            port: 8443
        }]
    );
    assert_eq!(
        cfg.resolve(&Url::parse("http://example.org/", None).unwrap(), None),
        vec![ProxyRoute::Http {
            host: "proxy.corp".to_owned(),
            port: 8080
        }]
    );
    assert_eq!(
        cfg.resolve(&Url::parse("https://api.corp.local/", None).unwrap(), None),
        vec![ProxyRoute::Direct]
    );
    assert_eq!(
        cfg.resolve(&Url::parse("http://10.42.1.5/", None).unwrap(), None),
        vec![ProxyRoute::Direct]
    );
    assert_eq!(
        cfg.resolve(&Url::parse("http://intranet/", None).unwrap(), None),
        vec![ProxyRoute::Direct]
    );

    // Windows registry string parsing.
    let win = ProxyConfig::from_windows_settings(
        "http=127.0.0.1:8080;https=127.0.0.1:8443;socks=127.0.0.1:1080",
        "*.internal;<local>",
    );
    assert!(
        BypassRule::parse("10.0.0.0/8")
            .unwrap()
            .matches("10.1.2.3", 80)
    );
    assert_eq!(
        win.resolve(
            &Url::parse("https://www.rust-lang.org/", None).unwrap(),
            None
        ),
        vec![ProxyRoute::Http {
            host: "127.0.0.1".to_owned(),
            port: 8443
        }]
    );

    // PAC resolution & helpers.
    let mut pac_cfg = ProxyConfig::direct();
    pac_cfg.pac_script = Some("function FindProxyForURL(u, h) { return 'DIRECT'; }".to_owned());
    assert_eq!(
        pac_cfg.resolve(
            &Url::parse("https://shop.example/", None).unwrap(),
            Some(&MockPacRunner)
        ),
        vec![
            ProxyRoute::Http {
                host: "proxy.corp.example".to_owned(),
                port: 8080
            },
            ProxyRoute::Socks5 {
                host: "10.0.0.5".to_owned(),
                port: 1080
            },
            ProxyRoute::Direct
        ]
    );
    assert!(PacHelpers::sh_exp_match("docs.example.org", "*.example.*"));
    assert!(PacHelpers::is_in_net(
        "192.168.1.44",
        "192.168.1.0",
        "255.255.255.0"
    ));
    assert_eq!(parse_pac_result("PROXY a.test:3128; DIRECT").len(), 2);

    // HTTP CONNECT + 407 parsing + header injection rejection.
    let req = format_http_connect("example.org", 443, Some("Basic dXNlcjpwYXNz")).unwrap();
    let req_str = std::str::from_utf8(&req).unwrap();
    assert!(req_str.starts_with("CONNECT example.org:443 HTTP/1.1\r\n"));
    assert!(req_str.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
    assert!(format_http_connect("bad\r\nhost", 443, None).is_err());

    assert_eq!(
        parse_http_connect_response(
            b"HTTP/1.1 407 Proxy Auth Required\r\nProxy-Authenticate: Basic realm=\"Corp\"\r\n\r\n"
        )
        .unwrap(),
        ConnectResponse {
            status: 407,
            proxy_authenticate: Some("Basic realm=\"Corp\"".to_owned())
        }
    );

    // SOCKS5 wire codecs.
    assert_eq!(encode_socks5_greeting(true), vec![5, 2, 0, 2]);
    assert_eq!(
        encode_socks5_auth("u", "p").unwrap(),
        vec![1, 1, b'u', 1, b'p']
    );
    let socks_req = encode_socks5_connect("example.org", 443).unwrap();
    assert_eq!(&socks_req[0..5], &[5, 1, 0, 3, 11]);
    assert!(parse_socks5_connect_reply(&[5, 0, 0, 1, 127, 0, 0, 1, 0x01, 0xbb]).is_ok());
    assert!(parse_socks5_connect_reply(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).is_err());
}

#[test]
fn third_party_cookie_policy_storage_access_and_oauth_popup_sign_in_flow() {
    let psl = PublicSuffixList::default();
    let now = Instant::now();
    let mut grants = StorageAccessGrantStore::new(ThirdPartyCookiePolicy::BlockWithStorageAccess);

    let rp_url = Url::parse("https://app.shop.example/login", None).unwrap();
    let idp_url = Url::parse("https://accounts.idp.example/oauth/authorize", None).unwrap();
    let same_site_api = Url::parse("https://api.shop.example/session", None).unwrap();

    // First-party is allowed; cross-site IDP starts PartitionedOnly.
    assert_eq!(
        grants.decide_cookie_access(&rp_url, &same_site_api, &psl, now),
        CookieAccessDecision::FirstParty
    );
    assert_eq!(
        grants.decide_cookie_access(&rp_url, &idp_url, &psl, now),
        CookieAccessDecision::PartitionedOnly
    );

    // OAuth popup requires transient user activation.
    let mut popups = OAuthPopupTracker::new();
    assert!(popups.open_popup(&rp_url, &idp_url, false, false).is_none());
    let flow = popups
        .open_popup(&rp_url, &idp_url, true, false)
        .expect("activated popup");
    assert_eq!(popups.active_count(), 1);

    // Wrong targetOrigin is rejected; matching opener origin completes flow and grants temporary SAA.
    assert!(
        popups
            .complete_post_message(
                flow.popup_id,
                "https://evil.example",
                &rp_url,
                &psl,
                &mut grants,
                now
            )
            .is_err()
    );
    popups
        .complete_post_message(
            flow.popup_id,
            "https://app.shop.example",
            &rp_url,
            &psl,
            &mut grants,
            now,
        )
        .expect("matching opener origin");
    assert_eq!(
        grants.decide_cookie_access(&rp_url, &idp_url, &psl, now),
        CookieAccessDecision::AllowedThirdParty
    );
    assert_eq!(
        grants.grant_source("https://shop.example", "https://accounts.idp.example", now),
        Some(GrantSource::OAuthPopupFlow)
    );
    assert!(popups.close_popup(flow.popup_id));
    assert_eq!(popups.active_count(), 0);

    // Explicit Storage Access API grant & expiry / BlockAll override.
    let later = now + Duration::from_secs(3600);
    assert_eq!(
        grants.decide_cookie_access(&rp_url, &idp_url, &psl, later),
        CookieAccessDecision::PartitionedOnly
    );
    assert!(grants.grant(
        "https://shop.example",
        "https://accounts.idp.example",
        GrantSource::StorageAccessApi,
        DEFAULT_GRANT_TTL,
        later,
    ));
    assert_eq!(
        grants.decide_cookie_access(&rp_url, &idp_url, &psl, later),
        CookieAccessDecision::AllowedThirdParty
    );
    grants.set_policy(ThirdPartyCookiePolicy::BlockAll);
    assert_eq!(
        grants.decide_cookie_access(&rp_url, &idp_url, &psl, later),
        CookieAccessDecision::PartitionedOnly
    );
}
