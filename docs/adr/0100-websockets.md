# ADR 0100 — WebSockets over the transport's policy and TLS

Date: 2026-11-29
Status: Accepted for M9

## Context

M9's network workstream requires WebSockets (RFC 6455) and the WebSocket
interface. A WebSocket is a long-lived, bidirectional connection, unlike a
Fetch exchange, so it needs its own connection thread and API, but it must
obey the same authority rules: the broker policy, public-address checks and
certificate verification without bypass.

## Decision

`rustic_net::websocket` is Rustic code. `Transport::open_websocket` maps
`ws`/`wss` to `http`/`https` (RFC 6455 §3), checks the policy and resolver
exactly like `Transport::start`, and starts a thread that connects, runs the
opening handshake over HTTP/1.1 (TLS offers only `http/1.1` by ALPN, so an
HTTP/2 server never captures the connection) and serves the connection.

The handshake sends a random 16-byte key and accepts only `101` with
`Upgrade: websocket`, an `upgrade` connection token, the exact
`Sec-WebSocket-Accept`, at most one offered subprotocol and no extensions.
The connection masks every frame it sends with a fresh key from the system
CSPRNG, refuses masked or malformed server frames (close 1002), invalid
UTF-8 text (1007) and messages over `max_body_bytes` (1009), answers pings,
reassembles fragments with interleaved control frames, and runs the closing
handshake with a timeout of `idle_timeout`. Received messages are queued
within `buffer_window` bytes; above that the thread stops reading the socket,
so a slow consumer pushes back on the server through TCP. Dropping the
handle closes with 1001.

The fixture server gains a scripted WebSocket echo mode
(`FixtureServer::start_websocket`, `start_websocket_tls`).

## The script interface and the host task source

`WebSocket`, `MessageEvent` and `CloseEvent` live in `rustic-bindings`; the
connection is the embedder's (`WebSocketHost::connect` returns a
`ScriptWebSocket`, implemented by `rustic_net::websocket::WebSocket` and by
the CLI's brokered socket). Events reach script through a host task source
that any native interface can use: `WindowScheduler::queue_task(agent, run,
datum)` roots `datum` and queues `Task::Native`, which the engine runs as
its own task followed by a microtask checkpoint. The event loop calls
`ScriptedDocument::poll_host_sources` between tasks; each poll takes at most
one event per socket, so an unrun task holds the socket's next event in the
connection's bounded queue and reading stops there.

In a split run the renderer has no sockets: its WebSocket operations are
requests to the broker, which keeps the decisions (CSP `connect-src`, mixed
content, `Origin`, cookies) and passes the granted connection to the network
process (`NetworkCommand::WsOpen`). The network process runs this client and
relays events; it may hold at most `buffer_window` message bytes the broker
has not returned as credit, and the broker revalidates every report
(`WebSocketFeed`: event order, the window, written bytes, UTF-8 text).

## Alternatives considered

- **tungstenite:** a reviewed, synchronous library that would fit the
  thread model, but the protocol is small, the handshake must use Rustic's
  policy, TLS adapter and limits, and the framing rules are exactly what
  the conformance tests need to control. It served instead as an
  interoperability peer during development (subprotocol selection, 20
  messages up to 190 KB, pings, the closing handshake): all passed.
- **WebSockets over HTTP/2 (RFC 8441):** not needed for compatibility;
  TD-235.

## Consequences

No `permessage-deflate`, no RFC 8441 and no proxy support (TD-235). Cookies
for the handshake are the caller's responsibility (the handshake headers
are given by the page host), and the handshake response headers are
reported so that `Set-Cookie` can be stored.

## Validation

`websocket::frame` (all length forms at every split, malformed frames,
close codes) and `tests/websocket.rs`: handshake and messages both ways,
fragments and pings, server close, handshake failures, protocol violations,
the message limit, backpressure, policy checks and `wss` with certificate
verification.

## Revisit

Measured compression savings on the site corpus, or HTTP/2-only servers.
