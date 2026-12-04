//! ADR 0119: what a page is doing that discarding its tab would lose or
//! interrupt (the host never discards such a tab).

use rustic_dom::{NodeId, NodeKind};
use rustic_engine::{
    Engine, InputEvent, KeyInput, Modifiers, ScriptTurn, ScriptedDocument, TaskLimits,
};
use rustic_html::ParserLimits;
use rustic_js::Source;

fn page(engine: &mut Engine, markup: &str) -> ScriptedDocument {
    let mut load = engine.begin_document(ParserLimits::default()).unwrap();
    load.feed(markup.as_bytes()).unwrap();
    load.finish()
        .unwrap()
        .into_scripted(TaskLimits::default())
        .unwrap()
}

fn element(page: &ScriptedDocument, local: &str) -> NodeId {
    let owner = page.document();
    let tree = owner.parsed().document();
    tree.walk(tree.root())
        .unwrap()
        .map(|(node, _)| node)
        .find(|&node| {
            matches!(tree.node(node).unwrap().kind(),
                NodeKind::Element(element) if element.name().local() == local)
        })
        .unwrap()
}

fn run(page: &mut ScriptedDocument, text: &str) {
    page.queue_script(Source::from_str_limited(text, 16384).unwrap())
        .unwrap();
    let turn = page.run_next();
    let console = page.take_console_messages();
    assert_eq!(turn, Ok(Some(ScriptTurn::Completed)), "{text}\n{console:?}");
}

fn key(name: &str) -> KeyInput {
    KeyInput {
        key: name.into(),
        code: name.into(),
        repeat: false,
        location: 0,
        modifiers: Modifiers::default(),
    }
}

#[test]
fn typed_form_input_blocks_discarding_until_submitted() {
    let mut engine = Engine::new(1);
    let mut page = page(
        &mut engine,
        "<!doctype html><form action='#sent'><input name=q></form>",
    );
    assert!(!page.discard_blockers().any());
    // Script writes are not user input.
    run(
        &mut page,
        "document.querySelector('input').value = 'set by script';",
    );
    assert!(!page.discard_blockers().unsaved_form);
    run(&mut page, "document.querySelector('input').focus();");
    let input = element(&page, "input");
    for event in [InputEvent::KeyDown(key("a")), InputEvent::KeyUp(key("a"))] {
        page.queue_input(input, event).unwrap();
        assert_eq!(page.run_next(), Ok(Some(ScriptTurn::Completed)));
    }
    let blockers = page.discard_blockers();
    assert!(blockers.unsaved_form && blockers.any(), "{blockers:?}");
    run(&mut page, "document.querySelector('form').requestSubmit();");
    while page.run_next().unwrap().is_some() {}
    assert!(!page.discard_blockers().unsaved_form);
}

#[test]
fn a_running_audio_context_blocks_discarding_and_closing_it_unblocks() {
    let mut engine = Engine::new(1);
    let mut page = page(&mut engine, "<!doctype html>");
    run(
        &mut page,
        "var offline = new OfflineAudioContext(1, 128, 44100);",
    );
    assert!(!page.discard_blockers().audio);
    run(
        &mut page,
        "var context = new AudioContext(); context.resume();",
    );
    while page.run_next().unwrap().is_some() {}
    assert!(page.discard_blockers().audio);
    run(&mut page, "context.close();");
    while page.run_next().unwrap().is_some() {}
    assert!(!page.discard_blockers().audio);
}
