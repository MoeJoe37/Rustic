//! Packaged redirect resources and scriptlets (BLK-03).
//!
//! Every resource and scriptlet is authored for Rustic and reviewed here;
//! filter lists can only name them. A list can never supply code: an
//! unknown redirect resource falls back to a plain block, and an unknown
//! scriptlet is skipped and reported. Scriptlet arguments reach the script
//! as a JSON array literal, never as source text.

use rustic_devtools::json::Value;

/// A packaged redirect resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Resource {
    /// The name filters use.
    pub name: &'static str,
    /// Other names for it.
    pub aliases: &'static [&'static str],
    /// The `Content-Type` of the answer.
    pub content_type: &'static str,
    /// The body.
    pub body: &'static [u8],
}

/// A transparent 1×1 GIF.
const GIF_1X1: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3b,
];

/// Every redirect resource.
pub const RESOURCES: &[Resource] = &[
    Resource {
        name: "1x1.gif",
        aliases: &["1x1-transparent.gif"],
        content_type: "image/gif",
        body: GIF_1X1,
    },
    Resource {
        name: "noop.js",
        aliases: &["noopjs", "noop-js"],
        content_type: "text/javascript",
        body: b"(function() {})();\n",
    },
    Resource {
        name: "noop.css",
        aliases: &["noopcss"],
        content_type: "text/css",
        body: b"",
    },
    Resource {
        name: "noop.html",
        aliases: &["noopframe", "noophtml"],
        content_type: "text/html",
        body: b"<!DOCTYPE html><html><head></head><body></body></html>\n",
    },
    Resource {
        name: "noop.txt",
        aliases: &["nooptext"],
        content_type: "text/plain",
        body: b"",
    },
    Resource {
        name: "noop.json",
        aliases: &["noopjson"],
        content_type: "application/json",
        body: b"{}",
    },
    Resource {
        name: "empty",
        aliases: &[],
        content_type: "text/plain",
        body: b"",
    },
];

/// The resource a filter names, by name or alias.
pub fn redirect_resource(name: &str) -> Option<&'static Resource> {
    RESOURCES
        .iter()
        .find(|resource| resource.name == name || resource.aliases.contains(&name))
}

/// A packaged scriptlet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scriptlet {
    /// The name filters use.
    pub name: &'static str,
    /// Short names.
    pub aliases: &'static [&'static str],
    /// The body: runs with `args` (an array of strings) and the prelude's
    /// helpers in scope.
    pub body: &'static str,
}

/// Helpers every scriptlet may use.
const PRELUDE: &str = r#"
var root = globalThis;
function onChain(chain, leaf) {
    var parts = String(chain).split('.');
    if (parts.length === 0 || parts[0] === '') { return; }
    function walk(owner, index) {
        var name = parts[index];
        if (index === parts.length - 1) { leaf(owner, name); return; }
        var current;
        try { current = owner[name]; } catch (error) { return; }
        if (current !== null && current !== undefined
            && (typeof current === 'object' || typeof current === 'function')) {
            walk(current, index + 1);
            return;
        }
        var stored = current;
        try {
            Object.defineProperty(owner, name, {
                configurable: true,
                get: function () { return stored; },
                set: function (value) {
                    stored = value;
                    if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
                        walk(value, index + 1);
                    }
                }
            });
        } catch (error) {}
    }
    walk(root, 0);
}
function matcher(text) {
    text = text === undefined ? '' : String(text);
    if (text === '') { return function () { return true; }; }
    var parts = /^\/(.+)\/([gimsu]*)$/.exec(text);
    if (parts) {
        var expression = new RegExp(parts[1], parts[2].replace('g', ''));
        return function (value) { return expression.test(String(value)); };
    }
    return function (value) { return String(value).indexOf(text) !== -1; };
}
function delayMatcher(text) {
    text = text === undefined ? '' : String(text);
    if (text === '') { return function () { return true; }; }
    var negated = text.charAt(0) === '!';
    var wanted = parseInt(negated ? text.slice(1) : text, 10);
    return function (delay) { return (Number(delay) === wanted) !== negated; };
}
function onReady(run) {
    run();
    if (root.document && root.document.addEventListener) {
        root.document.addEventListener('DOMContentLoaded', run);
    }
    if (typeof root.MutationObserver === 'function' && root.document && root.document.documentElement) {
        var pending = false;
        new root.MutationObserver(function () {
            if (pending) { return; }
            pending = true;
            Promise.resolve().then(function () { pending = false; run(); });
        }).observe(root.document.documentElement, { childList: true, subtree: true, attributes: true });
    }
}
"#;

