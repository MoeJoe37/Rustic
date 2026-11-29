//! Manifest, package, permission, messaging, storage, lifecycle, request
//! hook and update contracts (EXT-01 to EXT-07).

mod common;

use std::time::Duration;

use common::{id_of, key, manifest, package};
use rustic_devtools::json::Value;
use rustic_extensions::background::{Action, Lifecycle, MAX_PENDING_EVENTS, State};
use rustic_extensions::manifest::{Manifest, ManifestError, RunAt, Version};
use rustic_extensions::messaging::{
    ContextKind, MessageError, MessageRouter, PortEvent, Sender, Target,
};
use rustic_extensions::package::{ExtensionId, Package, PackageError, PackageLimits};
use rustic_extensions::pattern::MatchPattern;
use rustic_extensions::permissions::{ApiPermission, Grant, PermissionSet};
use rustic_extensions::response_filter::{
    FilterStatus, MAX_BUFFERED_BYTES, StreamFilter, filter_body,
};
use rustic_extensions::storage::{StorageArea, StorageError};
use rustic_extensions::system::{Effect, ExtensionSystem};
use rustic_extensions::ui::{ActionModel, PermissionPrompt, PromptKind, redact_credentials};
use rustic_extensions::updates::{RevocationList, UpdateError, UpdateRecord};
use rustic_extensions::web_request::{
    BlockingResponse, CallbackError, Event, GrantLookup, RequestDetails, RequestFilter,
    ResourceType, WebRequestError, WebRequestHub,
};
use rustic_url::Url;

fn url(text: &str) -> Url {
    Url::parse(text, None).unwrap()
}

