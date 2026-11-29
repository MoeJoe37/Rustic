use super::*;
use rustic_url::Url;

/// The server side of a scripted exchange: reads the client's frames and
/// writes frames back.
struct Peer {
    reader: FrameReader,
    decoder: Decoder,
    preface_seen: bool,
}

impl Peer {
    fn new() -> Self {
        Self {
            reader: FrameReader::new(1 << 20),
            decoder: Decoder::new(4096),
            preface_seen: false,
        }
    }

    fn read(&mut self, client: &mut ClientConnection) -> Vec<Frame> {
        let mut bytes = client.take_output();
        if !self.preface_seen {
            assert!(bytes.starts_with(frame::PREFACE));
            bytes.drain(..frame::PREFACE.len());
            self.preface_seen = true;
        }
        self.reader.feed(&bytes);
        std::iter::from_fn(|| self.reader.next().unwrap()).collect()
    }

    fn fields(&mut self, frame: &Frame) -> Vec<(String, String)> {
        self.decoder
            .decode(&frame.payload, 1 << 20, 1000)
            .unwrap()
            .into_iter()
            .map(|(name, value)| {
                (
                    String::from_utf8(name).unwrap(),
                    String::from_utf8_lossy(&value).into_owned(),
                )
            })
            .collect()
    }
}

