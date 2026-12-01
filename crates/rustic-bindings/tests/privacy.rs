//! Integration tests for M10 `security.privacy` & TD-263 in `rustic-bindings`:
//! - Deterministic per-session-per-site canvas pixel farbling (`getImageData`,
//!   `toDataURL`) and cross-site divergence
//! - `navigator.globalPrivacyControl`, bucketed `hardwareConcurrency` /
//!   `deviceMemory`, and empty `plugins` / `mimeTypes`
//! - `window.isSecureContext` / `self.isSecureContext` across `https:`,
//!   loopback (`localhost`, `127.0.0.1`, `127.1`, `[::1]`), plain `http:`,
//!   opaque origins, and insecure parents
//! - `[SecureContext]` gating for `navigator.serviceWorker`, `window.caches`,
//!   and `navigator.storage`.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use rustic_bindings::dom_exception;
use rustic_bindings::page::{
    self, PageTree, PrivacySettings, derive_site_farble_seed, farble_rgba,
};
use rustic_dom::{Document, DocumentLimits};
use rustic_js::runtime::{Agent, Value};
use rustic_storage::{Profile, Quotas, StorageKey};
use rustic_url::Url;

#[derive(Debug)]
struct TestTree {
    doc: RefCell<Document>,
}

impl TestTree {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            doc: RefCell::new(Document::new(DocumentLimits::default()).expect("test document")),
        })
    }
}

impl PageTree for TestTree {
    fn read(&self) -> Option<Ref<'_, Document>> {
        self.doc.try_borrow().ok()
    }

    fn write(&self) -> Option<RefMut<'_, Document>> {
        self.doc.try_borrow_mut().ok()
    }
}

fn new_page() -> Agent {
    let mut agent = Agent::with_heap_limit(32 * 1024 * 1024).expect("agent");
    dom_exception::install(&mut agent).expect("dom_exception");
    page::install(&mut agent, TestTree::new()).expect("page::install");
    agent
}

fn eval_val(agent: &mut Agent, source: &str) -> Value {
    let val = agent.evaluate(source).expect("script must not throw");
    let _ = agent.run_jobs();
    val
}

fn eval_bool(agent: &mut Agent, source: &str) -> bool {
    let val = eval_val(agent, source);
    assert!(
        val == Value::TRUE || val == Value::FALSE,
        "expected boolean, got {val:?}"
    );
    val == Value::TRUE
}

fn eval_num(agent: &mut Agent, source: &str) -> f64 {
    eval_val(agent, source)
        .as_number()
        .expect("expected number")
}

fn eval_str(agent: &mut Agent, source: &str) -> String {
    let sid = eval_val(agent, source)
        .as_string()
        .expect("expected string");
    agent.heap.string(sid).to_text()
}

#[test]
fn farble_rgba_is_deterministic_bounded_and_diverges_across_sites() {
    let session = [0x5Au8; 32];
    let seed_a = derive_site_farble_seed(session, "https://site-a.example");
    let seed_b = derive_site_farble_seed(session, "https://site-b.example");
    assert_ne!(seed_a, seed_b);

    // 16x16 image: top half opaque (100, 150, 200, 255), bottom half transparent.
    let w = 16u32;
    let h = 16u32;
    let mut original = vec![0u8; (w * h * 4) as usize];
    for y in 0..8 {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            original[i] = 100;
            original[i + 1] = 150;
            original[i + 2] = 200;
            original[i + 3] = 255;
        }
    }

    let mut a1 = original.clone();
    let mut a2 = original.clone();
    let mut b1 = original.clone();
    farble_rgba(&mut a1, w, h, seed_a);
    farble_rgba(&mut a2, w, h, seed_a);
    farble_rgba(&mut b1, w, h, seed_b);

    // Deterministic for the same site, distinct across sites, and distinct from raw.
    assert_eq!(a1, a2);
    assert_ne!(a1, original);
    assert_ne!(a1, b1);

    // Every pixel differs by at most ±1 on RGB, 0 on alpha, and transparent pixels stay 0.
    for idx in 0..(w * h) as usize {
        let base = idx * 4;
        if original[base + 3] == 0 {
            assert_eq!(&a1[base..base + 4], &[0, 0, 0, 0]);
        } else {
            assert_eq!(a1[base + 3], original[base + 3]);
            for c in 0..3 {
                let diff = (i16::from(a1[base + c]) - i16::from(original[base + c])).abs();
                assert!(diff <= 1, "channel delta exceeded ±1: {diff}");
            }
        }
    }

    // Degenerate zero-sized inputs are safe no-ops.
    let mut empty = Vec::new();
    farble_rgba(&mut empty, 0, 0, seed_a);
}

