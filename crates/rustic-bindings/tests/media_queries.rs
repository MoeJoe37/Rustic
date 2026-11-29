//! `matchMedia()`, `MediaQueryList` and change reporting under GC stress.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, PageTree};
use rustic_css::MediaEnvironment;
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::Agent;

#[derive(Debug)]
struct Tree {
    document: RefCell<Document>,
    width: Cell<f64>,
}

impl PageTree for Tree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.document.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.document.try_borrow_mut().ok()
    }

    fn media_environment(&self) -> MediaEnvironment {
        MediaEnvironment::screen(self.width.get(), 600.0)
    }
}

fn text(agent: &mut Agent, source: &str) -> String {
    let value = agent.evaluate(source).unwrap();
    let id = agent.to_string(value).unwrap();
    agent.heap.string(id).to_text()
}

#[test]
fn match_media_evaluates_serializes_and_reports_changes() {
    let tree = Rc::new(Tree {
        document: RefCell::new(Document::new(DocumentLimits::default()).unwrap()),
        width: Cell::new(800.0),
    });
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, Rc::clone(&tree) as Rc<dyn PageTree>).unwrap();
    agent.heap.set_gc_stress(true);
    assert_eq!(
        text(
            &mut agent,
            r#"
            const wide = matchMedia('(MIN-WIDTH: 1000px)');
            const narrow = matchMedia('screen and (max-width: 900px)');
            globalThis.log = [];
            // Neither list is kept by script: listeners keep them alive.
            matchMedia('(min-width: 1000px)').addEventListener('change', e => {
                log.push(`listener ${e.media} ${e.matches} ${e instanceof MediaQueryListEvent}`);
            });
            matchMedia('(max-width: 900px)').onchange = e => log.push(`handler ${e.matches}`);
            const legacy = e => log.push(`legacy ${e.matches}`);
            narrow.addListener(legacy);
            narrow.addListener(null);
            const event = new MediaQueryListEvent('change', { media: 'x', matches: true });
            [wide.media, wide.matches, narrow.matches, matchMedia('not all').matches,
             matchMedia('garbage (').media, event.media, event.matches,
             Object.getPrototypeOf(MediaQueryList.prototype) === EventTarget.prototype].join()
        "#
        ),
        "(min-width: 1000px),false,true,false,not all,x,true,true"
    );
    page::evaluate_media_queries(&mut agent).unwrap();
    assert_eq!(text(&mut agent, "log.join('|')"), "");
    tree.width.set(1200.0);
    page::evaluate_media_queries(&mut agent).unwrap();
    assert_eq!(
        text(&mut agent, "log.join('|')"),
        "legacy false|listener (min-width: 1000px) true true|handler false"
    );
    assert_eq!(
        text(&mut agent, "[wide.matches, narrow.matches].join()"),
        "true,false"
    );
}
