//! The `WebSocket` interface, `MessageEvent` and `CloseEvent` over a scripted
//! host, and the native task source that delivers host events.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use rustic_base::ManualClock;
use rustic_engine::{
    ClassicScriptLimits, Engine, NetworkFailure, ScriptTurn, ScriptWebSocket, ScriptedDocument,
    TaskLimits, WebSocketHost,
};
use rustic_html::ParserLimits;
use rustic_js::Source;
use rustic_net::websocket::{Message, WebSocketEvent, WebSocketRequest};
use rustic_url::Url;

/// A connection that echoes what is sent once opened.
#[derive(Debug, Default)]
struct Echo {
    events: RefCell<VecDeque<WebSocketEvent>>,
    sent: RefCell<Vec<Message>>,
    closed: RefCell<Option<(Option<u16>, String)>>,
}

impl ScriptWebSocket for Echo {
    fn send(&self, message: Message) {
        self.sent.borrow_mut().push(message.clone());
        self.events
            .borrow_mut()
            .push_back(WebSocketEvent::Message(message));
    }

    fn close(&self, code: Option<u16>, reason: &str) {
        *self.closed.borrow_mut() = Some((code, reason.to_owned()));
        self.events.borrow_mut().push_back(WebSocketEvent::Closed {
            code: code.unwrap_or(1005),
            reason: reason.to_owned(),
            clean: true,
        });
    }

    fn buffered_amount(&self) -> usize {
        0
    }

    fn poll(&self) -> Option<WebSocketEvent> {
        self.events.borrow_mut().pop_front()
    }
}

#[derive(Debug, Default)]
struct Host {
    requests: RefCell<Vec<(String, Vec<String>)>>,
    connections: RefCell<Vec<Rc<Echo>>>,
}

impl WebSocketHost for Host {
    fn base_url(&self) -> Option<Url> {
        Url::parse("https://a.test/dir/page.html", None).ok()
    }

    fn connect(
        &self,
        request: WebSocketRequest,
    ) -> Result<Rc<dyn ScriptWebSocket>, NetworkFailure> {
        let url = request.url().serialize();
        if url.contains("refuse") {
            return Err(NetworkFailure);
        }
        self.requests.borrow_mut().push((url, Vec::new()));
        let connection = Rc::new(Echo::default());
        let fail = request.url().serialize().contains("fail");
        {
            let mut events = connection.events.borrow_mut();
            if fail {
                events.push_back(WebSocketEvent::Failed(
                    rustic_net::websocket::WebSocketError::Handshake,
                ));
                events.push_back(WebSocketEvent::Closed {
                    code: 1006,
                    reason: String::new(),
                    clean: false,
                });
            } else {
                events.push_back(WebSocketEvent::Open {
                    protocol: "chat".into(),
                    extensions: String::new(),
                    headers: rustic_net::Headers::new(),
                });
            }
        }
        self.connections.borrow_mut().push(Rc::clone(&connection));
        Ok(connection)
    }
}

fn document(engine: &mut Engine, host: Option<Rc<Host>>) -> ScriptedDocument<ManualClock> {
    let mut load = engine
        .begin_local_scripted_document_with_clock(
            ParserLimits::default(),
            TaskLimits::default(),
            Url::parse("file:///fixtures/site/index.html", None).unwrap(),
            ClassicScriptLimits::default(),
            ManualClock::default(),
        )
        .unwrap();
    load.close_input().unwrap();
    let mut document = load.take_document().unwrap().unwrap();
    if let Some(host) = host {
        document.set_websocket_host(host).unwrap();
    }
    document
}

fn check(document: &mut ScriptedDocument<ManualClock>, script: &str) {
    document
        .queue_script(Source::from_str_limited(script, 8192).unwrap())
        .unwrap();
    let turn = document.run_next();
    if turn != Ok(Some(ScriptTurn::Completed)) {
        for message in document.take_console_messages().messages {
            eprintln!("console: {}", message.text);
        }
    }
    assert_eq!(turn, Ok(Some(ScriptTurn::Completed)), "{script}");
}

/// Poll and run tasks until the host has nothing more.
fn pump(document: &mut ScriptedDocument<ManualClock>) {
    for _ in 0..100 {
        document.poll_host_sources().unwrap();
        let mut ran = false;
        while let Some(turn) = document.run_next().unwrap() {
            assert_eq!(turn, ScriptTurn::Completed);
            ran = true;
        }
        if !ran {
            return;
        }
    }
    panic!("the host kept delivering");
}

#[test]
fn message_and_close_events_follow_their_interfaces() {
    let mut engine = Engine::new(1);
    let mut document = document(&mut engine, None);
    check(
        &mut document,
        r#"
        var m = new MessageEvent('message', { data: 5, origin: 'o', lastEventId: 'id', source: window });
        if (m.data !== 5 || m.origin !== 'o' || m.lastEventId !== 'id' || m.source !== window) throw 'fields';
        if (!Object.isFrozen(m.ports) || m.ports.length !== 0 || m.ports !== m.ports) throw 'ports';
        if (!(m instanceof Event) || m.isTrusted) throw 'event';
        var d = new MessageEvent('x');
        if (d.data !== null || d.origin !== '' || d.source !== null) throw 'defaults';
        try { new MessageEvent('x', { source: {} }); throw 'source'; } catch (e) { if (!(e instanceof TypeError)) throw e; }
        d.initMessageEvent('y', true, false, 'z', 'p');
        if (d.type !== 'y' || !d.bubbles || d.data !== 'z' || d.origin !== 'p') throw 'init';
        var c = new CloseEvent('close', { code: 4001, reason: 'r', wasClean: true });
        if (c.code !== 4001 || c.reason !== 'r' || c.wasClean !== true) throw 'close';
        var c2 = new CloseEvent('close');
        if (c2.code !== 0 || c2.reason !== '' || c2.wasClean !== false) throw 'close defaults';
        try { Object.getOwnPropertyDescriptor(MessageEvent.prototype, 'data').get.call(c); throw 'brand'; }
        catch (e) { if (!(e instanceof TypeError)) throw e; }
        "#,
    );
}