#[test]
fn canvas_farbling_protects_get_image_data_and_to_data_url_per_site() {
    let session = [0xA5u8; 32];
    let draw_script = r#"
        const c = document.createElement("canvas");
        c.width = 16;
        c.height = 16;
        const ctx = c.getContext("2d");
        ctx.fillStyle = "rgb(120, 80, 200)";
        ctx.fillRect(0, 0, 16, 16);
        globalThis.__c = c;
        globalThis.__ctx = ctx;
        const img = ctx.getImageData(0, 0, 16, 16);
        globalThis.__pixels = Array.from(img.data).join(",");
        globalThis.__url = c.toDataURL();
    "#;

    // 1. Default settings (farbling disabled) return exact pixel values.
    let mut exact = new_page();
    eval_val(&mut exact, draw_script);
    assert_eq!(
        eval_str(&mut exact, "__ctx.getImageData(0, 0, 1, 1).data.join(',')"),
        "120,80,200,255"
    );
    let exact_url = eval_str(&mut exact, "__url");
    let exact_pixels = eval_str(&mut exact, "__pixels");

    // 2. Site A with farbling enabled: deterministic on repeated reads.
    let mut site_a = new_page();
    page::set_privacy_settings(
        &mut site_a,
        PrivacySettings::standard_privacy(session, "https://site-a.example"),
    )
    .expect("set privacy");
    eval_val(&mut site_a, draw_script);
    let a_url_1 = eval_str(&mut site_a, "__url");
    let a_url_2 = eval_str(&mut site_a, "__c.toDataURL()");
    let a_pix_1 = eval_str(&mut site_a, "__pixels");
    let a_pix_2 = eval_str(
        &mut site_a,
        "Array.from(__ctx.getImageData(0, 0, 16, 16).data).join(',')",
    );
    assert_eq!(
        a_url_1, a_url_2,
        "same-site toDataURL must be deterministic"
    );
    assert_eq!(
        a_pix_1, a_pix_2,
        "same-site getImageData must be deterministic"
    );
    assert_ne!(a_url_1, exact_url);
    assert_ne!(a_pix_1, exact_pixels);

    // 3. Site B with the same session seed gets a different fingerprint.
    let mut site_b = new_page();
    page::set_privacy_settings(
        &mut site_b,
        PrivacySettings::standard_privacy(session, "https://site-b.example"),
    )
    .expect("set privacy");
    eval_val(&mut site_b, draw_script);
    let b_url = eval_str(&mut site_b, "__url");
    let b_pix = eval_str(&mut site_b, "__pixels");
    assert_ne!(a_url_1, b_url, "cross-site toDataURL must diverge");
    assert_ne!(a_pix_1, b_pix, "cross-site getImageData must diverge");

    // 4. Disabling farbling on site_a returns the exact unmodified pixels again.
    page::set_privacy_settings(&mut site_a, PrivacySettings::default()).expect("reset privacy");
    assert_eq!(eval_str(&mut site_a, "__c.toDataURL()"), exact_url);
}

