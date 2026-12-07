//! Integration tests for `web.pq_tls` (ADR 0123):
//! Standardized FIPS 203 ML-KEM-768 hybrid TLS 1.3 (`X25519MLKEM768`, `0x11EC`)
//! end-to-end handshakes, zero-HRR classical `X25519` fallback, `secp256r1`
//! HelloRetryRequest fallback, classical-only policy toggle, and malformed key
//! share rejection.

use std::io::{Read, Write};
use std::sync::Arc;

use rustic_net::pq_tls::{
    self, MLKEM768_CT_LEN, MLKEM768_DK_LEN, MLKEM768_EK_LEN, X25519MLKEM768,
    X25519MLKEM768_CLIENT_SHARE_LEN, X25519MLKEM768_SERVER_SHARE_LEN,
    X25519MLKEM768_SHARED_SECRET_LEN,
};
use rustic_net::tls::{TlsConfig, TlsHandshakeInfo};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConnection, NamedGroup, ProtocolVersion, ServerConfig, ServerConnection};

const CA_PEM: &[u8] = include_bytes!("fixtures/tls/ca.pem");
const GOOD_CERT_PEM: &[u8] = include_bytes!("fixtures/tls/good.pem");
const GOOD_KEY_PEM: &[u8] = include_bytes!("fixtures/tls/good.key");

fn build_server_config(provider: CryptoProvider) -> Arc<ServerConfig> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(GOOD_CERT_PEM)
        .map(|r| r.expect("valid cert PEM"))
        .collect();
    let key = PrivateKeyDer::from_pem_slice(GOOD_KEY_PEM).expect("valid key PEM");
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("server cert");
    Arc::new(config)
}

fn drive_handshake_and_exchange(
    client: &mut ClientConnection,
    server: &mut ServerConnection,
) -> (Vec<u8>, Vec<u8>) {
    let mut c2s = Vec::new();
    let mut s2c = Vec::new();

    for _ in 0..32 {
        while client.wants_write() {
            client.write_tls(&mut c2s).expect("client write_tls");
        }
        if !c2s.is_empty() {
            let mut slice = c2s.as_slice();
            server.read_tls(&mut slice).expect("server read_tls");
            server.process_new_packets().expect("server process");
            c2s.clear();
        }
        while server.wants_write() {
            server.write_tls(&mut s2c).expect("server write_tls");
        }
        if !s2c.is_empty() {
            let mut slice = s2c.as_slice();
            client.read_tls(&mut slice).expect("client read_tls");
            client.process_new_packets().expect("client process");
            s2c.clear();
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            break;
        }
    }
    assert!(!client.is_handshaking(), "client handshake did not finish");
    assert!(!server.is_handshaking(), "server handshake did not finish");

    // Exchange encrypted application data both ways.
    client
        .writer()
        .write_all(b"GET /pq HTTP/1.1\r\n\r\n")
        .unwrap();
    client.write_tls(&mut c2s).unwrap();
    let mut slice = c2s.as_slice();
    server.read_tls(&mut slice).unwrap();
    server.process_new_packets().unwrap();
    let mut server_got = vec![0u8; 64];
    let n = server.reader().read(&mut server_got).unwrap();
    server_got.truncate(n);

    server
        .writer()
        .write_all(b"HTTP/1.1 200 OK\r\n\r\npq-ok")
        .unwrap();
    server.write_tls(&mut s2c).unwrap();
    let mut slice = s2c.as_slice();
    client.read_tls(&mut slice).unwrap();
    client.process_new_packets().unwrap();
    let mut client_got = vec![0u8; 64];
    let m = client.reader().read(&mut client_got).unwrap();
    client_got.truncate(m);

    (server_got, client_got)
}

#[test]
fn tls13_negotiates_x25519mlkem768_hybrid_by_default() {
    let client_cfg = TlsConfig::with_roots_pem(CA_PEM).expect("pq tls config");
    assert!(client_cfg.post_quantum_enabled());

    let server_cfg = build_server_config(pq_tls::crypto_provider(true));
    let mut client = ClientConnection::new(
        client_cfg.client_config(),
        ServerName::try_from("a.test").unwrap(),
    )
    .expect("client conn");
    let mut server = ServerConnection::new(server_cfg).expect("server conn");

    let (server_got, client_got) = drive_handshake_and_exchange(&mut client, &mut server);
    assert_eq!(server_got, b"GET /pq HTTP/1.1\r\n\r\n");
    assert_eq!(client_got, b"HTTP/1.1 200 OK\r\n\r\npq-ok");

    let info = TlsHandshakeInfo::from_connection(&client);
    assert_eq!(info.protocol_version, Some(ProtocolVersion::TLSv1_3));
    assert_eq!(info.key_exchange_group, Some(NamedGroup::X25519MLKEM768));
    assert!(info.is_post_quantum);
    assert_eq!(
        server.negotiated_key_exchange_group().map(|g| g.name()),
        Some(NamedGroup::X25519MLKEM768)
    );
}

