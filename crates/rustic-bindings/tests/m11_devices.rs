//! M11 Device & App APIs integration tests:
//! - `devices.credentials`: `navigator.credentials`, `PublicKeyCredential`,
//!   `PasswordCredential`, `FederatedCredential`
//! - `devices.payments`: `PaymentRequest`, `PaymentResponse`
//! - `devices.notifications`: `Notification`, `PushManager`, `PushSubscription`,
//!   `navigator.setAppBadge` / `clearAppBadge`
//! - `devices.sensors`: `navigator.geolocation`, `DeviceOrientationEvent`,
//!   `DeviceMotionEvent`, Generic Sensor API (60 Hz privacy clamp)
//! - `devices.input`: `navigator.getGamepads`, Pointer Lock, Keyboard Lock,
//!   Screen Wake Lock
//! - `devices.share`: Async Clipboard + `ClipboardItem`, Web Share, `launchQueue`
//! - `devices.hardware`: Brave-comparable default-off hardware APIs (ADR 0115)
//! - `devices.speech`: `speechSynthesis`, `SpeechSynthesisUtterance`,
//!   `SpeechRecognition`
//! - `devices.apps`: `navigator.windowControlsOverlay`, `BeforeInstallPromptEvent`

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{
    self, AppBadgeState, HardwareApiPolicy, InputEvent, MAX_SENSOR_FREQUENCY_HZ, MockGamepad,
    MockGamepadButton, MockGeolocationPosition, Modifiers, NotificationPermission, PageTree,
    ShareRecord,
};
use rustic_dom::{Document, DocumentLimits};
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

fn setup() -> (Agent, Rc<Tree>) {
    let doc = Document::new(DocumentLimits::default()).unwrap();
    let tree = Rc::new(Tree(RefCell::new(doc)));
    let mut agent = Agent::new().unwrap();
    dom_exception::install(&mut agent).unwrap();
    page::install(&mut agent, Rc::clone(&tree) as Rc<dyn PageTree>).unwrap();
    (agent, tree)
}

fn grant_user_activation(agent: &mut Agent, tree: &Rc<Tree>) {
    let target = tree.read().expect("doc").root();
    page::deliver_input(
        agent,
        target,
        &InputEvent::Click {
            client_x: 12,
            client_y: 12,
            modifiers: Modifiers::default(),
        },
    )
    .expect("deliver click");
}

fn run_async(agent: &mut Agent, body: &str) -> String {
    let wrapped = format!(
        "var __status = 'pending';
         function eq(a, b) {{
             if (a !== b) throw new Error('expected ' + String(b) + ', got ' + String(a));
         }}
         function ok(cond, msg) {{
             if (!cond) throw new Error(msg || 'assertion failed');
         }}
         (async () => {{
             {body}
         }})().then(
             () => {{ __status = 'pass'; }},
             (e) => {{ __status = (e && e.name ? e.name + ': ' : '') + String(e && e.message ? e.message : e); }}
         );
         __status"
    );
    let _ = agent.evaluate(&wrapped).unwrap();
    agent.run_jobs().unwrap();
    let val = agent.evaluate("__status").unwrap();
    let s = val.as_string().unwrap();
    agent.heap.string(s).to_text()
}

#[test]
fn credentials_webauthn_password_and_federated() {
    let (mut agent, _tree) = setup();
    let res = run_async(
        &mut agent,
        r#"
        ok(typeof navigator.credentials === 'object', 'credentials container');
        eq(await PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable(), true);
        eq(await PublicKeyCredential.isConditionalMediationAvailable(), false);

        const challenge = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
        const userId = new Uint8Array([9, 10, 11, 12]);
        const created = await navigator.credentials.create({
            publicKey: {
                challenge,
                rp: { name: 'Example', id: 'example.com' },
                user: { id: userId, name: 'alice@example.com', displayName: 'Alice' },
                pubKeyCredParams: [{ type: 'public-key', alg: -7 }]
            }
        });
        eq(created.type, 'public-key');
        ok(typeof created.id === 'string' && created.id.length > 0, 'passkey id');
        ok(created.rawId instanceof ArrayBuffer, 'rawId');

        const got = await navigator.credentials.get({
            publicKey: {
                challenge: new Uint8Array([42, 43, 44, 45]),
                rpId: 'example.com'
            }
        });
        eq(got.type, 'public-key');
        eq(got.id, created.id);

        const pw = await navigator.credentials.create({
            password: { id: 'alice', password: 'secret', name: 'Alice' }
        });
        eq(pw.type, 'password');
        eq(pw.id, 'alice');

        const fed = await navigator.credentials.create({
            federated: { id: 'alice@idp', provider: 'https://idp.example', name: 'Alice' }
        });
        eq(fed.type, 'federated');
        eq(fed.provider, 'https://idp.example');

        await navigator.credentials.preventSilentAccess();
        const silent = await navigator.credentials.get({
            mediation: 'silent',
            password: true
        });
        eq(silent, null);
        "#,
    );
    assert_eq!(res, "pass");
}

