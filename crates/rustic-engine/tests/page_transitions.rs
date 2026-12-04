//! `pagehide`/`pageshow` page transition events and the back/forward
//! cache eligibility the host asks for (PERF-09, ADR 0118).

use rustic_base::ManualClock;
use rustic_engine::{Engine, ScriptTurn, ScriptedDocument, TaskLimits};
use rustic_html::ParserLimits;
use rustic_js::Source;

fn document(engine: &mut Engine) -> ScriptedDocument<ManualClock> {
    engine
        .begin_document(ParserLimits::default())
        .unwrap()
        .finish()
        .unwrap()
        .into_scripted_with_clock(TaskLimits::default(), ManualClock::default())
        .unwrap()
}

fn run(scripts: &mut ScriptedDocument<ManualClock>, text: &str) {
    scripts
        .queue_script(Source::from_str_limited(text, 4096).unwrap())
        .unwrap();
    assert_eq!(
        scripts.run_next(),
        Ok(Some(ScriptTurn::Completed)),
        "{text}"
    );
}

#[test]
fn page_transition_events_reach_window_listeners_with_persisted() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    run(
        &mut scripts,
        "var log = [];
         for (const type of ['pagehide', 'pageshow']) {
           addEventListener(type, e => {
             log.push(type + ':' + e.persisted + ':' + (e instanceof PageTransitionEvent) +
                      ':' + e.isTrusted + ':' + e.bubbles + ':' + e.cancelable +
                      ':' + (e.target === document));
             Promise.resolve().then(() => log.push('micro'));
           });
         }",
    );
    scripts.page_transition(false, true).unwrap();
    scripts.page_transition(true, true).unwrap();
    scripts.page_transition(true, false).unwrap();
    run(
        &mut scripts,
        "if (log.join() !== 'pagehide:true:true:true:false:false:true,micro,\
pageshow:true:true:true:false:false:true,micro,pageshow:false:true:true:false:false:true,micro') \
           throw new Error(log.join());",
    );
}

#[test]
fn the_page_transition_event_constructor_reads_its_init() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    run(
        &mut scripts,
        "const e = new PageTransitionEvent('pageshow', { persisted: 1, bubbles: true });
         if (!e.persisted || !e.bubbles || e.isTrusted) throw new Error('init');
         if (new PageTransitionEvent('x').persisted !== false) throw new Error('default');
         let threw = false;
         try { PageTransitionEvent('x'); } catch (_) { threw = true; }
         if (!threw) throw new Error('needs new');",
    );
}

#[test]
fn unload_listeners_and_open_connections_block_the_cache() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    assert_eq!(scripts.bfcache_blockers(), Ok(Vec::new()));
    // A pagehide listener is fine; an unload listener is not.
    run(&mut scripts, "addEventListener('pagehide', () => {})");
    assert_eq!(scripts.bfcache_blockers(), Ok(Vec::new()));
    run(
        &mut scripts,
        "var f = () => {}; addEventListener('unload', f)",
    );
    assert_eq!(scripts.bfcache_blockers(), Ok(vec!["unload-listener"]));
    run(&mut scripts, "removeEventListener('unload', f)");
    assert_eq!(scripts.bfcache_blockers(), Ok(Vec::new()));
}
