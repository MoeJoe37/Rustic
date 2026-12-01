// Rustic Block content-world cosmetic evaluator (BLK-03, ADR 0102).
//
// Runs in an isolated world, never in the page world. It receives plans
// that crates/rustic-block/src/procedural.rs produced and validated; it
// never evaluates text from a filter list as code. The completion value is
// the apply function, also stored on the world's own global.
globalThis.__rusticBlockApply = (function () {
    'use strict';
    var MAX_ELEMENTS = 20000;
    var MAX_RUNS = 64;
    var root = globalThis;
    var doc = root.document;
    var state = { runs: 0, style: null, plans: [], css: '', matched: 0, observer: null, pending: false };

    function textTest(arg) {
        if (arg && typeof arg.re === 'string') {
            var expression = new RegExp(arg.re, arg.flags || '');
            return function (value) { return expression.test(String(value)); };
        }
        var needle = arg && typeof arg.text === 'string' ? arg.text : '';
        return function (value) { return String(value).indexOf(needle) !== -1; };
    }

    function toArray(list) {
        var out = [];
        for (var i = 0; i < list.length && out.length < MAX_ELEMENTS; i++) { out.push(list[i]); }
        return out;
    }

    function attributeNames(element) {
        if (typeof element.getAttributeNames === 'function') { return element.getAttributeNames(); }
        var out = [];
        var attributes = element.attributes || [];
        for (var i = 0; i < attributes.length; i++) { out.push(attributes[i].name); }
        return out;
    }

    function nextElement(node) {
        node = node.nextSibling;
        while (node && node.nodeType !== 1) { node = node.nextSibling; }
        return node;
    }

    function unique(elements) {
        var out = [];
        var seen = new Set();
        for (var i = 0; i < elements.length; i++) {
            if (elements[i] && !seen.has(elements[i])) { seen.add(elements[i]); out.push(elements[i]); }
        }
        return out;
    }

    // A CSS step relative to `element`: combinators `>`, `+`, `~` or a
    // descendant selector.
    function relative(element, selector) {
        var text = selector.trim();
        var first = text.charAt(0);
        if (first === '+' || first === '~') {
            var rest = text.slice(1).trim();
            var out = [];
            var sibling = nextElement(element);
            while (sibling) {
                if (sibling.matches(rest)) { out.push(sibling); }
                if (first === '+') { break; }
                sibling = nextElement(sibling);
            }
            return out;
        }
        return toArray(element.querySelectorAll(':scope ' + text));
    }

    function runSteps(steps, start) {
        var current = start;
        for (var i = 0; i < steps.length; i++) {
            current = runStep(steps[i], current, i === 0 && start === null);
            if (current.length === 0) { break; }
        }
        return current;
    }

    function hasMatch(steps, element) {
        return runSteps(steps, [element]).length > 0;
    }

    function runStep(step, elements, first) {
        var arg = step.arg;
        var out = [];
        var i;
        switch (step.op) {
        case 'css':
            if (first) { return toArray(doc.querySelectorAll(arg)); }
            for (i = 0; i < elements.length; i++) { out = out.concat(relative(elements[i], arg)); }
            return unique(out);
        case 'has-text':
            var text = textTest(arg);
            return elements.filter(function (e) { return text(e.textContent || ''); });
        case 'min-text-length':
            return elements.filter(function (e) { return (e.textContent || '').length >= arg; });
        case 'matches-attr':
            var name = textTest(arg.name);
            var value = arg.value ? textTest(arg.value) : null;
            return elements.filter(function (e) {
                var names = attributeNames(e);
                for (var j = 0; j < names.length; j++) {
                    if (name(names[j]) && (!value || value(e.getAttribute(names[j])))) { return true; }
                }
                return false;
            });
        case 'matches-css':
            if (typeof root.getComputedStyle !== 'function') { return []; }
            var wanted = textTest(arg.value);
            return elements.filter(function (e) {
                var style = root.getComputedStyle(e, arg.pseudo || null);
                return style && wanted(style.getPropertyValue(arg.name));
            });
        case 'matches-media':
            if (typeof root.matchMedia !== 'function') { return []; }
            return root.matchMedia(arg).matches ? elements : [];
        case 'matches-path':
            var path = textTest(arg);
            var location = root.location ? root.location.pathname + root.location.search : '';
            return path(location) ? elements : [];
        case 'upward':
            for (i = 0; i < elements.length; i++) {
                var up = elements[i];
                for (var n = 0; n < arg && up; n++) { up = up.parentElement; }
                if (up) { out.push(up); }
            }
            return unique(out);
        case 'upward-to':
            for (i = 0; i < elements.length; i++) {
                var parent = elements[i].parentElement;
                var found = parent ? parent.closest(arg) : null;
                if (found) { out.push(found); }
            }
            return unique(out);
        case 'has':
            return elements.filter(function (e) { return hasMatch(arg, e); });
        case 'not':
            return elements.filter(function (e) {
                if (arg.length === 1 && arg[0].op === 'css') { return !e.matches(arg[0].arg); }
                return !hasMatch(arg, e);
            });
        case 'others':
            var keep = new Set();
            for (i = 0; i < elements.length; i++) {
                var node = elements[i];
                while (node) { keep.add(node); node = node.parentElement; }
                var inside = elements[i].querySelectorAll('*');
                for (var k = 0; k < inside.length; k++) { keep.add(inside[k]); }
            }
            return toArray(doc.querySelectorAll('*')).filter(function (e) {
                return !keep.has(e) && e.localName !== 'head' && e.parentElement && e.parentElement.localName !== 'head';
            });
        case 'watch-attr':
            return elements;
        default:
            return [];
        }
    }

    function act(action, elements) {
        var i;
        for (i = 0; i < elements.length; i++) {
            var e = elements[i];
            switch (action.op) {
            case 'hide':
                appendStyle(e, 'display:none!important');
                break;
            case 'style':
                appendStyle(e, action.arg);
                break;
            case 'remove':
                e.remove();
                break;
            case 'remove-attr':
                var name = textTest(action.arg);
                attributeNames(e).filter(function (n) { return name(n); })
                    .forEach(function (n) { e.removeAttribute(n); });
                break;
            case 'remove-class':
                var cls = textTest(action.arg);
                var classes = String(e.getAttribute('class') || '').split(/\s+/);
                var kept = classes.filter(function (c) { return c !== '' && !cls(c); });
                if (kept.length !== classes.filter(function (c) { return c !== ''; }).length) {
                    e.setAttribute('class', kept.join(' '));
                }
                break;
            }
        }
    }

    function appendStyle(element, declarations) {
        var marker = 'data-rustic-block';
        if (element.getAttribute(marker) === declarations) { return; }
        var existing = element.getAttribute('style') || '';
        element.setAttribute('style', existing + (existing && existing.slice(-1) !== ';' ? ';' : '') + declarations);
        element.setAttribute(marker, declarations);
    }

    function installStyle() {
        if (state.css === '' || !doc) { return; }
        if (state.style && state.style.isConnected) { return; }
        var parent = doc.head || doc.documentElement;
        if (!parent) { return; }
        state.style = doc.createElement('style');
        state.style.setAttribute('data-rustic-block', 'css');
        state.style.textContent = state.css;
        parent.appendChild(state.style);
    }

    function run() {
        if (state.runs >= MAX_RUNS) { return state.matched; }
        state.runs += 1;
        installStyle();
        var matched = 0;
        for (var i = 0; i < state.plans.length; i++) {
            try {
                var found = runSteps(state.plans[i].steps, null);
                matched += found.length;
                act(state.plans[i].action, found);
            } catch (error) {
                // A selector the page's DOM rejects matches nothing.
            }
        }
        state.matched = matched;
        return matched;
    }

    function observe() {
        if (state.observer || typeof root.MutationObserver !== 'function' || !doc || !doc.documentElement) { return; }
        state.observer = new root.MutationObserver(function () {
            if (state.pending) { return; }
            state.pending = true;
            Promise.resolve().then(function () { state.pending = false; run(); });
        });
        state.observer.observe(doc.documentElement, { childList: true, subtree: true });
    }

    return function apply(planText) {
        if (typeof planText === 'string') {
            var plan = JSON.parse(planText);
            state.css = plan.css || '';
            state.plans = plan.procedural || [];
            state.runs = 0;
        }
        var matched = run();
        observe();
        return matched;
    };
})();