#[test]
fn payments_validation_and_user_activation() {
    let (mut agent, tree) = setup();
    // Negative currency / negative amount / missing activation checks.
    let res = run_async(
        &mut agent,
        r#"
        let badCurrency = false;
        try {
            new PaymentRequest(
                [{ supportedMethods: 'https://pay.example/method' }],
                { total: { label: 'Total', amount: { currency: 'US', value: '10.00' } } }
            );
        } catch (e) {
            badCurrency = (e.name === 'RangeError' || e.name === 'TypeError');
        }
        ok(badCurrency, 'bad currency rejected');

        let badNeg = false;
        try {
            new PaymentRequest(
                [{ supportedMethods: 'https://pay.example/method' }],
                { total: { label: 'Total', amount: { currency: 'USD', value: '-5.00' } } }
            );
        } catch (e) {
            badNeg = (e.name === 'TypeError' || e.name === 'RangeError');
        }
        ok(badNeg, 'negative total rejected');

        const req = new PaymentRequest(
            [{ supportedMethods: 'https://pay.example/method' }],
            { total: { label: 'Total', amount: { currency: 'USD', value: '19.99' } } }
        );
        eq(await req.canMakePayment(), true);

        let noActErr = '';
        try {
            await req.show();
        } catch (e) {
            noActErr = e.name;
        }
        eq(noActErr, 'SecurityError');
        "#,
    );
    assert_eq!(res, "pass");

    // With transient user activation, show() resolves to PaymentResponse.
    grant_user_activation(&mut agent, &tree);
    let res2 = run_async(
        &mut agent,
        r#"
        const req = new PaymentRequest(
            [{ supportedMethods: 'https://pay.example/method' }],
            { total: { label: 'Book', amount: { currency: 'USD', value: '12.50' } } }
        );
        const resp = await req.show();
        eq(resp.methodName, 'https://pay.example/method');
        eq(resp.requestId, req.id);
        await resp.complete('success');
        "#,
    );
    assert_eq!(res2, "pass");
}

#[test]
fn notifications_push_and_app_badging() {
    let (mut agent, _tree) = setup();
    page::set_notification_permission(&mut agent, NotificationPermission::Granted).unwrap();
    let res = run_async(
        &mut agent,
        r#"
        eq(Notification.permission, 'granted');
        eq(await Notification.requestPermission(), 'granted');
        const n = new Notification('Hello', { body: 'World', tag: 'msg-1' });
        eq(n.title, 'Hello');
        eq(n.body, 'World');
        eq(n.tag, 'msg-1');
        n.close();

        await navigator.setAppBadge(7);
        "#,
    );
    assert_eq!(res, "pass");
    assert_eq!(
        page::app_badge(&mut agent).unwrap(),
        AppBadgeState::Count(7)
    );

    let res2 = run_async(
        &mut agent,
        r#"
        await navigator.setAppBadge();
        "#,
    );
    assert_eq!(res2, "pass");
    assert_eq!(page::app_badge(&mut agent).unwrap(), AppBadgeState::Flag);

    let res3 = run_async(
        &mut agent,
        r#"
        await navigator.clearAppBadge();
        "#,
    );
    assert_eq!(res3, "pass");
    assert_eq!(page::app_badge(&mut agent).unwrap(), AppBadgeState::None);
}