#[test]
fn manifests_validate_fields_versions_and_policies() {
    let parsed = Manifest::parse(
        manifest(
            r#", "permissions": ["storage", "https://*.example.com/*"],
               "content_scripts": [{"matches": ["<all_urls>"], "js": ["c.js"], "run_at": "document_start"}],
               "background": {"scripts": ["b.js"], "persistent": false},
               "browser_action": {"default_title": "T", "default_popup": "p.html"},
               "web_accessible_resources": ["res/*"], "typo_field": 1"#,
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(parsed.version, Version([1, 0, 0, 0]));
    assert!(parsed.permissions.has(ApiPermission::Storage));
    assert_eq!(parsed.content_scripts[0].run_at, RunAt::DocumentStart);
    assert!(parsed.is_web_accessible("res/noop.js"));
    assert!(!parsed.is_web_accessible("c.js"));
    assert_eq!(parsed.warnings, ["unknown field typo_field"]);
    assert_eq!(parsed.referenced_paths(), ["b.js", "c.js", "p.html"]);

    let refuse = |extra: &str| Manifest::parse(manifest(extra).as_bytes()).unwrap_err();
    assert!(
        matches!(refuse(r#", "update_url": "x""#), ManifestError::UnsupportedField(f) if f == "update_url")
    );
    assert!(matches!(
        refuse(r#", "permissions": ["nativeMessaging"]"#),
        ManifestError::UnsupportedPermission(_)
    ));
    assert!(matches!(
        refuse(r#", "permissions": ["bogus"]"#),
        ManifestError::UnsupportedPermission(_)
    ));
    assert!(matches!(
        refuse(
            r#", "content_security_policy": "script-src 'self' https://cdn.example; object-src 'self'""#
        ),
        ManifestError::UnsafePolicy(_)
    ));
    assert!(matches!(
        refuse(
            r#", "content_security_policy": "script-src 'self' 'unsafe-eval'; object-src 'self'""#
        ),
        ManifestError::UnsafePolicy(_)
    ));
    // Blocking needs webRequest and a persistent page.
    assert!(matches!(
        refuse(r#", "permissions": ["webRequestBlocking"]"#),
        ManifestError::Invalid(_)
    ));
    assert!(matches!(
        refuse(
            r#", "permissions": ["webRequest", "webRequestBlocking"], "background": {"scripts": ["b.js"], "persistent": false}"#
        ),
        ManifestError::Invalid(_)
    ));
    assert!(matches!(
        refuse(r#", "background": {"scripts": ["../x.js"]}"#),
        ManifestError::Invalid(_)
    ));
    assert!(matches!(
        refuse(r#", "content_scripts": [{"matches": [], "js": ["c.js"]}]"#),
        ManifestError::Missing(_)
    ));
    assert!(Manifest::parse(br#"{"manifest_version": 3, "name": "x", "version": "1"}"#).is_err());
    assert!(matches!(
        Manifest::parse(br#"{"manifest_version": 2, "name": "x", "version": "1"}"#),
        Err(ManifestError::RusticSection("missing"))
    ));
    assert_eq!(
        Manifest::parse(
            br#"{"manifest_version": 2, "name": "x", "version": "1", "rustic": {"api_version": 2, "min_host_version": "0.9"}}"#
        )
        .unwrap_err(),
        ManifestError::NeedsNewerHost
    );
    for bad in ["01", "1.2.3.4.5", "1..2", "70000", "a"] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
    assert!(Version::parse("1.10") > Version::parse("1.9"));
}

#[test]
fn match_patterns_follow_mv2_rules_and_coverage() {
    let pattern = MatchPattern::parse("*://*.example.com/path/*").unwrap();
    assert!(pattern.matches(&url("https://example.com/path/x")));
    assert!(pattern.matches(&url("http://a.b.example.com/path/?q=1")));
    assert!(!pattern.matches(&url("https://badexample.com/path/x")));
    assert!(!pattern.matches(&url("https://example.com/other")));
    assert!(!pattern.matches(&url("ftp://example.com/path/x")));
    assert!(
        MatchPattern::parse("<all_urls>")
            .unwrap()
            .matches(&url("file:///etc/hosts"))
    );
    for bad in [
        "https://*example.com/",
        "https://exa*mple.com/",
        "https://example.com",
        "chrome://x/",
        "x",
    ] {
        assert!(MatchPattern::parse(bad).is_err(), "{bad}");
    }
    let narrow = MatchPattern::parse("https://a.example.com/*").unwrap();
    let wide = MatchPattern::parse("*://*.example.com/*").unwrap();
    assert!(narrow.is_covered_by(&wide));
    assert!(!wide.is_covered_by(&narrow));
    // A glob with many stars stays linear.
    let stars = MatchPattern::parse(&format!("https://e.com/{}x", "*a".repeat(200))).unwrap();
    assert!(!stars.matches(&url(&format!("https://e.com/{}", "a".repeat(5000)))));
}

fn files(paths: &[(&str, &[u8])]) -> Vec<u8> {
    rustic_extensions::package::pack(paths, &key(1)).unwrap()
}

#[test]
fn packages_reject_hostile_archives_and_bad_signatures() {
    let good = package(1, &manifest(""), &[]);
    let opened = Package::open(&good, &PackageLimits::default()).unwrap();
    assert_eq!(*opened.id(), id_of(1));
    assert_eq!(opened.id().as_str().len(), 32);

    // Any changed byte breaks the signature.
    for index in [6, good.len() / 2, good.len() - 70] {
        let mut tampered = good.clone();
        tampered[index] ^= 1;
        assert!(Package::open(&tampered, &PackageLimits::default()).is_err());
    }
    let mut tampered = good.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert_eq!(
        Package::open(&tampered, &PackageLimits::default()).unwrap_err(),
        PackageError::BadSignature
    );
    // Truncation and trailing bytes.
    assert!(Package::open(&good[..good.len() - 1], &PackageLimits::default()).is_err());
    let mut longer = good.clone();
    longer.push(0);
    assert!(Package::open(&longer, &PackageLimits::default()).is_err());
    assert_eq!(
        Package::open(b"PK\x03\x04", &PackageLimits::default()).unwrap_err(),
        PackageError::Format
    );

    // Unsafe paths are refused when packing and when opening.
    for path in [
        "../evil.js",
        "/abs.js",
        "a/./b",
        "a\\b",
        "c:/x",
        "a//b",
        "dot.",
        "a/../../b",
    ] {
        assert!(
            matches!(
                rustic_extensions::package::pack(&[(path, b"x")], &key(1)),
                Err(PackageError::UnsafePath(_))
            ),
            "{path}"
        );
    }
    let mut forged = good.clone();
    let at = forged
        .windows(13)
        .position(|w| w == b"manifest.json")
        .unwrap();
    forged[at..at + 3].copy_from_slice(b"../");
    assert!(matches!(
        Package::open(&forged, &PackageLimits::default()),
        Err(PackageError::UnsafePath(_))
    ));
    // Case-folded duplicates.
    let manifest_text = manifest("");
    let duplicate = files(&[
        ("manifest.json", manifest_text.as_bytes()),
        ("A.js", b"1"),
        ("a.js", b"2"),
    ]);
    assert!(matches!(
        Package::open(&duplicate, &PackageLimits::default()),
        Err(PackageError::DuplicatePath(_))
    ));
    // Size bombs: declared sizes beyond the file or the limits.
    let limits = PackageLimits {
        max_entry_bytes: 8,
        ..PackageLimits::default()
    };
    let big = files(&[("manifest.json", manifest_text.as_bytes())]);
    assert_eq!(
        Package::open(&big, &limits).unwrap_err(),
        PackageError::Limit("file size")
    );
    let mut bomb = good.clone();
    let size_at = 4 + 1 + 4 + 2 + "manifest.json".len();
    bomb[size_at..size_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(Package::open(&bomb, &PackageLimits::default()).is_err());
    let mut count = good.clone();
    count[5..9].copy_from_slice(&1_000_000u32.to_le_bytes());
    assert_eq!(
        Package::open(&count, &PackageLimits::default()).unwrap_err(),
        PackageError::Limit("entry count")
    );

    // Missing referenced files and a declared ID of another key.
    let missing = package(
        1,
        &manifest(r#", "background": {"scripts": ["b.js"]}"#),
        &[],
    );
    assert_eq!(
        Package::open(&missing, &PackageLimits::default()).unwrap_err(),
        PackageError::MissingFile("b.js".to_owned())
    );
    let other = id_of(2);
    let wrong_id = package(
        1,
        &format!(
            r#"{{"manifest_version": 2, "name": "T", "version": "1", "rustic": {{"api_version": 1, "min_host_version": "0.9", "id": "{other}"}}}}"#
        ),
        &[],
    );
    assert_eq!(
        Package::open(&wrong_id, &PackageLimits::default()).unwrap_err(),
        PackageError::IdMismatch
    );
}

#[test]
fn grants_revoke_withhold_and_scope_active_tab() {
    let set = PermissionSet::from_entries(["tabs", "activeTab", "https://a.example/*"]).unwrap();
    let mut grant = Grant::new(set.clone());
    let a = url("https://a.example/x");
    let b = url("https://b.example/x");
    assert!(grant.allows_url(&a, None));
    assert!(!grant.allows_url(&b, Some(7)));
    let epoch = grant.epoch();
    grant.grant_active_tab(7);
    assert!(grant.allows_url(&b, Some(7)));
    assert!(!grant.allows_url(&b, Some(8)));
    grant.end_active_tab(7);
    assert!(!grant.allows_url(&b, Some(7)));
    grant.withhold_host(MatchPattern::parse("https://a.example/*").unwrap());
    assert!(!grant.allows_url(&a, None));
    grant.revoke(&PermissionSet::from_entries(["tabs"]).unwrap());
    assert!(!grant.has(ApiPermission::Tabs));
    assert!(grant.epoch() > epoch);
    let warnings = PermissionSet::from_entries(["<all_urls>", "webRequestBlocking", "storage"])
        .unwrap()
        .warnings();
    assert_eq!(warnings[0], "Read and change all your data on all websites");
    assert!(warnings.contains(&"Block and change network requests".to_owned()));
    let prompt = PermissionPrompt::new(
        PromptKind::Install,
        id_of(1),
        "Name",
        PermissionSet::from_entries(["storage"]).unwrap(),
    );
    assert_eq!(
        prompt.render(),
        "Add \"Name\"?\nIt needs no special permissions.\n"
    );
}

fn sender(seed: u8, kind: ContextKind, private: bool) -> Sender {
    Sender {
        extension: id_of(seed),
        kind,
        url: url("https://page.example/"),
        private,
    }
}

#[test]
fn messages_are_attributed_bounded_and_refuse_stale_or_foreign_targets() {
    let mut router = MessageRouter::default();
    let background = router.register(sender(1, ContextKind::Background, false));
    let content = router.register(sender(
        1,
        ContextKind::ContentScript {
            tab: 3,
            frame: 0,
            document_epoch: 5,
        },
        false,
    ));
    let other = router.register(sender(2, ContextKind::Background, false));
    let private_page = router.register(sender(1, ContextKind::ExtensionPage, true));

    // Content → background: attributed to the registered content context.
    assert_eq!(
        router
            .send(content, &Target::Runtime, r#"{"a":1}"#)
            .unwrap(),
        [background]
    );
    let PortEvent::Message(delivery) = &router.take(background)[0] else {
        panic!()
    };
    assert_eq!(
        delivery.sender.kind,
        ContextKind::ContentScript {
            tab: 3,
            frame: 0,
            document_epoch: 5
        }
    );
    assert_eq!(delivery.sender.extension, id_of(1));
    assert!(router.take(other).is_empty());
    assert!(
        router.take(private_page).is_empty(),
        "private contexts are separate"
    );

    // Background → tab at the right and a stale epoch.
    let tab = |epoch| Target::Tab {
        tab: 3,
        frame: Some(0),
        document_epoch: Some(epoch),
    };
    assert_eq!(router.send(background, &tab(5), "1").unwrap(), [content]);
    assert_eq!(
        router.send(background, &tab(4), "1"),
        Err(MessageError::StaleDocument)
    );
    assert_eq!(
        router.send(content, &tab(5), "1"),
        Err(MessageError::ContentToTab)
    );
    assert_eq!(
        router.send(background, &Target::Extension(id_of(2)), "1"),
        Err(MessageError::CrossExtension)
    );
    assert_eq!(
        router.send(background, &Target::Runtime, "not json"),
        Err(MessageError::InvalidPayload)
    );
    let huge = format!(
        "\"{}\"",
        "x".repeat(rustic_extensions::messaging::MAX_MESSAGE_BYTES)
    );
    assert_eq!(
        router.send(background, &Target::Runtime, &huge),
        Err(MessageError::InvalidPayload)
    );
    let deep = format!("{}{}", "[".repeat(64), "]".repeat(64));
    assert_eq!(
        router.send(background, &Target::Runtime, &deep),
        Err(MessageError::InvalidPayload)
    );

    // Ports disconnect when a document navigates.
    router.take(content);
    let port = router.connect(background, &tab(5), "p").unwrap();
    assert!(matches!(
        router.take(content)[0],
        PortEvent::Connected { .. }
    ));
    router.post(background, port, "2").unwrap();
    assert_eq!(router.post(other, port, "2"), Err(MessageError::BadPort));
    router.document_gone(3, 0);
    assert_eq!(
        router.send(background, &tab(5), "1"),
        Err(MessageError::NoReceiver)
    );
    assert_eq!(router.take(background), [PortEvent::Disconnected(port)]);
    assert_eq!(router.port_count(), 0);
    router.unregister(background);
    assert_eq!(
        router.send(background, &Target::Runtime, "1"),
        Err(MessageError::UnknownContext)
    );
}

#[test]
fn storage_is_atomic_quota_bounded_and_ephemeral_in_private() {
    let mut area = StorageArea::new(32);
    let changes = area
        .set(&[("a".into(), "1".into()), ("b".into(), "\"x\"".into())])
        .unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(
        area.set(&[("c".into(), format!("\"{}\"", "y".repeat(40)))]),
        Err(StorageError::QuotaExceeded)
    );
    assert_eq!(area.get("c"), None, "a refused write changes nothing");
    assert_eq!(
        area.set(&[("d".into(), "nope".into())]),
        Err(StorageError::InvalidValue)
    );
    let saved = area.to_json().unwrap();
    let restored = StorageArea::from_json(&saved, 32).unwrap();
    assert_eq!(restored.get("b"), Some("\"x\""));
    assert_eq!(restored.bytes_in_use(), area.bytes_in_use());
    assert_eq!(area.remove(&["a".into()]).len(), 1);
    assert_eq!(StorageArea::ephemeral(10).to_json(), None);
}

#[test]
fn background_pages_suspend_queue_restart_and_fail() {
    let mut event_page = Lifecycle::new(false);
    let t = Duration::from_secs;
    assert_eq!(event_page.enable(t(0)), Action::None);
    assert_eq!(event_page.state(), State::Suspended);
    assert_eq!(event_page.dispatch("e1".into(), t(1)), Action::Start);
    assert_eq!(event_page.dispatch("e2".into(), t(1)), Action::None);
    assert_eq!(
        event_page.started(t(2)),
        Action::Deliver(vec!["e1".into(), "e2".into()])
    );
    event_page.hold(t(3));
    assert_eq!(
        event_page.tick(t(60)),
        Action::None,
        "an open port keeps it alive"
    );
    event_page.release(t(60));
    assert_eq!(event_page.tick(t(70)), Action::None);
    assert_eq!(event_page.tick(t(80)), Action::Unload);
    assert_eq!(event_page.state(), State::Suspended);

    let mut persistent = Lifecycle::new(true);
    assert_eq!(persistent.enable(t(0)), Action::Start);
    assert_eq!(
        persistent.tick(t(11)),
        Action::Start,
        "a page that never starts counts as crashed"
    );
    persistent.started(t(12));
    assert_eq!(
        persistent.tick(t(1000)),
        Action::None,
        "persistent pages are not suspended"
    );
    assert_eq!(persistent.crashed(t(1001)), Action::Start);
    assert_eq!(persistent.crashed(t(1002)), Action::Start);
    assert_eq!(persistent.crashed(t(1003)), Action::Start);
    assert_eq!(
        persistent.crashed(t(1004)),
        Action::Fail,
        "a fourth crash in a minute stops it"
    );
    assert_eq!(persistent.state(), State::Failed);
    assert_eq!(persistent.dispatch("x".into(), t(1005)), Action::None);

    // OS suspension (mobile): events wait in a bounded queue.
    let mut mobile = Lifecycle::new(true);
    mobile.enable(t(0));
    mobile.started(t(0));
    assert_eq!(mobile.os_suspend(), Action::Unload);
    for index in 0..MAX_PENDING_EVENTS + 5 {
        mobile.dispatch(format!("e{index}"), t(1));
    }
    assert_eq!(mobile.dropped_events(), 5);
    assert!(!mobile.can_answer_now());
    assert_eq!(mobile.os_resume(t(2)), Action::Start);
    let Action::Deliver(events) = mobile.started(t(3)) else {
        panic!()
    };
    assert_eq!(events.len(), MAX_PENDING_EVENTS);
    assert_eq!(events[0], "e5");
}

struct Grants(Vec<(ExtensionId, Grant, u64)>);

impl GrantLookup for Grants {
    fn grant(&self, extension: &ExtensionId) -> Option<&Grant> {
        self.0
            .iter()
            .find(|(id, ..)| id == extension)
            .map(|(_, grant, _)| grant)
    }
    fn install_order(&self, extension: &ExtensionId) -> u64 {
        self.0
            .iter()
            .find(|(id, ..)| id == extension)
            .map_or(0, |(.., order)| *order)
    }
    fn web_accessible(&self, _: &ExtensionId, path: &str) -> bool {
        path == "noop.js"
    }
}

fn details(target: &str) -> RequestDetails {
    RequestDetails {
        request_id: 1,
        url: url(target),
        method: "GET".into(),
        resource_type: ResourceType::Script,
        tab_id: Some(1),
        frame_id: 0,
        initiator: Some("https://page.example".into()),
        private: false,
        browser_internal: false,
        document_epoch: 0,
        headers: vec![
            ("Cookie".into(), "secret".into()),
            ("X-A".into(), "1".into()),
        ],
        status_code: None,
        redirect_url: None,
    }
}

fn blocking_grant() -> Grant {
    Grant::new(
        PermissionSet::from_entries(["webRequest", "webRequestBlocking", "<all_urls>"]).unwrap(),
    )
}

#[test]
fn blocking_listeners_merge_deterministically() {
    let (old, new, narrow) = (id_of(1), id_of(2), id_of(3));
    let grants = Grants(vec![
        (old.clone(), blocking_grant(), 1),
        (new.clone(), blocking_grant(), 2),
        (
            narrow.clone(),
            Grant::new(
                PermissionSet::from_entries([
                    "webRequest",
                    "webRequestBlocking",
                    "https://other.example/*",
                ])
                .unwrap(),
            ),
            3,
        ),
    ]);
    let mut hub = WebRequestHub::default();
    let filter =
        || RequestFilter::from_json(&Value::parse(r#"{"urls":["<all_urls>"]}"#).unwrap()).unwrap();
    for id in [&new, &old, &narrow] {
        let grant = &grants.grant(id).unwrap().clone();
        hub.add_listener(id, grant, Event::BeforeRequest, filter(), &["blocking"])
            .unwrap();
    }
    let observer_grant = Grant::new(PermissionSet::from_entries(["webRequest"]).unwrap());
    assert_eq!(
        hub.add_listener(
            &old,
            &observer_grant,
            Event::BeforeRequest,
            filter(),
            &["blocking"]
        ),
        Err(WebRequestError::NoBlockingPermission)
    );
    assert_eq!(
        hub.add_listener(
            &old,
            &blocking_grant(),
            Event::Completed,
            filter(),
            &["blocking"]
        ),
        Err(WebRequestError::NotBlockable)
    );
    // Order is install order, and the narrow extension never sees the URL.
    let audience: Vec<_> = hub
        .audience(
            Event::BeforeRequest,
            &details("https://cdn.example/a.js"),
            &grants,
        )
        .iter()
        .map(|listener| listener.extension.clone())
        .collect();
    assert_eq!(audience, [old.clone(), new.clone()]);

    // Both redirect: the newest wins and the conflict is noted.
    let answers = |old_answer: &'static str, new_answer: &'static str| {
        let (old, new) = (old.clone(), new.clone());
        move |listener: &rustic_extensions::web_request::Listener, _: &Value| {
            let text = if listener.extension == old {
                old_answer
            } else if listener.extension == new {
                new_answer
            } else {
                "null"
            };
            Ok(Value::parse(text).unwrap())
        }
    };
    let mut call = answers(
        r#"{"redirectUrl":"https://old.example/"}"#,
        r#"{"redirectUrl":"https://new.example/"}"#,
    );
    let decision = hub.dispatch(
        Event::BeforeRequest,
        &details("https://cdn.example/a.js"),
        &grants,
        &mut call,
        &mut |_, _| {},
    );
    assert_eq!(decision.redirect, Some(url("https://new.example/")));
    assert!(
        decision
            .notes
            .iter()
            .any(|note| note.contains("redirect conflict"))
    );
    // Cancel beats any redirect.
    let mut call = answers(
        r#"{"cancel":true}"#,
        r#"{"redirectUrl":"https://new.example/"}"#,
    );
    let decision = hub.dispatch(
        Event::BeforeRequest,
        &details("https://cdn.example/a.js"),
        &grants,
        &mut call,
        &mut |_, _| {},
    );
    assert!(decision.cancel);
    assert_eq!(decision.redirect, None);
    // A redirect to the same URL (a loop) or a foreign scheme is refused;
    // one to a web-accessible packaged resource becomes a substitution.
    let mut call = answers(
        r#"{"redirectUrl":"https://cdn.example/a.js"}"#,
        r#"{"redirectUrl":"javascript:alert(1)"}"#,
    );
    let decision = hub.dispatch(
        Event::BeforeRequest,
        &details("https://cdn.example/a.js"),
        &grants,
        &mut call,
        &mut |_, _| {},
    );
    assert_eq!(decision.redirect, None);
    let resource = format!(r#"{{"redirectUrl":"rustic-extension://{new}/noop.js"}}"#);
    let resource: &'static str = Box::leak(resource.into_boxed_str());
    let mut call = answers("null", resource);
    let decision = hub.dispatch(
        Event::BeforeRequest,
        &details("https://cdn.example/a.js"),
        &grants,
        &mut call,
        &mut |_, _| {},
    );
    assert_eq!(decision.resource, Some((new.clone(), "noop.js".to_owned())));
    let foreign = format!(r#"{{"redirectUrl":"rustic-extension://{old}/noop.js"}}"#);
    let foreign: &'static str = Box::leak(foreign.into_boxed_str());
    let mut call = answers("null", foreign);
    let decision = hub.dispatch(
        Event::BeforeRequest,
        &details("https://cdn.example/a.js"),
        &grants,
        &mut call,
        &mut |_, _| {},
    );
    assert_eq!(
        decision.resource, None,
        "another extension's resources are off limits"
    );

    // Timeouts follow the listener's failure policy.
    let mut fail_closed = WebRequestHub::default();
    fail_closed
        .add_listener(
            &old,
            &blocking_grant(),
            Event::BeforeRequest,
            filter(),
            &["blocking", "rusticFailClosed"],
        )
        .unwrap();
    let mut timeout =
        |_: &rustic_extensions::web_request::Listener, _: &Value| Err(CallbackError::Timeout);
    assert!(
        fail_closed
            .dispatch(
                Event::BeforeRequest,
                &details("https://x.example/"),
                &grants,
                &mut timeout,
                &mut |_, _| {}
            )
            .cancel
    );
    assert!(
        !hub.dispatch(
            Event::BeforeRequest,
            &details("https://x.example/"),
            &grants,
            &mut timeout,
            &mut |_, _| {}
        )
        .cancel
    );

    // Browser-internal and private requests are hidden without a grant.
    let mut internal = details("https://x.example/");
    internal.browser_internal = true;
    assert!(
        hub.audience(Event::BeforeRequest, &internal, &grants)
            .is_empty()
    );
    let mut private = details("https://x.example/");
    private.private = true;
    assert!(
        hub.audience(Event::BeforeRequest, &private, &grants)
            .is_empty()
    );
}

#[test]
fn header_changes_keep_protected_fields() {
    let id = id_of(1);
    let grants = Grants(vec![(id.clone(), blocking_grant(), 1)]);
    let mut hub = WebRequestHub::default();
    hub.add_listener(
        &id,
        &blocking_grant(),
        Event::BeforeSendHeaders,
        RequestFilter::from_json(&Value::parse(r#"{"urls":["<all_urls>"]}"#).unwrap()).unwrap(),
        &["blocking", "requestHeaders"],
    )
    .unwrap();
    let mut call = |_: &rustic_extensions::web_request::Listener, details: &Value| {
        assert!(details.get("requestHeaders").is_some());
        Ok(Value::parse(
            r#"{"requestHeaders":[{"name":"Cookie","value":"forged"},{"name":"X-B","value":"2"}]}"#,
        )
        .unwrap())
    };
    let decision = hub.dispatch(
        Event::BeforeSendHeaders,
        &details("https://x.example/"),
        &grants,
        &mut call,
        &mut |_, _| {},
    );
    let headers = decision.request_headers.unwrap();
    assert!(headers.contains(&("Cookie".into(), "secret".into())));
    assert!(headers.contains(&("X-B".into(), "2".into())));
    assert!(!headers.iter().any(|(name, _)| name == "X-A"));
    assert!(
        decision
            .notes
            .iter()
            .any(|note| note.contains("protected header"))
    );
    assert!(
        BlockingResponse::from_json(
            &Value::parse(r#"{"requestHeaders":[{"name":"Bad Name","value":"x"}]}"#).unwrap()
        )
        .is_err()
    );
}

#[test]
fn response_filters_need_permission_and_pass_through_on_failure() {
    let page = url("https://site.example/");
    let none = Grant::new(
        PermissionSet::from_entries(["webRequest", "webRequestBlocking", "<all_urls>"]).unwrap(),
    );
    assert!(StreamFilter::new(&none, &page, None).is_err());
    let grant = Grant::new(
        PermissionSet::from_entries([
            "webRequest",
            "webRequestBlocking",
            "rustic.responseFilter",
            "https://site.example/*",
        ])
        .unwrap(),
    );
    assert!(StreamFilter::new(&grant, &url("https://other.example/"), None).is_err());
    let mut filter = StreamFilter::new(&grant, &page, None).unwrap();
    let out = filter_body(&mut filter, b"<p>ad</p>", &mut |chunk| {
        Ok(String::from_utf8_lossy(chunk)
            .replace("ad", "")
            .into_bytes())
    });
    assert_eq!(out, b"<p></p>");
    let mut failing = StreamFilter::new(&grant, &page, None).unwrap();
    assert_eq!(
        filter_body(&mut failing, b"body", &mut |_| Err(())),
        b"body"
    );
    let mut overflow = StreamFilter::new(&grant, &page, None).unwrap();
    assert!(
        overflow
            .network_data(&vec![1; MAX_BUFFERED_BYTES])
            .is_empty()
    );
    assert_eq!(overflow.network_data(b"x").len(), MAX_BUFFERED_BYTES + 1);
    assert_eq!(overflow.status(), FilterStatus::Failed);
}

fn installed_system(
    seed: u8,
    extra: &str,
    files: &[(&str, &str)],
) -> (ExtensionSystem, ExtensionId) {
    let mut system = ExtensionSystem::new();
    let package = Package::open(
        &package(seed, &manifest(extra), files),
        &PackageLimits::default(),
    )
    .unwrap();
    let id = package.id().clone();
    system.request_install(package).unwrap();
    system.approve_install(&id, Duration::ZERO).unwrap();
    (system, id)
}

#[test]
fn updates_need_the_same_key_a_newer_version_and_approval_for_more() {
    let (mut system, id) = installed_system(1, r#", "permissions": ["storage"]"#, &[]);
    let v2 = |extra: &str, version: &str, seed: u8| {
        let text = format!(
            r#"{{"manifest_version": 2, "name": "Test", "version": "{version}", "rustic": {{"api_version": 1, "min_host_version": "0.9"}}{extra}}}"#
        );
        Package::open(&package(seed, &text, &[]), &PackageLimits::default()).unwrap()
    };
    let record_for = |package: &Package, seed: u8| {
        let record = UpdateRecord {
            id: package.id().clone(),
            version: package.manifest().version,
            sha256: package.digest(),
        };
        (record.to_json(), record.sign(&key(seed)).to_vec())
    };
    // Rollback.
    let old = v2(r#", "permissions": ["storage"]"#, "0.9", 1);
    let (json, signature) = record_for(&old, 1);
    assert!(matches!(
        system.offer_update(&id, &json, &signature, old),
        Err(rustic_extensions::system::SystemError::Update(
            UpdateError::NotNewer
        ))
    ));
    // Another key.
    let foreign = v2("", "2.0", 2);
    let (json, signature) = record_for(&foreign, 2);
    assert!(
        system
            .offer_update(&id, &json, &signature, foreign)
            .is_err()
    );
    // A record for other bytes.
    let newer = v2(r#", "permissions": ["storage"]"#, "2.0", 1);
    let other = v2(
        r#", "permissions": ["storage"], "description": "x""#,
        "2.0",
        1,
    );
    let (json, signature) = record_for(&other, 1);
    assert!(matches!(
        system.offer_update(&id, &json, &signature, newer),
        Err(rustic_extensions::system::SystemError::Update(
            UpdateError::DigestMismatch
        ))
    ));
    // A plain update applies; one asking for more waits.
    let newer = v2(r#", "permissions": ["storage"]"#, "2.0", 1);
    let (json, signature) = record_for(&newer, 1);
    assert_eq!(
        system.offer_update(&id, &json, &signature, newer).unwrap(),
        None
    );
    assert_eq!(
        system.get(&id).unwrap().package.manifest().version,
        Version([2, 0, 0, 0])
    );
    let wider = v2(r#", "permissions": ["storage", "tabs"]"#, "3.0", 1);
    let (json, signature) = record_for(&wider, 1);
    let prompt = system
        .offer_update(&id, &json, &signature, wider)
        .unwrap()
        .unwrap();
    assert_eq!(
        system.get(&id).unwrap().package.manifest().version,
        Version([2, 0, 0, 0])
    );
    assert_eq!(prompt.lines, ["Read your browsing history"]);
    system.accept_prompt(&prompt).unwrap();
    assert_eq!(
        system.get(&id).unwrap().package.manifest().version,
        Version([3, 0, 0, 0])
    );
    assert!(system.get(&id).unwrap().grant.has(ApiPermission::Tabs));
    // A bad record signature.
    assert!(
        UpdateRecord::verify(
            &json,
            &[0; 64],
            system.get(&id).unwrap().package.public_key()
        )
        .is_err()
    );

    // Revocation disables at once.
    let mut revocations = RevocationList::default();
    revocations.revoke_below(id.clone(), Version([4, 0, 0, 0]));
    system.revocations = revocations;
    let effects = system.apply_revocations();
    assert!(effects.contains(&Effect::RemoveWorlds(id.clone())));
    assert!(!system.get(&id).unwrap().enabled);
    assert!(system.enable(&id, Duration::ZERO).is_err());
}

#[test]
fn content_scripts_follow_grants_frames_and_private_sessions() {
    let (mut system, id) = installed_system(
        1,
        r#", "permissions": ["https://*.example.com/*"],
           "content_scripts": [{"matches": ["https://*.example.com/*"], "exclude_globs": ["*nope*"], "js": ["c.js"]},
                               {"matches": ["<all_urls>"], "js": ["all.js"], "all_frames": true}]"#,
        &[("c.js", ""), ("all.js", "")],
    );
    let page = url("https://www.example.com/x");
    assert_eq!(
        system.content_scripts_for(&page, 1, true, false),
        [(id.clone(), 0), (id.clone(), 1)]
    );
    assert_eq!(
        system.content_scripts_for(&page, 1, false, false),
        [(id.clone(), 1)]
    );
    assert!(
        system
            .content_scripts_for(&url("https://www.example.com/nope"), 1, true, false)
            .len()
            == 1
    );
    assert!(
        system
            .content_scripts_for(&url("https://other.org/"), 1, true, false)
            .is_empty(),
        "no host grant"
    );
    assert!(
        system.content_scripts_for(&page, 1, true, true).is_empty(),
        "private needs a grant"
    );
    system.set_private_allowed(&id, true).unwrap();
    assert_eq!(system.content_scripts_for(&page, 1, true, true).len(), 2);
    system
        .revoke(
            &id,
            &PermissionSet::from_entries(["https://*.example.com/*"]).unwrap(),
        )
        .unwrap();
    assert!(system.content_scripts_for(&page, 1, true, false).is_empty());
}

#[test]
fn actions_keep_per_tab_state_and_diagnostics_redact() {
    let action = rustic_extensions::manifest::Action {
        kind: rustic_extensions::manifest::ActionKind::Page,
        default_title: Some("T".into()),
        default_popup: None,
        default_icon: None,
    };
    let mut model = ActionModel::new(&action);
    assert!(!model.visible(1));
    model.set(
        Some(1),
        rustic_extensions::ui::ActionState {
            badge_text: Some("123456".into()),
            enabled: Some(true),
            ..Default::default()
        },
    );
    assert!(model.visible(1));
    assert_eq!(model.effective(1).badge_text.as_deref(), Some("1234"));
    assert_eq!(model.effective(2).title.as_deref(), Some("T"));
    model.tab_gone(1);
    assert!(!model.visible(1));
    assert_eq!(
        redact_credentials("failed https://user:pw@host.example/p?q and ws://a@b"),
        "failed https://host.example/p?q and ws://b"
    );
}
