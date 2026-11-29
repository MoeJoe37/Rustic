//! The supported-API parity corpus (EXT-10): the installed `rustic.*`
//! objects match the declared surface exactly, in background and content
//! worlds, and each reference case behaves as its Manifest V2 member does.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{manifest, package};
use rustic_engine::{Engine, ScriptedDocument, TaskLimits};
use rustic_extensions::api_surface::{self, Kind};
use rustic_extensions::host::ExtensionHost;
use rustic_extensions::manifest::RunAt;
use rustic_extensions::package::ExtensionId;
use rustic_html::ParserLimits;
use rustic_url::Url;

/// Lists every leaf under `rustic` as `path:kind`.
const ENUMERATE: &str = r#"
    (function () {
        var out = [];
        function walk(object, prefix) {
            Object.getOwnPropertyNames(object).sort().forEach(function (key) {
                var path = prefix ? prefix + '.' + key : key;
                var descriptor = Object.getOwnPropertyDescriptor(object, key);
                if (descriptor.get) { out.push(path + ':property'); return; }
                var value = object[key];
                if (typeof value === 'function') { out.push(path + ':method'); }
                else if (value && typeof value.addListener === 'function') { out.push(path + ':event'); }
                else if (value && typeof value === 'object') { walk(value, path); }
                else { out.push(path + ':property'); }
            });
        }
        walk(rustic, '');
        return out.join('\n');
    })()
"#;

fn declared(content: bool) -> BTreeSet<String> {
    api_surface::for_role(content)
        .map(|member| {
            let kind = match member.kind {
                Kind::Method => "method",
                Kind::Event => "event",
                Kind::Property => "property",
            };
            format!("{}:{kind}", member.path)
        })
        .collect()
}

fn installed(text: &str) -> BTreeSet<String> {
    text.lines().map(str::to_owned).collect()
}

fn install(host: &mut ExtensionHost) -> ExtensionId {
    let bytes = package(
        9,
        &manifest(
            r#", "permissions": ["storage", "alarms", "webRequest", "webRequestBlocking", "<all_urls>"],
               "optional_permissions": ["tabs"],
               "background": {"scripts": ["background.js"]},
               "content_scripts": [{"matches": ["https://*.example/*"], "js": ["content.js"], "run_at": "document_end"}],
               "browser_action": {"default_title": "Corpus"}"#,
        ),
        &[
            ("background.js", "globalThis.started = true;"),
            ("content.js", "globalThis.injected = true;"),
        ],
    );
    let prompt = host.request_install(&bytes).unwrap();
    let id = prompt.extension.clone();
    host.approve_install(&id).unwrap();
    id
}

fn background(host: &mut ExtensionHost, id: &ExtensionId, source: &str) -> String {
    host.evaluate_in_background(id, source).unwrap()
}

#[test]
fn the_installed_surface_matches_the_declared_one_in_every_world() {
    let mut host = ExtensionHost::new();
    let id = install(&mut host);
    let found = installed(&background(&mut host, &id, ENUMERATE));
    let expected = declared(false);
    assert_eq!(
        found.difference(&expected).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "undeclared background members"
    );
    assert_eq!(
        expected.difference(&found).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "declared but missing background members"
    );

    let mut engine = Engine::new(8);
    let mut load = engine.begin_document(ParserLimits::default()).unwrap();
    load.feed(b"<!doctype html><body>").unwrap();
    let mut document: ScriptedDocument = load
        .finish()
        .unwrap()
        .into_scripted(TaskLimits::default())
        .unwrap();
    let page = Url::parse("https://site.example/", None).unwrap();
    host.inject(1, 0, 1, &page, false, &mut document, RunAt::DocumentEnd)
        .unwrap();
    let found = installed(
        &host
            .evaluate_in_world(&id, 1, 0, &mut document, ENUMERATE)
            .unwrap(),
    );
    assert_eq!(found, declared(true), "content world surface");
    // The namespace cannot be replaced or extended by page-world code.
    assert_eq!(
        host.evaluate_in_world(
            &id,
            1,
            0,
            &mut document,
            "try { rustic = 1; } catch (e) {} typeof rustic"
        )
        .unwrap(),
        "object"
    );
}

#[test]
fn not_provided_namespaces_are_absent_and_their_permissions_handled() {
    let mut host = ExtensionHost::new();
    let id = install(&mut host);
    for (path, reason) in api_surface::NOT_PROVIDED {
        let probe = format!(
            "(function () {{ var o = rustic; var parts = '{path}'.split('.'); \
             for (var i = 0; i < parts.length; i++) {{ if (o == null) return 'absent'; o = o[parts[i]]; }} \
             return o === undefined ? 'absent' : 'present'; }})()"
        );
        assert_eq!(background(&mut host, &id, &probe), "absent", "{path}");
        let permission = path.split('.').next().unwrap();
        let refused = rustic_extensions::permissions::UNSUPPORTED_PERMISSIONS.contains(&permission);
        assert_eq!(refused, *reason == "refused permission", "{path}: {reason}");
    }
    // Every declared reference names an MV2 member or says it has none.
    for member in api_surface::SUPPORTED {
        assert!(!member.reference.is_empty(), "{}", member.path);
    }
}

