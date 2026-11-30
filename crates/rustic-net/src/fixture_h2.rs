//! The HTTP/2 side of the fixture server (ADR 0053, ADR 0098): a scripted
//! test instrument, not a server implementation. It answers each stream
//! from the same [`Reply`] routes as HTTP/1.1, converting the scripted
//! HTTP/1.1 response into HEADERS and DATA frames, and it honours the
//! client's flow-control windows so backpressure tests are meaningful.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::fixture::{Action, RecordedRequest, Reply, Shared};
use crate::h2::frame::{self, ErrorCode, FrameReader};
use crate::h2::hpack::{self, Decoder};

/// How the HTTP/2 fixture misbehaves, for protocol tests.
#[derive(Clone, Debug, Default)]
pub struct H2Options {
    /// Advertised `SETTINGS_MAX_CONCURRENT_STREAMS`.
    pub max_concurrent_streams: Option<u32>,
    /// Reset this many first streams (over all connections) with
    /// `REFUSED_STREAM`.
    pub refuse_streams: usize,
    /// After answering this many requests on a connection, send GOAWAY
    /// and refuse further streams.
    pub goaway_after: Option<usize>,
}

/// One step of a stream's scripted answer.
pub(crate) enum Step {
    Head(Vec<(String, Vec<u8>)>),
    Data(Vec<u8>),
    Pause(Duration),
    Hold,
}

struct Answer {
    steps: VecDeque<Step>,
    send_window: i64,
    paused_until: Option<Instant>,
}

/// A request being received.
#[derive(Default)]
struct Incoming {
    fields: Vec<(String, String)>,
    body: Vec<u8>,
}

/// Turn a scripted HTTP/1.1 reply into HTTP/2 steps. The body keeps its
/// content coding; chunked framing is removed.
pub(crate) fn steps(reply: &Reply) -> VecDeque<Step> {
    let mut bytes = Vec::new();
    let mut pause = Duration::ZERO;
    let mut hold = false;
    for action in &reply.actions {
        match action {
            Action::Send(piece) => bytes.extend_from_slice(piece),
            Action::Pause(duration) => pause += *duration,
            Action::Hold => hold = true,
        }
    }
    let mut steps = VecDeque::new();
    let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
        if hold && bytes.is_empty() {
            steps.push_back(Step::Hold);
            return steps;
        }
        // Not a response: the connection-level equivalent is a reset.
        return steps;
    };
    let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or("500")
        .to_owned();
    let mut fields = vec![(":status".to_owned(), status.into_bytes())];
    let mut chunked = false;
    let mut length = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        match name.as_str() {
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "connection" | "keep-alive" => {}
            _ => {
                if name == "content-length" {
                    length = value.parse::<usize>().ok();
                }
                fields.push((name, value.as_bytes().to_vec()));
            }
        }
    }
    let mut body = bytes[end + 4..].to_vec();
    if chunked {
        body = dechunk(&body);
    } else if let Some(length) = length {
        body.truncate(length);
    }
    steps.push_back(Step::Head(fields));
    if !pause.is_zero() {
        steps.push_back(Step::Pause(pause));
    }
    if hold {
        steps.push_back(Step::Hold);
    } else {
        steps.push_back(Step::Data(body));
    }
    steps
}

fn dechunk(mut input: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    loop {
        let Some(line_end) = input.windows(2).position(|window| window == b"\r\n") else {
            return output;
        };
        let size = std::str::from_utf8(&input[..line_end])
            .ok()
            .and_then(|line| usize::from_str_radix(line.split(';').next()?.trim(), 16).ok())
            .unwrap_or(0);
        input = &input[line_end + 2..];
        if size == 0 || input.len() < size {
            return output;
        }
        output.extend_from_slice(&input[..size]);
        input = input.get(size + 2..).unwrap_or(&[]);
    }
}