#[test]
fn geolocation_and_generic_sensors_privacy_and_clamping() {
    let (mut agent, _tree) = setup();
    // Default-deny geolocation when permission is not granted.
    let denied = run_async(
        &mut agent,
        r#"
        let errCode = 0;
        navigator.geolocation.getCurrentPosition(
            () => { errCode = -1; },
            (err) => { errCode = err.code; }
        );
        eq(errCode, 1);
        "#,
    );
    assert_eq!(denied, "pass");

    // Granted geolocation + sensors with 60 Hz privacy frequency clamp.
    page::set_geolocation_permission(&mut agent, true).unwrap();
    page::set_mock_geolocation_position(
        &mut agent,
        Some(MockGeolocationPosition {
            latitude: 37.7749,
            longitude: -122.4194,
            altitude: Some(15.0),
            accuracy: 5.0,
            altitude_accuracy: Some(2.0),
            heading: None,
            speed: Some(0.0),
            timestamp: 1700000000000.0,
        }),
    )
    .unwrap();
    page::set_sensor_permission(&mut agent, true).unwrap();
    page::set_mock_sensor_reading(&mut agent, 0.5, -0.25, 9.81).unwrap();

    let granted = run_async(
        &mut agent,
        r#"
        let lat = 0;
        let lon = 0;
        navigator.geolocation.getCurrentPosition((pos) => {
            lat = pos.coords.latitude;
            lon = pos.coords.longitude;
        });
        eq(lat, 37.7749);
        eq(lon, -122.4194);
        const wid = navigator.geolocation.watchPosition(() => {});
        ok(wid > 0, 'watch id');
        navigator.geolocation.clearWatch(wid);

        const oe = new DeviceOrientationEvent('deviceorientation', { alpha: 10, beta: 20, gamma: 30, absolute: true });
        eq(oe.alpha, 10);
        eq(oe.beta, 20);
        eq(oe.gamma, 30);
        eq(oe.absolute, true);

        const me = new DeviceMotionEvent('devicemotion', { interval: 16 });
        eq(me.interval, 16);

        const acc = new Accelerometer({ frequency: 240 });
        acc.start();
        eq(acc.activated, true);
        eq(acc.hasReading, true);
        eq(acc.x, 0.5);
        eq(acc.y, -0.25);
        eq(acc.z, 9.81);
        acc.stop();
        eq(acc.activated, false);
        "#,
    );
    assert_eq!(granted, "pass");
    assert_eq!(
        page::last_sensor_frequency(&mut agent).unwrap(),
        Some(MAX_SENSOR_FREQUENCY_HZ)
    );
}

#[test]
fn input_gamepads_locks_clipboard_share_and_launch_queue() {
    let (mut agent, tree) = setup();
    page::set_mock_gamepads(
        &mut agent,
        vec![MockGamepad {
            id: "Rustic Pad".to_owned(),
            index: 0,
            connected: true,
            mapping: "standard".to_owned(),
            timestamp: 100.0,
            buttons: vec![MockGamepadButton {
                pressed: true,
                touched: true,
                value: 1.0,
            }],
            axes: vec![0.25, -0.5],
        }],
    )
    .unwrap();
    page::set_clipboard_permission(&mut agent, true, true).unwrap();
    page::enqueue_launch_params(
        &mut agent,
        Some("https://app.example/open".to_owned()),
        vec!["notes.txt".to_owned()],
    )
    .unwrap();

    grant_user_activation(&mut agent, &tree);
    let res = run_async(
        &mut agent,
        r#"
        const pads = navigator.getGamepads();
        eq(pads.length, 1);
        eq(pads[0].id, 'Rustic Pad');
        eq(pads[0].buttons[0].pressed, true);
        eq(pads[0].axes[0], 0.25);

        await navigator.keyboard.lock(['KeyW', 'KeyA']);
        navigator.keyboard.unlock();

        const sentinel = await navigator.wakeLock.request('screen');
        eq(sentinel.type, 'screen');
        eq(sentinel.released, false);
        await sentinel.release();
        eq(sentinel.released, true);

        await navigator.clipboard.writeText('rustic-clipboard');
        eq(await navigator.clipboard.readText(), 'rustic-clipboard');

        const item = new ClipboardItem({ 'text/plain': new Blob(['hi'], { type: 'text/plain' }) });
        await navigator.clipboard.write([item]);
        const readItems = await navigator.clipboard.read();
        eq(readItems.length, 1);
        const blob = await readItems[0].getType('text/plain');
        eq(await blob.text(), 'hi');

        eq(navigator.canShare({ title: 'Rustic', url: 'https://rustic.example' }), true);
        eq(navigator.canShare({ url: 'javascript:alert(1)' }), false);
        await navigator.share({ title: 'Rustic', text: 'Engine', url: 'https://rustic.example' });

        let launchedUrl = '';
        let launchedFiles = 0;
        window.launchQueue.setConsumer((params) => {
            launchedUrl = params.targetURL;
            launchedFiles = params.files.length;
        });
        eq(launchedUrl, 'https://app.example/open');
        eq(launchedFiles, 1);
        "#,
    );
    assert_eq!(res, "pass");
    assert_eq!(
        page::last_shared(&mut agent).unwrap(),
        Some(ShareRecord {
            title: Some("Rustic".to_owned()),
            text: Some("Engine".to_owned()),
            url: Some("https://rustic.example".to_owned()),
        })
    );
}

