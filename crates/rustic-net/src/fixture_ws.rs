//! The WebSocket side of the fixture server (ADR 0053, ADR 0100): a
//! scripted echo server for tests, not a server implementation.

use std::io::{self, Read, Write};
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::fixture::{RecordedRequest, Shared};
use crate::websocket::frame::{self, FrameReader};

/// How the WebSocket fixture answers.
#[derive(Clone, Debug, Default)]
pub struct WsScript {
    /// Answer the handshake with this status instead of 101.
    pub reject_status: Option<u16>,
    /// Send a wrong `Sec-WebSocket-Accept`.
    pub bad_accept: bool,
    /// Select this subprotocol (sent whether or not it was offered).
    pub protocol: Option<String>,
    /// Send this `Sec-WebSocket-Extensions` value.
    pub extensions: Option<String>,
    /// Extra handshake response fields.
    pub headers: Vec<(String, String)>,
    /// Raw bytes written right after the handshake (use [`server_frame`]).
    pub greeting: Vec<Vec<u8>>,
    /// Echo each message back in three fragments with a ping between.
    pub fragment_echo: bool,
    /// Hold the connection open after reading the handshake without replying.
    pub hold_handshake: bool,
}

/// An unmasked frame as a server sends it, for [`WsScript::greeting`].
pub fn server_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    frame::write_frame(&mut bytes, fin, opcode, payload, None);
    bytes
}

fn waits(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

/// Serve one WebSocket connection. Echoes messages; the text `close-me`
/// makes the server close with 4000 "bye"; a client Close is echoed.
pub(crate) fn serve(mut stream: impl Read + Write, shared: &Shared, script: &WsScript) {
    let stopped = || shared.stop.load(Ordering::SeqCst);
    let started = Instant::now();
    let mut received = Vec::new();
    let mut buffer = [0; 16 * 1024];
    let end = loop {
        if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if stopped() || started.elapsed().as_secs() > 10 || received.len() > 64 * 1024 {
            return;
        }
        match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => received.extend_from_slice(&buffer[..read]),
            Err(error) if waits(&error) => {}
            Err(_) => return,
        }
    };
    let head = String::from_utf8_lossy(&received[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split(' ');
    let method = request_line.next().unwrap_or_default().to_owned();
    let target = request_line.next().unwrap_or_default().to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_owned(), value.trim().to_owned()))
        .collect();
    let recorded = RecordedRequest {
        method,
        target,
        headers,
        body: Vec::new(),
    };
    let key = recorded
        .header("sec-websocket-key")
        .unwrap_or_default()
        .to_owned();
    shared
        .log
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(recorded);
    if script.hold_handshake {
        while !stopped() {
            match stream.read(&mut buffer) {
                Ok(0) => return,
                Ok(_) => {}
                Err(error) if waits(&error) => {}
                Err(_) => return,
            }
        }
        return;
    }
    let mut response = match script.reject_status {
        Some(status) => format!("HTTP/1.1 {status} Rejected\r\nContent-Length: 0\r\n"),
        None => {
            let accept = if script.bad_accept {
                crate::websocket::accept_value("wrong")
            } else {
                crate::websocket::accept_value(&key)
            };
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
            )
        }
    };
    if let Some(protocol) = &script.protocol {
        response.push_str(&format!("Sec-WebSocket-Protocol: {protocol}\r\n"));
    }
    if let Some(extensions) = &script.extensions {
        response.push_str(&format!("Sec-WebSocket-Extensions: {extensions}\r\n"));
    }
    for (name, value) in &script.headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    let mut output = response.into_bytes();
    if script.reject_status.is_some() {
        let _ = stream.write_all(&output);
        let _ = stream.flush();
        return;
    }
    for bytes in &script.greeting {
        output.extend_from_slice(bytes);
    }
    let mut reader = FrameReader::new(true, 64 << 20);
    reader.feed(&received[end + 4..]);
    let mut partial: Option<(u8, Vec<u8>)> = None;
    loop {
        while let Ok(Some(message)) = reader.next() {
            match message.opcode {
                frame::PING => output.extend(server_frame(true, frame::PONG, &message.payload)),
                frame::CLOSE => {
                    output.extend(server_frame(
                        true,
                        frame::CLOSE,
                        &message.payload[..message.payload.len().min(2)],
                    ));
                    let _ = stream.write_all(&output);
                    let _ = stream.flush();
                    return;
                }
                frame::PONG => {}
                opcode => {
                    let (kind, mut bytes) = match (opcode, partial.take()) {
                        (frame::CONTINUATION, Some(partial)) => partial,
                        (kind, _) => (kind, Vec::new()),
                    };
                    bytes.extend_from_slice(&message.payload);
                    if !message.fin {
                        partial = Some((kind, bytes));
                        continue;
                    }
                    if kind == frame::TEXT && bytes == b"close-me" {
                        let mut payload = 4000u16.to_be_bytes().to_vec();
                        payload.extend_from_slice(b"bye");
                        output.extend(server_frame(true, frame::CLOSE, &payload));
                        continue;
                    }
                    if script.fragment_echo && bytes.len() >= 3 {
                        let third = bytes.len() / 3;
                        output.extend(server_frame(false, kind, &bytes[..third]));
                        output.extend(server_frame(true, frame::PING, b"mid"));
                        output.extend(server_frame(
                            false,
                            frame::CONTINUATION,
                            &bytes[third..2 * third],
                        ));
                        output.extend(server_frame(true, frame::CONTINUATION, &bytes[2 * third..]));
                    } else {
                        output.extend(server_frame(true, kind, &bytes));
                    }
                }
            }
        }
        if !output.is_empty() {
            if stream
                .write_all(&output)
                .and_then(|()| stream.flush())
                .is_err()
            {
                return;
            }
            output.clear();
        }
        if stopped() {
            return;
        }
        match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => reader.feed(&buffer[..read]),
            Err(error) if waits(&error) => {}
            Err(_) => return,
        }
    }
}
