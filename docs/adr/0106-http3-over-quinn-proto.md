# ADR 0106 — HTTP/3 over reviewed quinn-proto, discovered by Alt-Svc

Date: 2026-11-29
Status: Accepted for M9

## Context

M9's network workstream requires HTTP/3 (RFC 9114) "over a reviewed QUIC
transport". QUIC (RFC 9000, 9001, 9002) is a large protocol: packet
protection over TLS 1.3, loss recovery, congestion control, connection
migration, stateless resets and flow control. Writing it from scratch would
take a milestone of its own and duplicate the most security-sensitive code
in the network stack, so the plan always named a reviewed library.

The rest of `rustic-net` uses blocking sockets with one thread per exchange
or connection and no async runtime (ADR 0051, ADR 0052). Any QUIC library
must fit that model, use the already reviewed rustls 0.23.46 with `ring`,
build with Rust 1.85 on every supported target, and not bring an executor.

## Decision

Adopt **quinn-proto 0.11.19** (MIT OR Apache-2.0) in `crates/rustic-net`
with default features off and only `rustls-ring`. quinn-proto is the
state-machine core of Quinn: it does no I/O, owns no threads and needs no
runtime, which is exactly the shape the HTTP/2 client already has. The
`quinn` crate (Tokio integration) and `quinn-udp` (platform socket
extensions) are not used. `bytes` 1.12.1, already in the graph through
wgpu, becomes a direct dependency because quinn-proto's datagram API takes
`BytesMut`.

New packages, all MSRV 1.85 or lower, pure Rust and without build scripts
or native code: quinn-proto, rand 0.10.4, rand_core 0.10.1, rand_pcg
0.10.3, chacha20 0.10.2, cpufeatures 0.3.1, lru-slab 0.1.3, rustc-hash
2.1.3 and tinyvec 1.13.3. Checksums, source revisions, license expressions
and retained notices are in the
[reviewed manifest](../../third_party/rust-dependencies.json). The
`bloom` feature (server-side replay protection), `qlog`, `aws-lc-rs` and
the platform verifier feature are off: verification is the transport's own
`TlsConfig` (ADR 0051), cloned with ALPN `h3`.

Rustic code on top:

* `h3::driver` runs one thread per QUIC connection. It binds a UDP socket
  on an ephemeral port, connects it to the granted address, feeds
  datagrams and timers to quinn-proto and sends what it produces. After
  the handshake it registers in the same `Pool` as HTTP/2, under a key
  with the UDP address and the QUIC configuration, and serves every job
  for that key as a request stream. A stream is only read while its
  delivery queue is short, and QUIC extends a stream's flow-control window
  only as bytes are read, so a slow consumer stops its own stream.
* `h3::frame` is the HTTP/3 frame layer and QUIC variable-length integers;
  `h3::qpack` is QPACK without a dynamic table. Rustic advertises
  `SETTINGS_QPACK_MAX_TABLE_CAPACITY = 0`, so a conforming server never
  sends dynamic references, the encoder and decoder streams carry nothing
  that matters and no field section can block. The encoder uses the
  static table and literals, with the N bit on `authorization` and
  `cookie`.
* The control stream checks SETTINGS first, refuses HTTP/2 settings,
  duplicate critical streams, server push (no MAX_PUSH_ID is ever sent),
  and closure of critical streams, and honours GOAWAY: requests at or
  above its id were not processed and run again over TCP.
* `h3::alt_svc` parses `Alt-Svc` (RFC 7838) on `https` responses over
  HTTP/1.1, HTTP/2 and HTTP/3 and remembers `h3` alternatives per origin
  and connection partition for `ma` seconds (default 24 hours, capped at
  7 days). `clear` and `ma=0` forget them. Alternatives naming another
  host are ignored: the network policy granted this host's address, and
  using the same IP on the advertised UDP port keeps that grant. QUIC
  still verifies the certificate for the origin's name.

**Fallback.** If the QUIC handshake does not complete within
`connect_timeout` (UDP blocked or blackholed, nothing listening, a
certificate QUIC refuses, a broken middlebox), the alternative is marked
broken for 5 minutes, doubling per consecutive failure up to 48 hours, and
every waiting job runs over TCP, where HTTP/2 or HTTP/1.1 reports any real
error (a certificate failure still fails there and is never retried over
`http`). A request the server rejects with `H3_REQUEST_REJECTED` before a
response is retried once over TCP. Racing QUIC against TCP (Happy Eyeballs
for protocols) is TD-261.

**Sandbox.** The network process seccomp filter (ADR 0061) gains `bind`,
which UDP needs for its ephemeral port; `listen` and `accept` stay
refused. The macOS profile already allowed outbound UDP, and the Windows
`internetClient` capability covers it.

The fixture server gains `FixtureServer::start_h3`: the TLS server with
HTTP/2 plus a quinn-proto server on a loopback UDP port that answers from
the same routes and advertises itself with `Alt-Svc`, with options for a
silent (blackholed) port, rejected requests and GOAWAY.

## Alternatives considered

* **quiche** (Cloudflare): C-ABI friendly but builds BoringSSL with CMake,
  which breaks the "no native TLS" rule of ADR 0051 and several CI
  targets.
* **s2n-quic** (AWS): async and runtime-shaped, with a large graph.
* **Quinn with Tokio**: would add an executor to a process that has none.
* **Own QUIC**: possible later, but not before the M9 gate, and it would
  need its own review of loss recovery and congestion control.

## Consequences

* HTTP/3 works for origins that advertise it, in the browser process and
  in the network process (the `Pool`, and so the learned alternatives, are
  shared there).
* QUIC connection migration, 0-RTT and datagrams are off. Connections are
  not resumed across the pool; each new connection pays a full handshake.
* The dependency graph grows by nine packages; updates follow the
  dependency checklist in [DEPENDENCIES.md](../DEPENDENCIES.md).
* Debt: TD-261 (no QUIC/TCP racing; the first attempt to a blackholed
  alternative waits `connect_timeout`), TD-262 (alternatives live only in
  memory and are not persisted with the profile).
