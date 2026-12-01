//! MessageChannel, MessagePort, BroadcastChannel and window.postMessage
//! under GC stress, with a test task queue.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;
use std::time::Duration;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, NativeTask, PageTree, TimerHandler, WindowScheduler};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::{Agent, HostRoot, JsResult, Value};

#[derive(Debug)]
struct Tree {
    document: RefCell<Document>,
}

impl PageTree for Tree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.document.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.document.try_borrow_mut().ok()
    }
}

#[derive(Debug, Default)]
struct Tasks(RefCell<Vec<(NativeTask, Value, HostRoot)>>);

impl WindowScheduler for Tasks {
    fn set_timer(
        &self,
        agent: &mut Agent,
        _: TimerHandler<'_>,
        _: Duration,
        _: bool,
    ) -> JsResult<i32> {
        agent.type_error("no timers in this test")
    }

    fn clear_timer(&self, _: &mut Agent, _: i32) -> JsResult<()> {
        Ok(())
    }

    fn request_frame(&self, agent: &mut Agent, _: Value) -> JsResult<u32> {
        agent.type_error("no frames in this test")
    }

    fn cancel_frame(&self, _: &mut Agent, _: u32) -> JsResult<()> {
        Ok(())
    }

    fn queue_task(&self, agent: &mut Agent, run: NativeTask, datum: Value) -> JsResult<()> {
        let root = agent.root(datum)?;
        self.0.borrow_mut().push((run, datum, root));
        Ok(())
    }
}

fn setup() -> (Agent, Rc<Tasks>) {
    let tree = Rc::new(Tree {
        document: RefCell::new(Document::new(DocumentLimits::default()).unwrap()),
    });
    let tasks = Rc::new(Tasks::default());
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install_with_scheduler(
        &mut agent,
        tree as Rc<dyn PageTree>,
        Rc::clone(&tasks) as Rc<dyn WindowScheduler>,
    )
    .unwrap();
    agent.heap.set_gc_stress(true);
    (agent, tasks)
}

/// Run queued tasks, and the tasks they queue, in order.
fn drain(agent: &mut Agent, tasks: &Tasks) {
    loop {
        let next = {
            let mut queue = tasks.0.borrow_mut();
            if queue.is_empty() {
                break;
            }
            queue.remove(0)
        };
        let (run, datum, root) = next;
        run(agent, datum).unwrap();
        agent.unroot(root);
        agent.run_jobs().unwrap();
    }
}

fn text(agent: &mut Agent, source: &str) -> String {
    let value = agent.evaluate(source).unwrap();
    let id = agent.to_string(value).unwrap();
    agent.heap.string(id).to_text()
}

#[test]
fn ports_deliver_after_start_and_transfer_ports() {
    let (mut agent, tasks) = setup();
    text(
        &mut agent,
        r#"
        globalThis.log = [];
        const channel = new MessageChannel();
        // Only the handler closure and the other port keep port1 alive.
        channel.port1.onmessage = e => {
            log.push(`1:${e.data.n} ${e.ports.length} ${e.origin === ''} ${e.source}`);
            if (e.ports.length) {
                e.ports[0].onmessage = f => log.push(`inner:${f.data}`);
            }
        };
        globalThis.port2 = channel.port2;
        const buffer = new ArrayBuffer(4);
        port2.postMessage({ n: 1, buffer }, [buffer]);
        log.push(`detached ${buffer.detached}`);
        const inner = new MessageChannel();
        port2.postMessage({ n: 2 }, { transfer: [inner.port1] });
        globalThis.innerPort = inner.port2;
        // A later port started by addEventListener + start().
        const late = new MessageChannel();
        late.port2.postMessage('queued before start');
        late.port1.addEventListener('message', e => log.push(`late:${e.data}`));
        late.port1.start();
        globalThis.keep = late;
    "#,
    );
    drain(&mut agent, &tasks);
    text(&mut agent, "innerPort.postMessage('through')");
    drain(&mut agent, &tasks);
    assert_eq!(
        text(&mut agent, "log.join('|')"),
        "detached true|1:1 0 true null|1:2 1 true null|late:queued before start|inner:through"
    );
    assert_eq!(
        text(
            &mut agent,
            r#"
            const name = f => { try { f(); return 'ok'; } catch (e) { return e.name; } };
            const c = new MessageChannel();
            [name(() => c.port1.postMessage(1, [c.port1])), name(() => structuredClone(c.port1)),
             name(() => structuredClone(1, { transfer: [c.port1] })),
             name(() => c.port2.postMessage(1, [c.port1])),
             new MessageEvent('message', { ports: [c.port2], source: c.port2 }).ports.length].join()
        "#
        ),
        "DataCloneError,DataCloneError,ok,DataCloneError,1"
    );
}

#[test]
fn closing_a_port_detaches_it_and_drops_messages() {
    let (mut agent, tasks) = setup();
    text(
        &mut agent,
        r#"
        globalThis.log = [];
        const c = new MessageChannel();
        c.port2.onmessage = e => log.push(e.data);
        c.port1.close();
        c.port1.postMessage('dropped');
        c.port2.postMessage('also dropped');
        try { structuredClone(1, { transfer: [c.port1] }); } catch (e) { log.push(e.name); }
        structuredClone(1, { transfer: [c.port2] });
        log.push(typeof MessagePort.prototype.onclose);
        globalThis.keep = c;
    "#,
    );
    drain(&mut agent, &tasks);
    assert_eq!(
        text(&mut agent, "log.join('|')"),
        "DataCloneError|undefined"
    );
}

#[test]
fn broadcast_channels_and_window_post_message() {
    let (mut agent, tasks) = setup();
    text(
        &mut agent,
        r#"
        globalThis.log = [];
        // Unreferenced, but listening: held until closed.
        new BroadcastChannel('a').onmessage = e => log.push(`a1:${e.data.x} ${e.origin}`);
        const other = new BroadcastChannel('b');
        other.onmessage = () => log.push('wrong channel');
        const sender = new BroadcastChannel('a');
        sender.onmessage = () => log.push('self');
        sender.postMessage({ x: 1 });
        addEventListener('message', e => log.push(`window:${e.data} ${e.source === window}`));
        postMessage('hi', '*');
        postMessage('also', { targetOrigin: '/' });
        postMessage('elsewhere', 'https://example.com');
        sender.close();
        let error = '';
        try { sender.postMessage(1); } catch (e) { error = e.name; }
        log.push(error);
        try { postMessage(1, 'not a url'); } catch (e) { log.push(e.name); }
    "#,
    );
    drain(&mut agent, &tasks);
    assert_eq!(
        text(&mut agent, "log.join('|')"),
        "InvalidStateError|SyntaxError|a1:1 null|window:hi true|window:also true"
    );
}