#[test]
fn hardware_privacy_defaults_speech_and_installable_apps() {
    let (mut agent, tree) = setup();
    // Brave-comparable default: all 5 hardware APIs are unexposed (undefined).
    let res = run_async(
        &mut agent,
        r#"
        eq(typeof navigator.usb, 'undefined');
        eq(typeof navigator.bluetooth, 'undefined');
        eq(typeof navigator.hid, 'undefined');
        eq(typeof navigator.serial, 'undefined');
        eq(typeof globalThis.NDEFReader, 'undefined');
        "#,
    );
    assert_eq!(res, "pass");

    // In BlockWithError mode, hardware surfaces exist and reject with SecurityError.
    page::set_hardware_api_policy(&mut agent, HardwareApiPolicy::BlockWithError).unwrap();
    let res_policy = run_async(
        &mut agent,
        r#"
        let errs = [];
        for (const fn of [
            () => navigator.usb.requestDevice({ filters: [] }),
            () => navigator.bluetooth.requestDevice({ acceptAllDevices: true }),
            () => navigator.hid.requestDevice({ filters: [] }),
            () => navigator.serial.requestPort(),
            () => new NDEFReader().scan()
        ]) {
            try {
                await fn();
            } catch (e) {
                errs.push(e.name);
            }
        }
        eq(errs.join(','), 'SecurityError,SecurityError,SecurityError,SecurityError,SecurityError');
        "#,
    );
    assert_eq!(res_policy, "pass");

    // Web Speech synthesis & permission-gated recognition + WCO + BeforeInstallPromptEvent.
    page::set_window_controls_overlay(&mut agent, true, [80.0, 0.0, 640.0, 36.0]).unwrap();
    page::set_install_prompt_outcome(&mut agent, true).unwrap();
    grant_user_activation(&mut agent, &tree);

    let res_apps = run_async(
        &mut agent,
        r#"
        const u = new SpeechSynthesisUtterance('Hello Rustic');
        u.rate = 1.25;
        window.speechSynthesis.speak(u);
        ok(Array.isArray(window.speechSynthesis.getVoices()), 'voices array');
        window.speechSynthesis.cancel();

        const rec = new SpeechRecognition();
        let recErr = '';
        rec.addEventListener('error', (e) => { recErr = e.error; });
        rec.start();
        eq(recErr, 'not-allowed');

        eq(navigator.windowControlsOverlay.visible, true);
        const rect = navigator.windowControlsOverlay.getTitlebarAreaRect();
        eq(rect.x, 80);
        eq(rect.width, 640);
        eq(rect.height, 36);

        const bip = new BeforeInstallPromptEvent('beforeinstallprompt', { platforms: ['web'] });
        const choice = await bip.prompt();
        eq(choice.outcome, 'accepted');
        eq(choice.platform, 'web');
        "#,
    );
    assert_eq!(res_apps, "pass");

    page::set_speech_recognition_permission(&mut agent, true).unwrap();
    let res_rec_ok = run_async(
        &mut agent,
        r#"
        const rec = new SpeechRecognition();
        let events = [];
        rec.addEventListener('start', () => events.push('start'));
        rec.addEventListener('end', () => events.push('end'));
        rec.start();
        rec.stop();
        eq(events.join(','), 'start,end');
        "#,
    );
    assert_eq!(res_rec_ok, "pass");
}