#[test]
fn pq_client_falls_back_cleanly_to_classical_x25519_and_secp256r1_hrr() {
    let client_cfg = TlsConfig::with_roots_pem(CA_PEM).expect("pq tls config");

    // 1. Classical X25519-only server (zero-HRR via hybrid_component()).
    let mut x25519_only = rustls::crypto::ring::default_provider();
    x25519_only.kx_groups = vec![rustls::crypto::ring::kx_group::X25519];
    let server_cfg = build_server_config(x25519_only);
    let mut client = ClientConnection::new(
        client_cfg.client_config(),
        ServerName::try_from("a.test").unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(server_cfg).unwrap();
    drive_handshake_and_exchange(&mut client, &mut server);
    let info = TlsHandshakeInfo::from_connection(&client);
    assert_eq!(info.key_exchange_group, Some(NamedGroup::X25519));
    assert!(!info.is_post_quantum);

    // 2. Classical secp256r1-only server (forces TLS 1.3 HelloRetryRequest).
    let mut p256_only = rustls::crypto::ring::default_provider();
    p256_only.kx_groups = vec![rustls::crypto::ring::kx_group::SECP256R1];
    let server_cfg = build_server_config(p256_only);
    let mut client = ClientConnection::new(
        client_cfg.client_config(),
        ServerName::try_from("a.test").unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(server_cfg).unwrap();
    drive_handshake_and_exchange(&mut client, &mut server);
    let info = TlsHandshakeInfo::from_connection(&client);
    assert_eq!(info.key_exchange_group, Some(NamedGroup::secp256r1));
    assert!(!info.is_post_quantum);

    // 3. Explicit classical-only policy toggle disables PQ even against PQ server.
    let classical_cfg = TlsConfig::with_roots_pem_post_quantum(CA_PEM, false).unwrap();
    assert!(!classical_cfg.post_quantum_enabled());
    let pq_server = build_server_config(pq_tls::crypto_provider(true));
    let mut client = ClientConnection::new(
        classical_cfg.client_config(),
        ServerName::try_from("a.test").unwrap(),
    )
    .unwrap();
    let mut server = ServerConnection::new(pq_server).unwrap();
    drive_handshake_and_exchange(&mut client, &mut server);
    let info = TlsHandshakeInfo::from_connection(&client);
    assert_eq!(info.key_exchange_group, Some(NamedGroup::X25519));
    assert!(!info.is_post_quantum);
}

#[test]
fn x25519mlkem768_wire_sizes_and_malformed_share_rejection() {
    assert_eq!(MLKEM768_EK_LEN, 1184);
    assert_eq!(MLKEM768_DK_LEN, 2400);
    assert_eq!(MLKEM768_CT_LEN, 1088);
    assert_eq!(X25519MLKEM768_CLIENT_SHARE_LEN, 1216);
    assert_eq!(X25519MLKEM768_SERVER_SHARE_LEN, 1120);
    assert_eq!(X25519MLKEM768_SHARED_SECRET_LEN, 64);

    assert!(X25519MLKEM768.usable_for_version(ProtocolVersion::TLSv1_3));
    assert!(!X25519MLKEM768.usable_for_version(ProtocolVersion::TLSv1_2));

    let client_kx = X25519MLKEM768.start().expect("client start");
    assert_eq!(client_kx.pub_key().len(), X25519MLKEM768_CLIENT_SHARE_LEN);
    let (hybrid_group, hybrid_share) = client_kx.hybrid_component().expect("hybrid component");
    assert_eq!(hybrid_group, NamedGroup::X25519);
    assert_eq!(hybrid_share.len(), 32);

    // Server rejects truncated client share.
    assert!(X25519MLKEM768.start_and_complete(&[0u8; 64]).is_err());

    // Complete valid server + client exchange and verify identical 64-byte secrets.
    let completed = X25519MLKEM768
        .start_and_complete(client_kx.pub_key())
        .expect("server start_and_complete");
    assert_eq!(completed.pub_key.len(), X25519MLKEM768_SERVER_SHARE_LEN);
    let client_secret = client_kx
        .complete(&completed.pub_key)
        .expect("client complete");
    assert_eq!(
        client_secret.secret_bytes().len(),
        X25519MLKEM768_SHARED_SECRET_LEN
    );
    assert_eq!(
        client_secret.secret_bytes(),
        completed.secret.secret_bytes()
    );
}
