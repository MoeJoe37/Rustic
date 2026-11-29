//! WebAssembly byte compilation on a helper thread, settled by Window tasks
//! (TD-200).

use rustic_base::ManualClock;
use rustic_engine::{Engine, ScriptTurn, ScriptedDocument, TaskLimits};
use rustic_html::ParserLimits;
use rustic_js::Source;

fn source(text: &str) -> Source {
    Source::from_str_limited(text, 8192).unwrap()
}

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
    scripts.queue_script(source(text)).unwrap();
    assert_eq!(scripts.run_next(), Ok(Some(ScriptTurn::Completed)));
}

/// Run tasks, advancing the manual clock to each timer, until none remain.
fn drain(scripts: &mut ScriptedDocument<ManualClock>) {
    for _ in 0..10_000 {
        while scripts.run_next().unwrap().is_some() {}
        match scripts.time_until_next_timer().unwrap() {
            Some(delay) => scripts.clock().advance(delay).unwrap(),
            None => return,
        }
    }
    panic!("compile tasks did not finish");
}

#[test]
fn byte_compilation_settles_from_window_tasks_after_script_continues() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    run(
        &mut scripts,
        r#"
        var trace = [];
        const valid = Uint8Array.of(0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127,
            3,2,1,0, 7,7,1,3,97,110,115,0,0, 10,6,1,4,0,65,42,11);
        const input = valid.slice();
        WebAssembly.compile(input).then(module => {
            const exports = WebAssembly.Module.exports(module);
            trace.push("compiled " + exports[0].name + " " + new WebAssembly.Instance(module).exports.ans());
        });
        input.fill(0);
        WebAssembly.compile(Uint8Array.of(0,97,115,109,2,0,0,0)).catch(error =>
            trace.push(error instanceof WebAssembly.CompileError ? "rejected" : "wrong error"));
        WebAssembly.instantiate(valid).then(({module, instance}) =>
            trace.push("instantiated " + (module instanceof WebAssembly.Module) + " " + instance.exports.ans()));
        Promise.resolve().then(() => trace.push("job"));
        "#,
    );
    // Microtasks have run: a promise job would already have compiled.
    run(
        &mut scripts,
        r#"if (trace.join() !== "job") throw "settled before a task: " + trace.join();"#,
    );
    drain(&mut scripts);
    run(
        &mut scripts,
        r#"
        const done = trace.slice().sort().join();
        if (done !== "compiled ans 42,instantiated true 42,job,rejected") throw done;
        "#,
    );
}