fn settings(values: &[(u16, u32)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    frame::write_settings(&mut bytes, values);
    bytes
}

fn headers(stream: u32, fields: &[(&str, &str)], end_stream: bool) -> Vec<u8> {
    let block = hpack::encode(fields.iter().map(|(name, value)| (*name, value.as_bytes())));
    let mut bytes = Vec::new();
    frame::write_headers(&mut bytes, stream, &block, end_stream, 16_384);
    bytes
}

fn data(stream: u32, body: &[u8], end_stream: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let flags = if end_stream { frame::END_STREAM } else { 0 };
    frame::write_frame(&mut bytes, frame::DATA, flags, stream, body);
    bytes
}

fn request(method: &str, path: &str) -> Request {
    let mut request = Request::new(
        method,
        Url::parse(&format!("https://example.test:8443{path}"), None).unwrap(),
    )
    .unwrap();
    request.header("Accept", b"text/html").unwrap();
    request
}

fn limits() -> TransportLimits {
    TransportLimits {
        buffer_window: 1000,
        ..TransportLimits::default()
    }
}

/// A connected client and peer with the server's (empty) settings applied.
fn connected() -> (ClientConnection, Peer) {
    let mut client = ClientConnection::new(&limits());
    let mut peer = Peer::new();
    let frames = peer.read(&mut client);
    assert_eq!(frames[0].kind, frame::SETTINGS);
    assert!(client.receive(&settings(&[])).unwrap().is_empty());
    let ack = peer.read(&mut client);
    assert_eq!((ack[0].kind, ack[0].flags), (frame::SETTINGS, frame::ACK));
    (client, peer)
}

#[test]
fn requests_become_pseudo_fields_without_connection_fields() {
    let mut client = ClientConnection::new(&limits());
    let mut peer = Peer::new();
    let frames = peer.read(&mut client);
    let advertised: Vec<(u16, u32)> = frames[0]
        .payload
        .chunks(6)
        .map(|s| {
            (
                u16::from_be_bytes([s[0], s[1]]),
                u32::from_be_bytes([s[2], s[3], s[4], s[5]]),
            )
        })
        .collect();
    assert!(advertised.contains(&(frame::SETTINGS_ENABLE_PUSH, 0)));
    assert!(advertised.contains(&(frame::SETTINGS_INITIAL_WINDOW_SIZE, 1000)));
    // The connection window is enlarged beyond 65,535.
    assert_eq!(frames[1].kind, frame::WINDOW_UPDATE);
    client.receive(&settings(&[])).unwrap();
    let id = client.open(&request("GET", "/a?b=1"));
    assert_eq!(id, 1);
    let frames = peer.read(&mut client);
    let sent = frames
        .iter()
        .find(|frame| frame.kind == frame::HEADERS)
        .unwrap();
    assert_eq!(sent.flags & frame::END_STREAM, frame::END_STREAM);
    let fields = peer.fields(sent);
    assert_eq!(
        &fields[..4],
        &[
            (":method".into(), "GET".into()),
            (":scheme".into(), "https".into()),
            (":authority".into(), "example.test:8443".into()),
            (":path".into(), "/a?b=1".into()),
        ]
    );
    assert!(fields.iter().all(|(name, _)| name != "connection"));
    assert!(fields.contains(&("accept".into(), "text/html".into())));
    assert!(fields.iter().any(|(name, _)| name == "accept-encoding"));
    assert_eq!(client.open(&request("GET", "/")), 3);
}

#[test]
fn a_response_streams_and_ends() {
    let (mut client, mut peer) = connected();
    let id = client.open(&request("GET", "/"));
    peer.read(&mut client);
    let mut input = headers(id, &[(":status", "103"), ("link", "</a>")], false);
    input.extend(headers(
        id,
        &[
            (":status", "200"),
            ("content-type", "text/plain"),
            ("content-length", "5"),
        ],
        false,
    ));
    input.extend(data(id, b"hel", false));
    input.extend(data(id, b"lo", true));
    let events = client.receive(&input).unwrap();
    let Event::Head(_, head) = &events[0] else {
        panic!("{events:?}");
    };
    assert_eq!(head.status(), 200);
    assert_eq!(head.version(), HttpVersion::Http2);
    assert_eq!(head.headers().get("content-type"), Some(&b"text/plain"[..]));
    assert_eq!(
        events[1..],
        [
            Event::Data(id, b"hel".to_vec()),
            Event::Data(id, b"lo".to_vec()),
            Event::End(id)
        ]
    );
    assert_eq!(client.active(), 0);
}

#[test]
fn every_input_split_gives_the_same_events() {
    let mut input = settings(&[]);
    input.extend(headers(1, &[(":status", "200")], false));
    input.extend(data(1, b"abcdef", false));
    input.extend(headers(1, &[("x-trailer", "1")], true));
    let expected = {
        let mut client = ClientConnection::new(&limits());
        client.open(&request("GET", "/"));
        client.receive(&input).unwrap()
    };
    assert_eq!(expected.len(), 3);
    for split in 0..input.len() {
        let mut client = ClientConnection::new(&limits());
        client.open(&request("GET", "/"));
        let mut events = client.receive(&input[..split]).unwrap();
        events.extend(client.receive(&input[split..]).unwrap());
        assert_eq!(events, expected, "split {split}");
    }
}

#[test]
fn flow_control_waits_for_the_consumer() {
    let (mut client, mut peer) = connected();
    let id = client.open(&request("GET", "/"));
    peer.read(&mut client);
    let mut input = headers(id, &[(":status", "200")], false);
    input.extend(data(id, &[1; 600], false));
    client.receive(&input).unwrap();
    // Nothing is released yet: no stream WINDOW_UPDATE.
    assert!(
        peer.read(&mut client)
            .iter()
            .all(|frame| frame.kind != frame::WINDOW_UPDATE || frame.stream == 0)
    );
    // More than the advertised 1,000-byte stream window is a stream error.
    let events = client.receive(&data(id, &[1; 401], false)).unwrap();
    assert_eq!(
        events,
        [Event::Failed(
            id,
            StreamFailure::Malformed(ProtocolError::Http2)
        )]
    );
    let reset = peer.read(&mut client);
    assert_eq!(reset[0].kind, frame::RST_STREAM);
    assert_eq!(
        reset[0].payload,
        ErrorCode::FlowControl.to_u32().to_be_bytes()
    );

    // Releasing half the window sends a WINDOW_UPDATE for the stream.
    let id = client.open(&request("GET", "/"));
    peer.read(&mut client);
    let mut input = headers(id, &[(":status", "200")], false);
    input.extend(data(id, &[1; 1000], false));
    client.receive(&input).unwrap();
    client.release(id, 400);
    assert!(peer.read(&mut client).is_empty());
    client.release(id, 200);
    let update = peer.read(&mut client);
    assert_eq!(
        (update[0].kind, update[0].stream),
        (frame::WINDOW_UPDATE, id)
    );
    assert_eq!(update[0].payload, 600u32.to_be_bytes());
    assert!(
        client
            .receive(&data(id, &[1; 600], true))
            .unwrap()
            .contains(&Event::End(id))
    );
}

#[test]
fn request_bodies_respect_the_send_windows() {
    let mut client = ClientConnection::new(&limits());
    let mut peer = Peer::new();
    peer.read(&mut client);
    client
        .receive(&settings(&[(frame::SETTINGS_INITIAL_WINDOW_SIZE, 10)]))
        .unwrap();
    let mut post = request("POST", "/upload");
    post.set_body(vec![7; 25]);
    let id = client.open(&post);
    let frames = peer.read(&mut client);
    let sent: Vec<&Frame> = frames
        .iter()
        .filter(|frame| frame.kind == frame::DATA)
        .collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].payload.len(), 10);
    let fields = peer.fields(frames.iter().find(|f| f.kind == frame::HEADERS).unwrap());
    assert!(fields.contains(&("content-length".into(), "25".into())));
    let mut update = Vec::new();
    frame::write_window_update(&mut update, id, 100);
    client.receive(&update).unwrap();
    let frames = peer.read(&mut client);
    assert_eq!(frames[0].payload.len(), 15);
    assert_eq!(frames[0].flags, frame::END_STREAM);
    // A WINDOW_UPDATE past 2^31-1 is a stream flow-control error.
    let mut huge = Vec::new();
    frame::write_window_update(&mut huge, id, 0x7fff_ffff);
    assert_eq!(
        client.receive(&huge).unwrap(),
        [Event::Failed(
            id,
            StreamFailure::Malformed(ProtocolError::Http2)
        )]
    );
}