/// Serve one HTTP/2 connection until the client closes it or the server
/// stops.
pub(crate) fn serve(mut stream: impl Read + Write, shared: &Shared, options: &H2Options) {
    let stopped = || shared.stop.load(Ordering::SeqCst);
    let mut buffer = [0; 16 * 1024];
    let mut preface = Vec::new();
    while preface.len() < frame::PREFACE.len() {
        if stopped() {
            return;
        }
        match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => preface.extend_from_slice(&buffer[..read]),
            Err(error) if waits(&error) => {}
            Err(_) => return,
        }
    }
    if !preface.starts_with(frame::PREFACE) {
        return;
    }
    let mut reader = FrameReader::new(1 << 20);
    reader.feed(&preface[frame::PREFACE.len()..]);
    let mut output = Vec::new();
    let mut settings = vec![(frame::SETTINGS_ENABLE_PUSH, 0)];
    if let Some(max) = options.max_concurrent_streams {
        settings.push((frame::SETTINGS_MAX_CONCURRENT_STREAMS, max));
    }
    frame::write_settings(&mut output, &settings);
    let mut decoder = Decoder::new(4096);
    let mut client_initial_window = frame::DEFAULT_WINDOW;
    let mut connection_window = frame::DEFAULT_WINDOW;
    let mut incoming: BTreeMap<u32, Incoming> = BTreeMap::new();
    let mut answers: BTreeMap<u32, Answer> = BTreeMap::new();
    let mut header_block: Option<(u32, Vec<u8>, bool)> = None;
    let mut answered = 0usize;
    let mut goaway_sent = false;
    loop {
        // Frames from the client.
        loop {
            let frame = match reader.next() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(_) => return,
            };
            let mut complete = None;
            match frame.kind {
                frame::SETTINGS if frame.flags & frame::ACK == 0 => {
                    for setting in frame.payload.chunks(6) {
                        if setting.len() == 6
                            && u16::from_be_bytes([setting[0], setting[1]])
                                == frame::SETTINGS_INITIAL_WINDOW_SIZE
                        {
                            let value = i64::from(u32::from_be_bytes([
                                setting[2], setting[3], setting[4], setting[5],
                            ]));
                            for answer in answers.values_mut() {
                                answer.send_window += value - client_initial_window;
                            }
                            client_initial_window = value;
                        }
                    }
                    frame::write_frame(&mut output, frame::SETTINGS, frame::ACK, 0, &[]);
                }
                frame::HEADERS => {
                    let Ok(content) = frame::unpad(&frame) else {
                        return;
                    };
                    let end_stream = frame.flags & frame::END_STREAM != 0;
                    if frame.flags & frame::END_HEADERS != 0 {
                        complete = header(
                            &mut decoder,
                            &mut incoming,
                            frame.stream,
                            content,
                            end_stream,
                        );
                    } else {
                        header_block = Some((frame.stream, content.to_vec(), end_stream));
                    }
                }
                frame::CONTINUATION => {
                    let Some((id, mut block, end_stream)) = header_block.take() else {
                        return;
                    };
                    block.extend_from_slice(&frame.payload);
                    if frame.flags & frame::END_HEADERS != 0 {
                        complete = header(&mut decoder, &mut incoming, id, &block, end_stream);
                    } else {
                        header_block = Some((id, block, end_stream));
                    }
                }
                frame::DATA => {
                    let Ok(content) = frame::unpad(&frame) else {
                        return;
                    };
                    if !frame.payload.is_empty() {
                        // Accept request bodies without limit.
                        let length = frame.payload.len() as u32;
                        frame::write_window_update(&mut output, 0, length);
                        frame::write_window_update(&mut output, frame.stream, length);
                    }
                    if let Some(request) = incoming.get_mut(&frame.stream) {
                        request.body.extend_from_slice(content);
                        if frame.flags & frame::END_STREAM != 0 {
                            complete = Some(frame.stream);
                        }
                    }
                }
                frame::WINDOW_UPDATE if frame.payload.len() == 4 => {
                    let increment = i64::from(
                        u32::from_be_bytes([
                            frame.payload[0],
                            frame.payload[1],
                            frame.payload[2],
                            frame.payload[3],
                        ]) & 0x7fff_ffff,
                    );
                    if frame.stream == 0 {
                        connection_window += increment;
                    } else if let Some(answer) = answers.get_mut(&frame.stream) {
                        answer.send_window += increment;
                    }
                }
                frame::RST_STREAM => {
                    incoming.remove(&frame.stream);
                    answers.remove(&frame.stream);
                }
                frame::PING if frame.flags & frame::ACK == 0 => {
                    frame::write_frame(&mut output, frame::PING, frame::ACK, 0, &frame.payload);
                }
                frame::GOAWAY => return,
                _ => {}
            }
            let Some(id) = complete else {
                continue;
            };
            let Some(request) = incoming.remove(&id) else {
                continue;
            };
            if goaway_sent || shared.refused.fetch_add(1, Ordering::SeqCst) < options.refuse_streams
            {
                frame::write_reset(&mut output, id, ErrorCode::RefusedStream);
                continue;
            }
            let recorded = record(request);
            let reply = shared.route(&recorded);
            shared
                .log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(recorded);
            answers.insert(
                id,
                Answer {
                    steps: steps(&reply),
                    send_window: client_initial_window,
                    paused_until: None,
                },
            );
            answered += 1;
            if options.goaway_after == Some(answered) {
                frame::write_goaway(&mut output, id, ErrorCode::NoError);
                goaway_sent = true;
            }
        }
        // Answers, as far as the windows allow.
        let now = Instant::now();
        let mut done = Vec::new();
        for (&id, answer) in &mut answers {
            loop {
                if answer.paused_until.is_some_and(|until| now < until) {
                    break;
                }
                answer.paused_until = None;
                let Some(step) = answer.steps.pop_front() else {
                    done.push(id);
                    break;
                };
                match step {
                    Step::Head(fields) => {
                        let end_stream = answer.steps.is_empty();
                        let block = hpack::encode(
                            fields
                                .iter()
                                .map(|(name, value)| (name.as_str(), value.as_slice())),
                        );
                        frame::write_headers(
                            &mut output,
                            id,
                            &block,
                            end_stream,
                            frame::DEFAULT_MAX_FRAME,
                        );
                    }
                    Step::Pause(duration) => answer.paused_until = Some(now + duration),
                    Step::Hold => {
                        answer.steps.push_front(Step::Hold);
                        break;
                    }
                    Step::Data(mut body) => {
                        let allowed = answer
                            .send_window
                            .min(connection_window)
                            .min(frame::DEFAULT_MAX_FRAME as i64)
                            .max(0) as usize;
                        if allowed == 0 && !body.is_empty() {
                            answer.steps.push_front(Step::Data(body));
                            break;
                        }
                        let count = allowed.min(body.len());
                        let rest = body.split_off(count);
                        let end = rest.is_empty();
                        frame::write_frame(
                            &mut output,
                            frame::DATA,
                            if end { frame::END_STREAM } else { 0 },
                            id,
                            &body,
                        );
                        answer.send_window -= count as i64;
                        connection_window -= count as i64;
                        if !end {
                            answer.steps.push_front(Step::Data(rest));
                        }
                    }
                }
            }
        }
        for id in done {
            answers.remove(&id);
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

fn waits(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

/// A complete field block for stream `id`; returns the id when the request
/// is complete (no body).
fn header(
    decoder: &mut Decoder,
    incoming: &mut BTreeMap<u32, Incoming>,
    id: u32,
    block: &[u8],
    end_stream: bool,
) -> Option<u32> {
    let fields = decoder.decode(block, 1 << 20, 10_000).ok()?;
    let request = incoming.entry(id).or_default();
    for (name, value) in fields {
        request.fields.push((
            String::from_utf8_lossy(&name).into_owned(),
            String::from_utf8_lossy(&value).into_owned(),
        ));
    }
    end_stream.then_some(id)
}

fn record(request: Incoming) -> RecordedRequest {
    let pseudo = |name: &str| {
        request
            .fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    RecordedRequest {
        method: pseudo(":method"),
        target: pseudo(":path"),
        headers: request.fields.clone(),
        body: request.body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_convert_to_frames_without_connection_fields() {
        let reply = Reply::new().send(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\nX-A: 1\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        );
        let mut steps = steps(&reply);
        let Some(Step::Head(fields)) = steps.pop_front() else {
            panic!();
        };
        assert_eq!(
            fields,
            [
                (":status".to_owned(), b"200".to_vec()),
                ("x-a".to_owned(), b"1".to_vec())
            ]
        );
        let Some(Step::Data(body)) = steps.pop_front() else {
            panic!();
        };
        assert_eq!(body, b"abcde");
    }
}