#[test]
fn navigator_exposes_gpc_bucketed_hardware_and_empty_plugins() {
    let mut agent = new_page();
    assert!(eval_bool(
        &mut agent,
        "navigator.globalPrivacyControl === true"
    ));
    assert_eq!(eval_num(&mut agent, "navigator.hardwareConcurrency"), 4.0);
    assert_eq!(eval_num(&mut agent, "navigator.deviceMemory"), 4.0);
    assert_eq!(eval_num(&mut agent, "navigator.plugins.length"), 0.0);
    assert!(eval_bool(&mut agent, "navigator.plugins.item(0) === null"));
    assert!(eval_bool(
        &mut agent,
        "navigator.plugins.namedItem('PDF') === null"
    ));
    assert_eq!(eval_num(&mut agent, "navigator.mimeTypes.length"), 0.0);
    assert!(eval_bool(
        &mut agent,
        "navigator.mimeTypes.item(0) === null"
    ));
    assert!(eval_bool(
        &mut agent,
        "navigator.mimeTypes.namedItem('application/pdf') === null"
    ));

    // Updating PrivacySettings is reflected live.
    let mut custom = page::privacy_settings(&mut agent).expect("read settings");
    custom.global_privacy_control = false;
    custom.hardware_concurrency_bucket = 8;
    custom.device_memory_bucket_gib = 8.0;
    page::set_privacy_settings(&mut agent, custom).expect("update settings");
    assert!(eval_bool(
        &mut agent,
        "navigator.globalPrivacyControl === false"
    ));
    assert_eq!(eval_num(&mut agent, "navigator.hardwareConcurrency"), 8.0);
    assert_eq!(eval_num(&mut agent, "navigator.deviceMemory"), 8.0);

    // Invalid receiver throws TypeError.
    assert!(eval_bool(
        &mut agent,
        r#"(() => {
            try {
                Object.getOwnPropertyDescriptor(Navigator.prototype, 'globalPrivacyControl').get.call({});
                return false;
            } catch (e) {
                return e instanceof TypeError;
            }
        })()"#,
    ));
}

#[test]
fn is_secure_context_and_secure_context_gating_follow_spec_matrix() {
    let profile = Rc::new(RefCell::new(Profile::ephemeral(Quotas::default())));

    let cases = [
        ("https://example.com/app", true),
        ("http://localhost/app", true),
        ("http://sub.localhost:3000/app", true),
        ("http://127.0.0.1:8080/app", true),
        ("http://127.1/app", true),
        ("http://[::1]:8000/app", true),
        ("http://example.com/app", false),
        ("http://127.example.com/app", false),
        ("about:blank", false),
        ("data:text/html,hello", false),
    ];

    for (raw_url, expected_secure) in cases {
        let mut agent = new_page();
        let parsed = Url::parse(raw_url, None).expect("valid url");
        if !parsed.origin().is_opaque() {
            let origin = parsed.origin().serialize();
            let key = StorageKey::new(&origin, &origin).expect("storage key");
            page::attach_profile(&mut agent, Rc::clone(&profile), key).expect("attach profile");
        }
        page::set_document_url(&mut agent, parsed).expect("set_document_url");

        assert_eq!(
            eval_bool(&mut agent, "window.isSecureContext"),
            expected_secure,
            "window.isSecureContext mismatch for {raw_url}"
        );
        assert_eq!(
            eval_bool(&mut agent, "self.isSecureContext"),
            expected_secure,
            "self.isSecureContext mismatch for {raw_url}"
        );

        let sw_exposed = eval_bool(&mut agent, "navigator.serviceWorker !== undefined");
        let storage_exposed = eval_bool(&mut agent, "navigator.storage !== undefined");
        let caches_exposed = eval_bool(&mut agent, "window.caches !== undefined");
        assert_eq!(
            sw_exposed, expected_secure,
            "navigator.serviceWorker gating mismatch for {raw_url}"
        );
        assert_eq!(
            storage_exposed, expected_secure,
            "navigator.storage gating mismatch for {raw_url}"
        );
        assert_eq!(
            caches_exposed, expected_secure,
            "window.caches gating mismatch for {raw_url}"
        );
    }

    // HTTPS iframe embedded inside an insecure HTTP parent is NOT a secure context.
    let mut nested = new_page();
    let https_url = Url::parse("https://iframe.example/", None).unwrap();
    let key = StorageKey::new("https://iframe.example", "http://parent.example").unwrap();
    page::attach_profile(&mut nested, Rc::clone(&profile), key).expect("attach profile");
    page::set_document_url_with_parent(&mut nested, https_url, Some(false))
        .expect("set_document_url_with_parent");
    assert!(!eval_bool(&mut nested, "window.isSecureContext"));
    assert!(eval_bool(
        &mut nested,
        "navigator.serviceWorker === undefined"
    ));
    assert!(eval_bool(&mut nested, "window.caches === undefined"));
    assert!(eval_bool(&mut nested, "navigator.storage === undefined"));
}