#[test]
fn malformed_responses_fail_only_their_stream() {
    let cases: [(&[(&str, &str)], ProtocolError); 6] = [
        (
            &[(":status", "200"), ("Content-Type", "x")],
            ProtocolError::InvalidHeader,
        ),
        (
            &[(":status", "200"), ("connection", "close")],
            ProtocolError::InvalidHeader,
        ),
        (
            &[("x", "1"), (":status", "200")],
            ProtocolError::InvalidHeader,
        ),
        (&[(":status", "20")], ProtocolError::InvalidStatusLine),
        (&[(":status", "101")], ProtocolError::UnexpectedUpgrade),
        (
            &[(":status", "200"), (":path", "/")],
            ProtocolError::InvalidHeader,
        ),
    ];
    for (fields, error) in cases {
        let (mut client, _) = connected();
        let id = client.open(&request("GET", "/"));
        let other = client.open(&request("GET", "/"));
        let events = client.receive(&headers(id, fields, true)).unwrap();
        assert_eq!(events, [Event::Failed(id, StreamFailure::Malformed(error))]);
        // The connection and the other stream continue.
        let events = client
            .receive(&headers(other, &[(":status", "204")], true))
            .unwrap();
        assert!(
            matches!(events[..], [Event::Head(..), Event::End(_)]),
            "{events:?}"
        );
    }
    // A body longer than Content-Length.
    let (mut client, _) = connected();
    let id = client.open(&request("GET", "/"));
    let mut input = headers(id, &[(":status", "200"), ("content-length", "2")], false);
    input.extend(data(id, b"abc", true));
    let events = client.receive(&input).unwrap();
    assert_eq!(
        events.last(),
        Some(&Event::Failed(
            id,
            StreamFailure::Malformed(ProtocolError::InvalidContentLength)
        ))
    );
    // And one shorter.
    let id = client.open(&request("GET", "/"));
    let mut input = headers(id, &[(":status", "200"), ("content-length", "4")], false);
    input.extend(data(id, b"abc", true));
    let events = client.receive(&input).unwrap();
    assert_eq!(
        events.last(),
        Some(&Event::Failed(
            id,
            StreamFailure::Malformed(ProtocolError::InvalidContentLength)
        ))
    );
}

