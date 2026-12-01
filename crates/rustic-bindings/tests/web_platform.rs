//! Web Platform APIs (M9 `web.platform` steps 3–6):
//! - Step 3: Pointer events, pointer capture, and Touch events
//! - Step 4: Drag and drop and DataTransfer / DataTransferItem / DataTransferItemList
//! - Step 5: Fullscreen API and `:fullscreen` state hook
//! - Step 6: Navigation API (`window.navigation`)

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{self, InputEvent, Modifiers, PageTree};
use rustic_dom::{Document, DocumentLimits, NodeId, QualifiedName};
use rustic_js::runtime::Agent;

#[derive(Debug)]
struct Tree(RefCell<Document>);

impl PageTree for Tree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.0.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.0.try_borrow_mut().ok()
    }
}

fn setup_with_body() -> (Agent, NodeId) {
    let mut doc = Document::new(DocumentLimits::default()).unwrap();
    let html = doc
        .create_element(QualifiedName::html("html").unwrap())
        .unwrap();
    let body = doc
        .create_element(QualifiedName::html("body").unwrap())
        .unwrap();
    doc.append_child(doc.root(), html).unwrap();
    doc.append_child(html, body).unwrap();
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, Rc::new(Tree(RefCell::new(doc)))).unwrap();
    (agent, body)
}

fn setup() -> Agent {
    setup_with_body().0
}

fn run_async(agent: &mut Agent, script: &str) -> String {
    let wrapped = format!(
        "var checked = 'pending';
         function eq(a, b) {{ if (a !== b) throw new Error(`${{a}} != ${{b}}`); }}
         (async () => {{ {script} }})().then(() => {{ checked = 'pass'; }},
                                           e => {{ checked = (e && e.name ? e.name + ': ' : '') + String(e && e.message ? e.message : e); }});"
    );
    agent.evaluate(&wrapped).unwrap();
    agent.run_jobs().unwrap();
    let value = agent.evaluate("checked").unwrap().as_string().unwrap();
    agent.heap.string(value).to_text()
}

#[test]
fn pointer_events_pointer_capture_and_touch_events() {
    let mut agent = setup();
    page::set_active_pointer(&mut agent, 7, true).unwrap();

    let result = run_async(
        &mut agent,
        r#"
        // PointerEvent Level 3 properties and methods
        const pe = new PointerEvent('pointerdown', {
            bubbles: true,
            cancelable: true,
            pointerId: 7,
            pointerType: 'pen',
            isPrimary: true,
            width: 12.5,
            height: 14.5,
            pressure: 0.75,
            tangentialPressure: 0.25,
            tiltX: 15,
            tiltY: -20,
            twist: 45,
            altitudeAngle: 0.8,
            azimuthAngle: 1.2,
            clientX: 100,
            clientY: 200,
        });
        eq(pe instanceof MouseEvent, true);
        eq(pe.pointerId, 7);
        eq(pe.pointerType, 'pen');
        eq(pe.isPrimary, true);
        eq(pe.width, 12.5);
        eq(pe.height, 14.5);
        eq(pe.pressure, 0.75);
        eq(pe.tangentialPressure, 0.25);
        eq(pe.tiltX, 15);
        eq(pe.tiltY, -20);
        eq(pe.twist, 45);
        eq(pe.altitudeAngle, 0.8);
        eq(pe.azimuthAngle, 1.2);
        eq(pe.getCoalescedEvents().length, 0);
        eq(pe.getPredictedEvents().length, 0);

        // Pointer capture lifecycle + events
        const el = document.createElement('div');
        document.body.appendChild(el);
        const log = [];
        el.ongotpointercapture = (e) => log.push('got:' + e.pointerId);
        el.onlostpointercapture = (e) => log.push('lost:' + e.pointerId);

        eq(el.hasPointerCapture(7), false);
        el.setPointerCapture(7);
        eq(el.hasPointerCapture(7), true);
        eq(log.join(','), 'got:7');

        el.releasePointerCapture(7);
        eq(el.hasPointerCapture(7), false);
        eq(log.join(','), 'got:7,lost:7');

        // Negative: invalid pointerId throws NotFoundError
        let notFoundErr = '';
        try {
            el.setPointerCapture(999);
        } catch (e) {
            notFoundErr = e.name;
        }
        eq(notFoundErr, 'NotFoundError');

        let releaseNotFound = '';
        try {
            el.releasePointerCapture(999);
        } catch (e) {
            releaseNotFound = e.name;
        }
        eq(releaseNotFound, 'NotFoundError');

        // Negative: disconnected element throws InvalidStateError
        const detached = document.createElement('span');
        let detachedErr = '';
        try {
            detached.setPointerCapture(7);
        } catch (e) {
            detachedErr = e.name;
        }
        eq(detachedErr, 'InvalidStateError');

        // Touch, TouchList, and TouchEvent
        const t1 = new Touch({
            identifier: 1,
            target: el,
            clientX: 10,
            clientY: 20,
            screenX: 110,
            screenY: 120,
            pageX: 15,
            pageY: 25,
            radiusX: 5,
            radiusY: 6,
            rotationAngle: 30,
            force: 0.5,
        });
        const t2 = new Touch({ identifier: 2, target: el, clientX: 30, clientY: 40 });
        eq(t1.identifier, 1);
        eq(t1.target, el);
        eq(t1.clientX, 10);
        eq(t1.force, 0.5);

        let touchFired = false;
        el.ontouchstart = (ev) => {
            touchFired = true;
            eq(ev instanceof TouchEvent, true);
            eq(ev instanceof UIEvent, true);
            eq(ev.touches.length, 2);
            eq(ev.touches.item(0).identifier, 1);
            eq(ev.touches[1].identifier, 2);
            eq(ev.touches.item(99), null);
            eq(ev.changedTouches.length, 1);
            eq(ev.ctrlKey, true);
            const ids = [];
            for (const t of ev.touches) ids.push(t.identifier);
            eq(ids.join(','), '1,2');
        };
        const te = new TouchEvent('touchstart', {
            bubbles: true,
            cancelable: true,
            touches: [t1, t2],
            targetTouches: [t1],
            changedTouches: [t2],
            ctrlKey: true,
        });
        el.dispatchEvent(te);
        eq(touchFired, true);
        "#,
    );
    assert_eq!(result, "pass");
}

