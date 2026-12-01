//! File, FileReader and ProgressEvent under GC stress, with a test task
//! queue.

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
fn file_reader_reads_files_in_every_format() {
    let (mut agent, tasks) = setup();
    text(
        &mut agent,
        r#"
        globalThis.log = [];
        const file = new File(['h\u00e9', new Uint8Array([33])], 'a.txt',
            { type: 'Text/Plain', lastModified: 42 });
        log.push([file instanceof Blob, file.name, file.lastModified, file.type, file.size,
                  file.webkitRelativePath === ''].join());
        const reader = new FileReader();
        for (const kind of ['loadstart', 'progress', 'load', 'loadend']) {
            reader.addEventListener(kind, e => log.push(`${kind}:${e.loaded}/${e.total} ${reader.readyState}`));
        }
        reader.onload = () => {
            log.push(`text:${reader.result}`);
            const second = new FileReader();
            second.onload = () => log.push(`url:${second.result}`);
            second.readAsDataURL(file);
            const third = new FileReader();
            third.onload = () => log.push(`binary:${[...third.result].map(c => c.charCodeAt(0)).join(' ')}`);
            third.readAsBinaryString(file);
            const fourth = new FileReader();
            fourth.onloadend = () => log.push(`buffer:${fourth.result.byteLength}`);
            fourth.readAsArrayBuffer(new Blob());
            const aborted = new FileReader();
            aborted.onabort = () => log.push('abort');
            aborted.onload = () => log.push('never');
            aborted.readAsText(file);
            aborted.abort();
        };
        reader.readAsText(file);
        try { reader.readAsText(file); } catch (e) { log.push(e.name); }
        const copy = structuredClone(file);
        log.push([copy instanceof File, copy.name, copy.lastModified].join());
        const event = new ProgressEvent('progress', { lengthComputable: true, loaded: 2, total: 5 });
        log.push([event.lengthComputable, event.loaded, event.total, FileReader.DONE].join());
    "#,
    );
    drain(&mut agent, &tasks);
    assert_eq!(
        text(&mut agent, "log.join('|')"),
        "true,a.txt,42,text/plain,4,true|InvalidStateError|true,a.txt,42|true,2,5,2|\
         loadstart:0/4 1|progress:4/4 1|load:4/4 2|text:h\u{e9}!|abort|\
         url:data:text/plain;base64,aMOpIQ==|binary:104 195 169 33|loadend:4/4 2|buffer:0"
    );
}

#[test]
fn blob_urls_resolve_through_fetch_until_revoked() {
    let (mut agent, _tasks) = setup();
    text(
        &mut agent,
        r#"
        globalThis.log = [];
        const url = URL.createObjectURL(new Blob(['body'], { type: 'text/x' }));
        log.push(/^blob:null\/[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(url));
        log.push(new URL('blob:https://a.test:81/x').origin);
        fetch(url + '#frag').then(r => r.text().then(t => log.push(`${r.status} ${r.headers.get('content-type')} ${t}`)));
        fetch(url, { method: 'POST' }).catch(e => log.push(`post ${e.name}`));
        URL.revokeObjectURL(url + '#frag');
        fetch(url).then(r => {
            URL.revokeObjectURL(url);
            return fetch(url);
        }).catch(e => log.push(`revoked ${e.name}`));
        try { URL.createObjectURL('x'); } catch (e) { log.push(e.name); }
    "#,
    );
    agent.run_jobs().unwrap();
    assert_eq!(
        text(&mut agent, "log.join('|')"),
        "true|https://a.test:81|TypeError|post TypeError|200 text/x body|revoked TypeError"
    );
}