#[test]
fn connection_errors_send_goaway_once() {
    let cases: Vec<(Vec<u8>, ErrorCode)> = vec![
        // Push is disabled.
        (
            {
                let mut bytes = Vec::new();
                frame::write_frame(
                    &mut bytes,
                    frame::PUSH_PROMISE,
                    frame::END_HEADERS,
                    1,
                    &[0, 0, 0, 2],
                );
                bytes
            },
            ErrorCode::Protocol,
        ),
        // DATA on an idle stream.
        (data(5, b"x", false), ErrorCode::Protocol),
        // A PING of the wrong size.
        (
            {
                let mut bytes = Vec::new();
                frame::write_frame(&mut bytes, frame::PING, 0, 0, &[0; 7]);
                bytes
            },
            ErrorCode::FrameSize,
        ),
        // An undecodable field block.
        (
            {
                let mut bytes = Vec::new();
                frame::write_frame(&mut bytes, frame::HEADERS, frame::END_HEADERS, 1, &[0x80]);
                bytes
            },
            ErrorCode::Compression,
        ),
        // A frame interleaved with a header block.
        (
            {
                let mut bytes = Vec::new();
                frame::write_frame(&mut bytes, frame::HEADERS, 0, 1, &[0x88]);
                bytes.extend(data(1, b"x", false));
                bytes
            },
            ErrorCode::Protocol,
        ),
        // An invalid SETTINGS_MAX_FRAME_SIZE.
        (
            settings(&[(frame::SETTINGS_MAX_FRAME_SIZE, 100)]),
            ErrorCode::Protocol,
        ),
        // A frame larger than our 16,384-byte maximum.
        (data(1, &vec![0; 16_385], false), ErrorCode::FrameSize),
    ];
    for (input, code) in cases {
        let (mut client, mut peer) = connected();
        client.open(&request("GET", "/"));
        peer.read(&mut client);
        assert_eq!(client.receive(&input), Err(code));
        let frames = peer.read(&mut client);
        let goaway = frames
            .iter()
            .find(|frame| frame.kind == frame::GOAWAY)
            .unwrap();
        assert_eq!(goaway.payload[4..], code.to_u32().to_be_bytes());
        assert!(!client.can_open());
        assert_eq!(client.receive(&data(1, b"x", false)), Ok(Vec::new()));
    }
    // The server's first frame must be SETTINGS.
    let mut client = ClientConnection::new(&limits());
    assert_eq!(
        client.receive(&data(1, b"x", false)),
        Err(ErrorCode::Protocol)
    );
}

#[test]
fn goaway_and_refused_streams_are_retryable() {
    let (mut client, _) = connected();
    let first = client.open(&request("GET", "/"));
    let second = client.open(&request("GET", "/"));
    let third = client.open(&request("GET", "/"));
    let mut reset = Vec::new();
    frame::write_reset(&mut reset, first, ErrorCode::RefusedStream);
    assert_eq!(
        client.receive(&reset).unwrap(),
        [Event::Failed(first, StreamFailure::Refused)]
    );
    let mut goaway = Vec::new();
    frame::write_goaway(&mut goaway, second, ErrorCode::NoError);
    assert_eq!(
        client.receive(&goaway).unwrap(),
        [Event::Failed(third, StreamFailure::Refused)]
    );
    assert!(!client.can_open());
    assert!(client.is_draining());
    // The stream below the GOAWAY still completes.
    let events = client
        .receive(&headers(second, &[(":status", "200")], true))
        .unwrap();
    assert_eq!(events.last(), Some(&Event::End(second)));
    let mut cancel = Vec::new();
    frame::write_reset(&mut cancel, second, ErrorCode::Cancel);
    assert!(client.receive(&cancel).unwrap().is_empty());
}

#[test]
fn pings_are_answered_and_max_concurrent_streams_is_respected() {
    let (mut client, mut peer) = connected();
    let mut ping = Vec::new();
    frame::write_frame(&mut ping, frame::PING, 0, 0, b"12345678");
    client.receive(&ping).unwrap();
    let frames = peer.read(&mut client);
    assert_eq!((frames[0].kind, frames[0].flags), (frame::PING, frame::ACK));
    assert_eq!(frames[0].payload, b"12345678");
    client
        .receive(&settings(&[(frame::SETTINGS_MAX_CONCURRENT_STREAMS, 1)]))
        .unwrap();
    assert!(client.can_open());
    let id = client.open(&request("GET", "/"));
    assert!(!client.can_open());
    client.reset(id, ErrorCode::Cancel);
    assert!(client.can_open());
    let frames = peer.read(&mut client);
    assert!(
        frames
            .iter()
            .any(|frame| frame.kind == frame::RST_STREAM && frame.stream == id)
    );
    // Frames still in flight for the reset stream are ignored.
    assert!(
        client
            .receive(&headers(id, &[(":status", "200")], false))
            .unwrap()
            .is_empty()
    );
    assert!(client.receive(&data(id, b"late", true)).unwrap().is_empty());
}

#[test]
fn head_responses_and_204_have_no_content() {
    let (mut client, _) = connected();
    let id = client.open(&request("HEAD", "/"));
    let mut input = headers(id, &[(":status", "200"), ("content-length", "100")], true);
    let events = client.receive(&input).unwrap();
    assert_eq!(events.last(), Some(&Event::End(id)));
    let id = client.open(&request("GET", "/"));
    input = headers(id, &[(":status", "204")], false);
    input.extend(data(id, b"x", true));
    let events = client.receive(&input).unwrap();
    assert_eq!(
        events.last(),
        Some(&Event::Failed(
            id,
            StreamFailure::Malformed(ProtocolError::InvalidContentLength)
        ))
    );
}