#[test]
fn websockets_open_exchange_messages_and_close() {
    let host = Rc::new(Host::default());
    let mut engine = Engine::new(1);
    let mut document = document(&mut engine, Some(Rc::clone(&host)));
    check(
        &mut document,
        r#"
        var log = [];
        if (WebSocket.OPEN !== 1 || WebSocket.prototype.CLOSED !== 3) throw 'constants';
        try { new WebSocket('ftp://a.test/'); throw 'scheme'; } catch (e) { if (e.name !== 'SyntaxError') throw e; }
        try { new WebSocket('wss://a.test/#f'); throw 'fragment'; } catch (e) { if (e.name !== 'SyntaxError') throw e; }
        try { new WebSocket('wss://a.test/', ['a', 'a']); throw 'dup'; } catch (e) { if (e.name !== 'SyntaxError') throw e; }
        try { new WebSocket('wss://a.test/', 'a b'); throw 'token'; } catch (e) { if (e.name !== 'SyntaxError') throw e; }
        var ws = new WebSocket('socket', ['chat', 'other']);
        if (ws.url !== 'wss://a.test/dir/socket' || ws.readyState !== WebSocket.CONNECTING) throw ws.url;
        if (ws.binaryType !== 'blob') throw 'binaryType';
        ws.binaryType = 'nope';
        if (ws.binaryType !== 'blob') throw 'enum';
        try { ws.send('early'); throw 'connecting'; } catch (e) { if (e.name !== 'InvalidStateError') throw e; }
        try { ws.close(1001); throw 'code'; } catch (e) { if (e.name !== 'InvalidAccessError') throw e; }
        try { ws.close(1000, 'x'.repeat(124)); throw 'reason'; } catch (e) { if (e.name !== 'SyntaxError') throw e; }
        ws.onopen = function (e) {
          log.push('open ' + ws.protocol + ' ' + ws.readyState + ' ' + e.isTrusted);
          ws.send('text');
          ws.binaryType = 'arraybuffer';
          ws.send(new Uint8Array([1, 2, 3]));
        };
        ws.addEventListener('message', function (e) {
          var data = e.data instanceof ArrayBuffer ? 'buffer ' + new Uint8Array(e.data).join() : e.data;
          log.push('message ' + data + ' ' + e.origin + ' ' + (e instanceof MessageEvent));
          if (e.data instanceof ArrayBuffer) ws.close(4000, 'bye');
        });
        ws.onclose = function (e) {
          log.push('close ' + e.code + ' ' + e.reason + ' ' + e.wasClean + ' ' + ws.readyState);
          ws.send('late');
          log.push('buffered ' + ws.bufferedAmount);
        };
        ws.onerror = function () { log.push('error'); };
        var http = new WebSocket('http://a.test/x');
        if (http.url !== 'ws://a.test/x') throw http.url;
        http.close();
        "#,
    );
    assert!(document.has_live_host_sources().unwrap());
    pump(&mut document);
    check(
        &mut document,
        r#"
        var want = [
          'open chat 1 true',
          'message text wss://a.test true',
          'message buffer 1,2,3 wss://a.test true',
          'close 4000 bye true 3',
          'buffered 4'
        ].join('|');
        if (log.join('|') !== want) throw log.join('|');
        "#,
    );
    assert!(!document.has_live_host_sources().unwrap());
    let connections = host.connections.borrow();
    assert_eq!(
        *connections[0].closed.borrow(),
        Some((Some(4000), "bye".to_owned()))
    );
    assert_eq!(connections[0].sent.borrow().len(), 2);
}

#[test]
fn failures_fire_error_then_close() {
    let host = Rc::new(Host::default());
    let mut engine = Engine::new(1);
    let mut document = document(&mut engine, Some(host));
    check(
        &mut document,
        r#"
        var log = [];
        for (var url of ['wss://a.test/fail', 'wss://a.test/refuse']) {
          let ws = new WebSocket(url);
          ws.onerror = function (e) { log.push('error ' + ws.readyState + ' ' + e.constructor.name); };
          ws.onclose = function (e) { log.push('close ' + e.code + ' ' + e.wasClean); };
          ws.onopen = function () { log.push('open'); };
        }
        "#,
    );
    pump(&mut document);
    check(
        &mut document,
        r#"
        var want = 'error 3 Event|close 1006 false|error 3 Event|close 1006 false';
        if (log.join('|') !== want) throw log.join('|');
        "#,
    );
}

#[test]
fn without_a_host_sockets_fail() {
    let mut engine = Engine::new(1);
    let mut document = document(&mut engine, None);
    check(
        &mut document,
        r#"
        var log = [];
        var ws = new WebSocket('wss://a.test/');
        ws.onerror = function () { log.push('error'); };
        ws.onclose = function (e) { log.push('close ' + e.code); };
        "#,
    );
    pump(&mut document);
    check(
        &mut document,
        "if (log.join() !== 'error,close 1006') throw log.join();",
    );
}