/// Reference cases: the script runs in the background page; its result
/// (after the host settles promises) is compared with what the MV2 member
/// returns for the same calls.
const CASES: &[(&str, &str, &str)] = &[
    (
        "runtime.getURL drops leading slashes",
        "rustic.runtime.getURL('/a/b.html') === rustic.runtime.getURL('a/b.html') && \
         rustic.runtime.getURL('x').indexOf('rustic-extension://' + rustic.runtime.id + '/') === 0",
        "true",
    ),
    (
        "extension.getURL is runtime.getURL",
        "rustic.extension.getURL('p') === rustic.runtime.getURL('p')",
        "true",
    ),
    (
        "lastError is unset outside callbacks",
        "String(rustic.runtime.lastError)",
        "undefined",
    ),
    (
        "storage.local.set then get by key, keys, defaults and null",
        "rustic.storage.local.set({ a: 1, b: 'two', c: [3] }); \
         rustic.storage.local.get('a').then(function (v) { globalThis.r1 = JSON.stringify(v); }); \
         rustic.storage.local.get(['a', 'b', 'zz']).then(function (v) { globalThis.r2 = JSON.stringify(v); }); \
         rustic.storage.local.get({ b: 'd', zz: 'dflt' }).then(function (v) { globalThis.r3 = JSON.stringify(v); }); \
         rustic.storage.local.get(null).then(function (v) { globalThis.r4 = Object.keys(v).sort().join(); }); 0",
        "0",
    ),
    ("get by key", "r1", r#"{"a":1}"#),
    (
        "get by keys skips missing keys",
        "r2",
        r#"{"a":1,"b":"two"}"#,
    ),
    ("get with defaults", "r3", r#"{"b":"two","zz":"dflt"}"#),
    ("get null returns everything", "r4", "a,b,c"),
    (
        "storage.onChanged reports old and new values for the local area",
        "rustic.storage.onChanged.addListener(function (changes, area) { \
           globalThis.change = area + ':' + JSON.stringify(changes.a); }); \
         rustic.storage.local.set({ a: 5 }); 0",
        "0",
    ),
    ("change", "change", r#"local:{"oldValue":1,"newValue":5}"#),
    (
        "storage.local.remove and clear",
        "rustic.storage.local.remove('a'); \
         rustic.storage.local.get(null).then(function (v) { globalThis.r5 = Object.keys(v).sort().join(); \
           rustic.storage.local.clear(); \
           rustic.storage.local.get(null).then(function (w) { globalThis.r6 = Object.keys(w).length; }); }); 0",
        "0",
    ),
    ("after remove", "r5", "b,c"),
    ("after clear", "String(r6)", "0"),
    (
        "events add, has, remove",
        "var f = function () {}; rustic.alarms.onAlarm.addListener(f); \
         var had = rustic.alarms.onAlarm.hasListener(f) && rustic.alarms.onAlarm.hasListeners(); \
         rustic.alarms.onAlarm.removeListener(f); \
         had && !rustic.alarms.onAlarm.hasListener(f)",
        "true",
    ),
    (
        "sendMessage with no receiver fails through lastError in the callback",
        "rustic.runtime.sendMessage({ x: 1 }, function (reply) { \
           globalThis.noReceiver = String(reply) + '|' + Boolean(rustic.runtime.lastError); }); 0",
        "0",
    ),
    ("no receiver", "noReceiver", "undefined|true"),
    (
        "permissions.contains for granted and optional permissions",
        "rustic.permissions.contains({ permissions: ['storage'] }).then(function (v) { globalThis.p1 = v; }); \
         rustic.permissions.contains({ permissions: ['tabs'] }).then(function (v) { globalThis.p2 = v; }); 0",
        "0",
    ),
    ("granted", "String(p1)", "true"),
    ("optional, not granted", "String(p2)", "false"),
    (
        "browserAction title and badge per tab and global",
        "rustic.browserAction.setTitle({ title: 'Global' }); \
         rustic.browserAction.setBadgeText({ text: '7', tabId: 2 }); \
         rustic.browserAction.getTitle({}).then(function (v) { globalThis.t1 = v; }); \
         rustic.browserAction.getBadgeText({ tabId: 2 }).then(function (v) { globalThis.t2 = v; }); \
         rustic.browserAction.getBadgeText({ tabId: 3 }).then(function (v) { globalThis.t3 = v; }); 0",
        "0",
    ),
    ("global title", "t1", "Global"),
    ("tab badge", "t2", "7"),
    ("other tab badge", "JSON.stringify(t3)", r#""""#),
    (
        "getManifest returns the parsed manifest",
        "rustic.runtime.getManifest().then(function (v) { globalThis.mf = v.name + '/' + v.version; }); 0",
        "0",
    ),
    ("manifest", "mf", "Test/1.0"),
];

#[test]
fn reference_cases_behave_as_their_mv2_members() {
    let mut host = ExtensionHost::new();
    let id = install(&mut host);
    let mut pages: BTreeMap<(u64, u64), ScriptedDocument> = BTreeMap::new();
    let mut failures = Vec::new();
    for (name, source, expected) in CASES {
        let result = host.evaluate_in_background(&id, source);
        host.pump(&mut pages);
        match result {
            Ok(value) if value == *expected => {}
            other => failures.push(format!("{name}: {other:?}, expected {expected}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
