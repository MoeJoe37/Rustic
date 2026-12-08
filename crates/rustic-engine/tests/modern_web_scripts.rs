//! Integration tests for P1 capability `render.modern_web` in `rustic-engine`:
//! - `<script type="importmap">` bare, prefix, and scoped specifier resolution
//!   plus invalid JSON, oversize map, and forbidden `src` attribute rejection
//! - Non-fatal script error isolation so a throwing or invalid `<script>` does
//!   not prevent later `<script>` elements from running and mutating the DOM.

use rustic_base::ManualClock;
use rustic_engine::{
    ClassicScriptLimits, ClassicScriptLoad, Engine, ImportMapError, ImportMapLimits,
    ScriptResourceKind, ScriptTurn, ScriptedDocument, TaskLimits, parse_import_map,
    resolve_module_specifier,
};
use rustic_html::ParserLimits;
use rustic_js::Source;
use rustic_url::Url;

fn begin_local(engine: &mut Engine) -> ClassicScriptLoad<ManualClock> {
    engine
        .begin_local_scripted_document_with_clock(
            ParserLimits::default(),
            TaskLimits::default(),
            Url::parse("file:///fixtures/app/index.html", None).expect("url"),
            ClassicScriptLimits::default(),
            ManualClock::default(),
        )
        .expect("begin local scripted document")
}

fn eval_check(document: &mut ScriptedDocument<ManualClock>, code: &str) {
    document
        .queue_script(Source::from_str_limited(code, 4096).expect("source"))
        .expect("queue");
    assert_eq!(document.run_next(), Ok(Some(ScriptTurn::Completed)));
}

#[test]
fn import_map_resolves_bare_prefix_and_scoped_specifiers_and_enforces_limits() {
    let base = Url::parse("https://app.example/app/index.html", None).expect("base url");
    let map = parse_import_map(
        r#"{
            "imports": {
                "react": "/vendor/react.js",
                "ui/": "/vendor/ui/"
            },
            "scopes": {
                "/app/admin/": {
                    "react": "/vendor/react-admin.js"
                }
            }
        }"#,
        &base,
        ImportMapLimits::default(),
    )
    .expect("valid import map");

    let app_script = Url::parse("https://app.example/app/main.js", None).expect("script");
    let admin_script = Url::parse("https://app.example/app/admin/panel.js", None).expect("admin");

    assert_eq!(
        resolve_module_specifier("react", &app_script, &map)
            .expect("resolve bare")
            .serialize(),
        "https://app.example/vendor/react.js"
    );
    assert_eq!(
        resolve_module_specifier("ui/button.js", &app_script, &map)
            .expect("resolve prefix")
            .serialize(),
        "https://app.example/vendor/ui/button.js"
    );
    assert_eq!(
        resolve_module_specifier("react", &admin_script, &map)
            .expect("resolve scoped")
            .serialize(),
        "https://app.example/vendor/react-admin.js"
    );

    // Invalid JSON and size limit rejection.
    assert!(matches!(
        parse_import_map("{bad json", &base, ImportMapLimits::default()),
        Err(ImportMapError::InvalidJson)
    ));
    let tiny = ImportMapLimits {
        max_bytes: 16,
        ..ImportMapLimits::default()
    };
    assert!(matches!(
        parse_import_map(r#"{"imports":{"a":"/a.js"}}"#, &base, tiny),
        Err(ImportMapError::TooLarge)
    ));
}

#[test]
fn document_importmap_script_resolves_bare_module_imports_end_to_end() {
    let mut engine = Engine::new(1);
    let mut load = begin_local(&mut engine);
    load.feed(
        br#"<!DOCTYPE html>
        <script type="importmap">
        {
            "imports": {
                "greet": "./lib/greet.js",
                "util/": "./lib/util/"
            }
        }
        </script>
        <script>window.result = '';</script>
        <script type="module">
            import { hello } from 'greet';
            import { shout } from 'util/format.js';
            window.result = shout(hello('Rustic'));
        </script>"#,
    )
    .expect("feed html");

    let mut pending_urls = Vec::new();
    while let Some(req) = load.next_request() {
        assert_eq!(req.kind, ScriptResourceKind::JavaScriptModule);
        pending_urls.push((req.id, req.url.pathname().to_owned()));
    }
    assert_eq!(pending_urls.len(), 2);
    for (id, path) in pending_urls {
        let src: &[u8] = match path.as_str() {
            "/fixtures/app/lib/greet.js" => b"export function hello(name) { return 'hi ' + name; }",
            "/fixtures/app/lib/util/format.js" => {
                b"export function shout(s) { return s.toUpperCase() + '!'; }"
            }
            other => panic!("unexpected module request {other}"),
        };
        load.complete_script(id, Ok(src)).expect("complete module");
    }

    load.close_input().expect("close");
    let mut document = load.take_document().expect("take").expect("doc");
    eval_check(
        &mut document,
        "if (window.result !== 'HI RUSTIC!') throw new Error('got ' + window.result);",
    );
}

#[test]
fn broken_importmap_and_throwing_scripts_do_not_block_later_scripts() {
    let mut engine = Engine::new(1);
    let mut load = begin_local(&mut engine);
    load.feed(
        br#"<!DOCTYPE html>
        <div id="target">initial</div>
        <script type="importmap">not valid json!!!</script>
        <script type="importmap" src="forbidden.json">{}</script>
        <script>
            window.trace = ['first'];
            throw new Error('simulated third-party widget crash');
        </script>
        <script>
            window.trace.push('second');
            document.getElementById('target').textContent = 'survived';
        </script>"#,
    )
    .expect("feed html");
    load.close_input().expect("close");
    let mut document = load.take_document().expect("take").expect("doc");

    eval_check(
        &mut document,
        r#"
        if (window.trace.join(',') !== 'first,second') {
            throw new Error('unexpected trace: ' + window.trace.join(','));
        }
        if (document.getElementById('target').textContent !== 'survived') {
            throw new Error('DOM mutation from second script did not run');
        }
        "#,
    );
}