#[test]
fn drag_and_drop_and_data_transfer_api() {
    let mut agent = setup();
    let result = run_async(
        &mut agent,
        r#"
        // draggable IDL attribute
        const div = document.createElement('div');
        eq(div.draggable, false);
        div.draggable = true;
        eq(div.draggable, true);
        eq(div.getAttribute('draggable'), 'true');
        div.draggable = false;
        eq(div.draggable, false);

        const img = document.createElement('img');
        eq(img.draggable, true);

        // DataTransfer getData/setData/clearData/types/dropEffect/effectAllowed
        const dt = new DataTransfer();
        eq(dt.dropEffect, 'none');
        dt.dropEffect = 'copy';
        eq(dt.dropEffect, 'copy');
        dt.dropEffect = 'bogus';
        eq(dt.dropEffect, 'copy');

        dt.effectAllowed = 'copyMove';
        eq(dt.effectAllowed, 'copyMove');
        dt.effectAllowed = 'invalid';
        eq(dt.effectAllowed, 'copyMove');

        dt.setData('text', 'hello world');
        eq(dt.getData('text/plain'), 'hello world');
        eq(dt.getData('TEXT'), 'hello world');
        dt.setData('url', 'https://example.com/');
        eq(dt.getData('text/uri-list'), 'https://example.com/');
        eq(dt.types.join(','), 'text/plain,text/uri-list');

        // DataTransferItem & DataTransferItemList
        eq(dt.items.length, 2);
        eq(dt.items[0].kind, 'string');
        eq(dt.items[0].type, 'text/plain');
        let gotStr = '';
        dt.items[0].getAsString((s) => { gotStr = s; });
        eq(gotStr, 'hello world');
        eq(dt.items[0].getAsFile(), null);

        // Add a File item
        const file = new File(['abc'], 'note.txt', { type: 'text/plain' });
        const fileItem = dt.items.add(file);
        eq(fileItem.kind, 'file');
        eq(fileItem.getAsFile(), file);
        eq(dt.files.length, 1);
        eq(dt.files.item(0), file);
        eq(dt.types.includes('Files'), true);

        // Negative: duplicate string MIME type throws NotSupportedError
        let dupErr = '';
        try {
            dt.items.add('other', 'text/plain');
        } catch (e) {
            dupErr = e.name;
        }
        eq(dupErr, 'NotSupportedError');

        // clearData removes only string items of given format (or all string items)
        dt.clearData('text/plain');
        eq(dt.getData('text/plain'), '');
        eq(dt.getData('text/uri-list'), 'https://example.com/');
        eq(dt.files.length, 1);

        // DragEvent with DataTransfer
        document.body.appendChild(div);
        let droppedText = '';
        div.ondrop = (e) => {
            eq(e instanceof DragEvent, true);
            eq(e instanceof MouseEvent, true);
            droppedText = e.dataTransfer.getData('text/uri-list');
        };
        div.dispatchEvent(new DragEvent('drop', { bubbles: true, dataTransfer: dt }));
        eq(droppedText, 'https://example.com/');
        "#,
    );
    assert_eq!(result, "pass");
}