/// Every scriptlet.
pub const SCRIPTLETS: &[Scriptlet] = &[
    Scriptlet {
        name: "set-constant",
        aliases: &["set"],
        body: r#"
var raw = args[1] === undefined ? '' : String(args[1]);
var constants = {
    'undefined': undefined, 'false': false, 'true': true, 'null': null,
    'noopFunc': function () {}, 'trueFunc': function () { return true; },
    'falseFunc': function () { return false; }, '': '', 'emptyStr': '',
    'emptyArr': [], 'emptyObj': {}
};
var value;
if (Object.prototype.hasOwnProperty.call(constants, raw)) {
    value = constants[raw];
} else if (/^-?\d+$/.test(raw) && Math.abs(parseInt(raw, 10)) <= 32767) {
    value = parseInt(raw, 10);
} else {
    return;
}
onChain(args[0], function (owner, name) {
    Object.defineProperty(owner, name, {
        configurable: false,
        get: function () { return value; },
        set: function () {}
    });
});
"#,
    },
    Scriptlet {
        name: "abort-on-property-read",
        aliases: &["aopr"],
        body: r#"
onChain(args[0], function (owner, name) {
    Object.defineProperty(owner, name, {
        configurable: false,
        get: function () { throw new ReferenceError('Rustic Block'); },
        set: function () {}
    });
});
"#,
    },
    Scriptlet {
        name: "abort-on-property-write",
        aliases: &["aopw"],
        body: r#"
onChain(args[0], function (owner, name) {
    Object.defineProperty(owner, name, {
        configurable: false,
        get: function () { return undefined; },
        set: function () { throw new ReferenceError('Rustic Block'); }
    });
});
"#,
    },
    Scriptlet {
        name: "no-setTimeout-if",
        aliases: &["nostif", "prevent-setTimeout"],
        body: r#"
if (typeof root.setTimeout !== 'function') { return; }
var needle = matcher(args[0]);
var delay = delayMatcher(args[1]);
var original = root.setTimeout;
root.setTimeout = function (handler, timeout) {
    if (needle(handler) && delay(timeout)) { return 0; }
    return original.apply(this, arguments);
};
"#,
    },
    Scriptlet {
        name: "no-setInterval-if",
        aliases: &["nosiif", "prevent-setInterval"],
        body: r#"
if (typeof root.setInterval !== 'function') { return; }
var needle = matcher(args[0]);
var delay = delayMatcher(args[1]);
var original = root.setInterval;
root.setInterval = function (handler, timeout) {
    if (needle(handler) && delay(timeout)) { return 0; }
    return original.apply(this, arguments);
};
"#,
    },
    Scriptlet {
        name: "addEventListener-defuser",
        aliases: &["aeld", "prevent-addEventListener"],
        body: r#"
var target = root.EventTarget && root.EventTarget.prototype;
if (!target || typeof target.addEventListener !== 'function') { return; }
var type = matcher(args[0]);
var needle = matcher(args[1]);
var original = target.addEventListener;
target.addEventListener = function (kind, handler) {
    if (type(kind) && needle(handler)) { return undefined; }
    return original.apply(this, arguments);
};
"#,
    },
    Scriptlet {
        name: "remove-attr",
        aliases: &["ra"],
        body: r#"
var names = String(args[0] || '').split('|').filter(function (n) { return n !== ''; });
if (names.length === 0 || !root.document) { return; }
var selector = args[1] ? String(args[1]) : names.map(function (n) { return '[' + n + ']'; }).join(',');
onReady(function () {
    var found = root.document.querySelectorAll(selector);
    for (var i = 0; i < found.length; i++) {
        for (var j = 0; j < names.length; j++) {
            if (found[i].hasAttribute(names[j])) { found[i].removeAttribute(names[j]); }
        }
    }
});
"#,
    },
    Scriptlet {
        name: "remove-class",
        aliases: &["rc"],
        body: r#"
var names = String(args[0] || '').split('|').filter(function (n) { return n !== ''; });
if (names.length === 0 || !root.document) { return; }
var selector = args[1] ? String(args[1]) : names.map(function (n) { return '.' + n; }).join(',');
onReady(function () {
    var found = root.document.querySelectorAll(selector);
    for (var i = 0; i < found.length; i++) {
        for (var j = 0; j < names.length; j++) {
            if (found[i].classList.contains(names[j])) { found[i].classList.remove(names[j]); }
        }
    }
});
"#,
    },
    Scriptlet {
        name: "nowebrtc",
        aliases: &[],
        body: r#"
var names = ['RTCPeerConnection', 'webkitRTCPeerConnection', 'mozRTCPeerConnection'];
for (var i = 0; i < names.length; i++) {
    if (typeof root[names[i]] === 'function') {
        root[names[i]] = function () { throw new TypeError('WebRTC is blocked'); };
    }
}
"#,
    },
    Scriptlet {
        name: "json-prune",
        aliases: &[],
        body: r#"
var paths = String(args[0] || '').split(/ +/).filter(function (p) { return p !== ''; });
var needs = String(args[1] || '').split(/ +/).filter(function (p) { return p !== ''; });
if (paths.length === 0) { return; }
function has(object, path) {
    var parts = path.split('.');
    for (var i = 0; i < parts.length; i++) {
        if (object === null || typeof object !== 'object' || !(parts[i] in object)) { return false; }
        object = object[parts[i]];
    }
    return true;
}
function prune(object, path) {
    var parts = path.split('.');
    var last = parts.pop();
    for (var i = 0; i < parts.length; i++) {
        if (object === null || typeof object !== 'object') { return; }
        object = object[parts[i]];
    }
    if (object !== null && typeof object === 'object') { delete object[last]; }
}
var original = JSON.parse;
JSON.parse = function () {
    var result = original.apply(this, arguments);
    if (needs.every(function (path) { return has(result, path); })) {
        paths.forEach(function (path) { prune(result, path); });
    }
    return result;
};
"#,
    },
    Scriptlet {
        name: "noeval-if",
        aliases: &["noeval", "prevent-eval-if"],
        body: r#"
var needle = matcher(args[0]);
var original = root.eval;
root.eval = function (source) {
    if (needle(source)) { return undefined; }
    return original(source);
};
"#,
    },
    Scriptlet {
        name: "no-fetch-if",
        aliases: &["prevent-fetch"],
        body: r#"
if (typeof root.fetch !== 'function') { return; }
var needle = matcher(args[0]);
var original = root.fetch;
root.fetch = function (resource) {
    var url = resource && typeof resource === 'object' && 'url' in resource ? resource.url : resource;
    if (needle(url)) {
        if (typeof root.Response === 'function') { return Promise.resolve(new root.Response('')); }
        return Promise.reject(new TypeError('Failed to fetch'));
    }
    return original.apply(this, arguments);
};
"#,
    },
    Scriptlet {
        name: "no-xhr-if",
        aliases: &["prevent-xhr"],
        body: r#"
var xhr = root.XMLHttpRequest && root.XMLHttpRequest.prototype;
if (!xhr) { return; }
var needle = matcher(args[0]);
var open = xhr.open;
var send = xhr.send;
var blocked = new WeakSet();
xhr.open = function (method, url) {
    if (needle(url)) { blocked.add(this); } else { blocked.delete(this); }
    return open.apply(this, arguments);
};
xhr.send = function () {
    if (blocked.has(this)) { return undefined; }
    return send.apply(this, arguments);
};
"#,
    },
    Scriptlet {
        name: "no-window-open-if",
        aliases: &["nowoif", "prevent-window-open", "window.open-defuser"],
        body: r#"
if (typeof root.open !== 'function') { return; }
var needle = matcher(args[0]);
var original = root.open;
root.open = function (url) {
    if (needle(url)) { return null; }
    return original.apply(this, arguments);
};
"#,
    },
];

/// The scriptlet a filter names, by name or alias.
pub fn scriptlet(name: &str) -> Option<&'static Scriptlet> {
    SCRIPTLETS
        .iter()
        .find(|scriptlet| scriptlet.name == name || scriptlet.aliases.contains(&name))
}

/// The source that runs `calls` (scriptlet names and arguments) in the page
/// world, each isolated in its own function and `try`; unknown names are
/// skipped and returned.
pub fn scriptlet_program(calls: &[(String, Vec<String>)]) -> (String, Vec<String>) {
    let mut source = String::from("(function () {\n'use strict';\n");
    source.push_str(PRELUDE);
    let mut unknown = Vec::new();
    for (name, args) in calls {
        let Some(scriptlet) = scriptlet(name) else {
            unknown.push(name.clone());
            continue;
        };
        let args = Value::Array(args.iter().map(|arg| Value::string(arg.as_str())).collect());
        source.push_str("(function (args) {\ntry {\n");
        source.push_str(scriptlet.body);
        source.push_str("\n} catch (error) {}\n})(");
        source.push_str(&args.to_json());
        source.push_str(");\n");
    }
    source.push_str("})();\n");
    (source, unknown)
}