#[test]
fn fullscreen_api_activation_events_and_state_hook() {
    let (mut agent, body) = setup_with_body();
    let result = run_async(
        &mut agent,
        r#"
        eq(document.fullscreenEnabled, true);
        eq(document.fullscreenElement, null);

        const box = document.createElement('div');
        document.body.appendChild(box);
        const events = [];
        box.onfullscreenchange = () => events.push('change');
        box.onfullscreenerror = () => events.push('error');

        // Negative: requestFullscreen without transient user activation rejects
        let noActErr = '';
        try {
            await box.requestFullscreen();
        } catch (e) {
            noActErr = e.name;
        }
        eq(noActErr, 'TypeError');
        eq(document.fullscreenElement, null);
        eq(events.join(','), 'error');

        // Negative: exitFullscreen when not fullscreen rejects
        let exitErr = '';
        try {
            await document.exitFullscreen();
        } catch (e) {
            exitErr = e.name;
        }
        eq(exitErr, 'TypeError');
        "#,
    );
    assert_eq!(result, "pass");

    // Now grant transient user activation via a trusted pointer click and request fullscreen
    page::deliver_input(
        &mut agent,
        body,
        &InputEvent::Click {
            client_x: 10,
            client_y: 10,
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    let result2 = run_async(
        &mut agent,
        r#"
        const box = document.body.firstChild;
        const events = [];
        box.onfullscreenchange = () => events.push('change');
        await box.requestFullscreen();
        eq(document.fullscreenElement, box);
        eq(events.join(','), 'change');

        // Requesting fullscreen on already-fullscreen element resolves without error
        await box.requestFullscreen();
        eq(document.fullscreenElement, box);
        "#,
    );
    assert_eq!(result2, "pass");
    // Verify :fullscreen state hook reports the element
    assert!(page::fullscreen_element(&mut agent).unwrap().is_some());

    let result3 = run_async(
        &mut agent,
        r#"
        await document.exitFullscreen();
        eq(document.fullscreenElement, null);
        "#,
    );
    assert_eq!(result3, "pass");
    assert!(page::fullscreen_element(&mut agent).unwrap().is_none());
}

#[test]
fn navigation_api_navigate_traverse_reload_intercept_and_abort() {
    let mut agent = setup();
    let result = run_async(
        &mut agent,
        r#"
        eq(window.navigation instanceof Navigation, true);
        eq(navigation.entries().length, 1);
        eq(navigation.canGoBack, false);
        eq(navigation.canGoForward, false);
        const initialKey = navigation.currentEntry.key;

        // Navigate push with state
        const res1 = navigation.navigate('https://example.com/page1', { state: { step: 1 } });
        const committed1 = await res1.committed;
        const finished1 = await res1.finished;
        eq(committed1.url, 'https://example.com/page1');
        eq(finished1.url, 'https://example.com/page1');
        eq(committed1.getState().step, 1);
        // getState() returns a fresh structured clone each call
        const sA = committed1.getState();
        sA.step = 999;
        eq(committed1.getState().step, 1);
        eq(navigation.entries().length, 2);
        eq(navigation.canGoBack, true);
        eq(navigation.canGoForward, false);

        // Navigate with intercept() handler and scroll()
        let interceptedUrl = '';
        let handlerRan = false;
        let successFired = false;
        navigation.onnavigatesuccess = () => { successFired = true; };
        navigation.onnavigate = (ev) => {
            eq(ev instanceof NavigateEvent, true);
            eq(ev.navigationType, 'push');
            interceptedUrl = ev.destination.url;
            ev.intercept({
                async handler() {
                    handlerRan = true;
                    ev.scroll();
                }
            });
        };
        const res2 = navigation.navigate('/page2', { state: { step: 2 } });
        await res2.committed;
        await res2.finished;
        eq(interceptedUrl, 'https://example.com/page2');
        eq(handlerRan, true);
        eq(successFired, true);
        eq(navigation.entries().length, 3);
        eq(navigation.currentEntry.index, 2);
        navigation.onnavigate = null;

        // back() and forward() and traverseTo()
        await navigation.back().finished;
        eq(navigation.currentEntry.url, 'https://example.com/page1');
        eq(navigation.canGoForward, true);
        await navigation.forward().finished;
        eq(navigation.currentEntry.url, 'https://example.com/page2');
        await navigation.traverseTo(initialKey).finished;
        eq(navigation.currentEntry.index, 0);

        // updateCurrentEntry()
        navigation.updateCurrentEntry({ state: { updated: true } });
        eq(navigation.currentEntry.getState().updated, true);

        // reload()
        await navigation.reload({ state: { reloaded: 1 } }).finished;
        eq(navigation.currentEntry.getState().reloaded, 1);

        // Negative: preventDefault() aborts navigation with AbortError
        navigation.onnavigate = (ev) => ev.preventDefault();
        let abortErr = '';
        try {
            await navigation.navigate('https://example.com/blocked').committed;
        } catch (e) {
            abortErr = e.name;
        }
        eq(abortErr, 'AbortError');
        navigation.onnavigate = null;

        // Negative: traverseTo unknown key rejects with InvalidStateError
        let unknownKeyErr = '';
        try {
            await navigation.traverseTo('no-such-key').committed;
        } catch (e) {
            unknownKeyErr = e.name;
        }
        eq(unknownKeyErr, 'InvalidStateError');

        // Negative: back() at index 0 rejects with InvalidStateError
        let backErr = '';
        try {
            await navigation.back().committed;
        } catch (e) {
            backErr = e.name;
        }
        eq(backErr, 'InvalidStateError');
        "#,
    );
    assert_eq!(result, "pass");
}
