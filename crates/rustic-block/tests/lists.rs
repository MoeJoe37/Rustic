//! Filter lists, dynamic rules, the logger, the dashboard models and the
//! feature matrix (BLK-01, BLK-05, BLK-06).

use rustic_block::dashboard::{
    Dashboard, PickedElement, PopupModel, RestoreError, picker_candidates, render_dashboard,
    zap_plan,
};
use rustic_block::dynamic::{Action, DynamicRules, RuleType, Switch};
use rustic_block::engine::BlockEngine;
use rustic_block::filter::{Filter, FilterError, parse_line, types};
use rustic_block::lists::{
    ListAuth, ListError, ListLimits, ListManager, authenticate, compile, sign,
};
use rustic_block::logger::{Logger, Outcome, redact_url};
use rustic_block::matrix::{FEATURES, Status, UPSTREAM, gaps};
use rustic_block::network::Verdict;
use rustic_block::request::BlockRequest;
use rustic_net::crypto::{SigningKey, sha256};
use rustic_net::site::PublicSuffixList;
use rustic_url::Url;

fn psl() -> PublicSuffixList {
    PublicSuffixList::parse("com\ntest\n").unwrap()
}

fn url(text: &str) -> Url {
    Url::parse(text, None).unwrap()
}

const LIST: &str = "! Title: Test list
! Version: 3
! Expires: 2 days
! License: CC0
||ads.test^
!#if env_firefox
||firefox-only.test^
!#else
||not-firefox.test^
!#endif
!#if ext_ublock && !env_mobile
example.test##.banner
!#endif
||bad^$nonsense
!#include extra.txt
!#include ../escape.txt
!#include https://evil.test/list.txt
";

#[test]
fn lists_preprocess_and_report_errors() {
    let mut includes = Vec::new();
    let compiled = compile(LIST, &ListLimits::default(), &mut |path| {
        includes.push(path.to_owned());
        Some("||included.test^\n!#include nested.txt\n".to_owned())
    })
    .unwrap();
    assert_eq!(includes, vec!["extra.txt".to_owned()]);
    assert_eq!(compiled.metadata.title.as_deref(), Some("Test list"));
    assert_eq!(compiled.metadata.expires_hours, Some(48));
    assert_eq!(compiled.metadata.license.as_deref(), Some("CC0"));
    let raws: Vec<String> = compiled
        .filters
        .iter()
        .map(|filter| match filter {
            Filter::Network(network) => network.raw.clone(),
            Filter::Cosmetic(cosmetic) => cosmetic.raw.clone(),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        raws,
        [
            "||ads.test^",
            "||not-firefox.test^",
            "example.test##.banner",
            "||included.test^"
        ]
    );
    assert_eq!(compiled.error_count, 1);
    assert!(matches!(
        compiled.errors[0].1,
        FilterError::UnknownOption(_)
    ));
    // Budgets and structure.
    assert_eq!(
        compile(
            "!#if true\n||a.test^\n",
            &ListLimits::default(),
            &mut |_| None
        ),
        Err(ListError::BadConditional(2))
    );
    assert_eq!(
        compile("!#endif\n", &ListLimits::default(), &mut |_| None),
        Err(ListError::BadConditional(1))
    );
    let limits = ListLimits {
        max_regex_filters: 1,
        ..ListLimits::default()
    };
    assert_eq!(
        compile("/a+/\n/b+/\n", &limits, &mut |_| None),
        Err(ListError::OverBudget("regular expressions"))
    );
    let limits = ListLimits {
        max_lines: 2,
        ..ListLimits::default()
    };
    assert_eq!(
        compile("a\nb\nc\n", &limits, &mut |_| None),
        Err(ListError::OverBudget("lines"))
    );
}

#[test]
fn updates_are_authenticated_transactional_and_roll_back() {
    let key = SigningKey::from_seed(&[7; 32]).unwrap();
    let mut lists = ListManager::new(ListLimits::default());
    lists.subscribe(
        "signed",
        "Signed",
        "https://lists.test/signed.txt",
        ListAuth::Signed(key.public_key()),
    );
    lists.subscribe(
        "pinned",
        "Pinned",
        "https://lists.test/pinned.txt",
        ListAuth::Digest(sha256(b"||pinned.test^\n")),
    );
    let none = &mut |_: &str| None;
    let v1 = b"||one.test^\n";
    let v2 = b"||two.test^\n";
    assert_eq!(
        lists.update("signed", v1, None, 0, none),
        Err(ListError::Unauthenticated)
    );
    assert_eq!(
        lists.update("signed", v1, Some(&sign(&key, v2)), 0, none),
        Err(ListError::Unauthenticated)
    );
    let report = lists
        .update("signed", v1, Some(&sign(&key, v1)), 10, none)
        .unwrap();
    assert_eq!(report.filters, 1);
    lists
        .update("signed", v2, Some(&sign(&key, v2)), 20, none)
        .unwrap();
    // A failing update keeps the active version and records the failure.
    let huge = format!("{}\n", "/x+/\n".repeat(6000));
    assert!(
        lists
            .update(
                "signed",
                huge.as_bytes(),
                Some(&sign(&key, huge.as_bytes())),
                30,
                none
            )
            .is_err()
    );
    let active = |lists: &ListManager| match &lists.active_filters()[0] {
        Filter::Network(network) => network.raw.clone(),
        _ => unreachable!(),
    };
    assert_eq!(active(&lists), "||two.test^");
    assert!(lists.get("signed").unwrap().last_error.is_some());
    lists.rollback("signed").unwrap();
    assert_eq!(active(&lists), "||one.test^");
    assert!(
        lists
            .update("pinned", b"||other.test^\n", None, 0, none)
            .is_err()
    );
    assert!(
        lists
            .update("pinned", b"||pinned.test^\n", None, 0, none)
            .is_ok()
    );
    assert!(!authenticate(&ListAuth::Digest([0; 32]), b"x", None));
    // Due after its expiry (default four days without a header).
    assert!(lists.due(20 + 97 * 3600).contains(&"signed"));
    assert!(!lists.due(20 + 3600).contains(&"signed"));
    assert_eq!(lists.rollback("unknown"), Err(ListError::Unknown));
}

fn decide(engine: &BlockEngine, target: &str, document: &str, kind: u32) -> Verdict {
    engine
        .decide(&url(target), Some(&url(document)), kind, "GET")
        .0
}

#[test]
fn dynamic_rules_switches_and_trusted_sites_override_static_filters() {
    let (rules, errors) = DynamicRules::parse(
        "* * 3p-script block
example.test cdn.test * allow
example.test cdn.test * noop
news.test * 3p-frame block
* tracker.test * block
site.test https://ok.tracker.test/lib.js * allow
no-scripting: noscript.test true
no-remote-fonts: * true
trusted-site: trusted.test
garbage line
* cdn.test image block
",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    let engine = BlockEngine::new(psl(), false);
    let filters = ["||static.test^", "@@||allowed.test^"]
        .iter()
        .filter_map(|l| parse_line(l).unwrap())
        .collect();
    engine.publish(filters, rules.clone());
    // Type rule blocks a third-party script that static filters allow.
    assert_eq!(
        decide(
            &engine,
            "https://lib.other.test/a.js",
            "https://site.test/",
            types::SCRIPT
        ),
        Verdict::Block
    );
    assert_eq!(
        decide(
            &engine,
            "https://site.test/a.js",
            "https://site.test/",
            types::SCRIPT
        ),
        Verdict::Allow
    );
    // The later `noop` replaced `allow`: static filters decide, and the
    // 3p-script rule is not reached for a specific destination cell.
    assert_eq!(
        decide(
            &engine,
            "https://cdn.test/a.js",
            "https://example.test/",
            types::SCRIPT
        ),
        Verdict::Allow
    );
    // Destination rule; a URL rule overrides it.
    assert_eq!(
        decide(
            &engine,
            "https://x.tracker.test/p",
            "https://site.test/",
            types::IMAGE
        ),
        Verdict::Block
    );
    assert_eq!(
        decide(
            &engine,
            "https://ok.tracker.test/lib.js",
            "https://site.test/",
            types::SCRIPT
        ),
        Verdict::Allow
    );
    // Switches.
    assert_eq!(
        decide(
            &engine,
            "https://noscript.test/a.js",
            "https://noscript.test/",
            types::SCRIPT
        ),
        Verdict::Block
    );
    assert_eq!(
        decide(
            &engine,
            "https://fonts.test/f.woff2",
            "https://site.test/",
            types::FONT
        ),
        Verdict::Block
    );
    assert_eq!(
        decide(
            &engine,
            "https://site.test/f.woff2",
            "https://site.test/",
            types::FONT
        ),
        Verdict::Allow
    );
    // Static filters still apply where no rule does; trust disables all.
    assert_eq!(
        decide(
            &engine,
            "https://static.test/i.png",
            "https://site.test/",
            types::IMAGE
        ),
        Verdict::Block
    );
    assert_eq!(
        decide(
            &engine,
            "https://static.test/i.png",
            "https://trusted.test/",
            types::IMAGE
        ),
        Verdict::Allow
    );
    assert_eq!(
        decide(
            &engine,
            "https://lib.other.test/a.js",
            "https://www.trusted.test/",
            types::SCRIPT
        ),
        Verdict::Allow
    );
    // Round trip through text.
    let (again, errors) = DynamicRules::parse(&rules.to_text());
    assert!(errors.is_empty());
    assert_eq!(again, rules);
    let mut edited = rules.clone();
    edited.set_host_rule("*", "*", RuleType::ThirdPartyScript, None);
    edited.set_switch(Switch::NoRemoteFonts, "*", None);
    assert!(!edited.to_text().contains("3p-script"));
    let request = BlockRequest::new(
        &psl(),
        &url("https://x.tracker.test/"),
        Some(&url("https://a.test/")),
        types::IMAGE,
        "GET",
    );
    assert_eq!(edited.evaluate(&request).unwrap().0, Action::Block);
    // Popups.
    let mut popups = DynamicRules::default();
    popups.set_switch(Switch::NoPopups, "site.test", Some(true));
    engine.set_rules(popups);
    assert!(!engine.allow_popup(&url("https://site.test/"), &url("https://any.test/")));
    assert!(engine.allow_popup(&url("https://other.test/"), &url("https://any.test/")));
}

#[test]
fn the_logger_is_bounded_redacted_and_keeps_private_entries_local() {
    assert_eq!(
        redact_url("https://user:secret@x.test/p?q"),
        "https://x.test/p?q"
    );
    assert_eq!(redact_url("https://x.test/a@b"), "https://x.test/a@b");
    let mut logger = Logger::default();
    logger.record(
        "a.test",
        "https://u:p@t.test/",
        types::IMAGE,
        Outcome::Blocked,
        Some("||t.test^"),
        false,
    );
    logger.set_enabled(true);
    for index in 0..6000 {
        logger.record(
            "a.test",
            &format!("https://u:p@t.test/{index}"),
            types::IMAGE,
            Outcome::Blocked,
            Some("||t.test^"),
            index % 2 == 0,
        );
    }
    assert_eq!(logger.entries().count(), rustic_block::logger::MAX_ENTRIES);
    assert_eq!(logger.blocked_total(), 6001);
    assert!(logger.entries().all(|entry| !entry.url.contains("u:p")));
    let export = logger.export();
    assert_eq!(
        export.lines().count(),
        rustic_block::logger::MAX_ENTRIES / 2
    );
    assert!(!export.contains("u:p"));
    logger.forget_private();
    assert!(logger.entries().all(|entry| !entry.private));
}

#[test]
fn backup_restore_popup_picker_and_dashboard() {
    let engine = BlockEngine::new(psl(), false);
    let mut lists = ListManager::new(ListLimits::default());
    lists.subscribe(
        "easy",
        "Easy <List>",
        "https://lists.test/easy.txt",
        ListAuth::Digest([1; 32]),
    );
    let mut dashboard = Dashboard::default();
    assert!(dashboard.add_user_filter("||mine.test^"));
    assert!(!dashboard.add_user_filter("||bad^$nonsense"));
    dashboard.rules.trust("trusted.test");
    dashboard
        .rules
        .set_switch(Switch::NoPopups, "site.test", Some(true));
    dashboard.settings.logger = true;
    let report = dashboard.publish(&engine, &lists);
    assert_eq!(report.network_filters, 1);
    assert_eq!(
        decide(
            &engine,
            "https://mine.test/x",
            "https://site.test/",
            types::IMAGE
        ),
        Verdict::Block
    );

    let text = dashboard.backup(&lists);
    let backup = Dashboard::parse_backup(&text).unwrap();
    let mut restored = Dashboard::default();
    let mut restored_lists = ListManager::new(ListLimits::default());
    let skipped = restored.restore(backup, &mut restored_lists, |id| {
        (id == "easy").then_some(ListAuth::Digest([1; 32]))
    });
    assert!(skipped.is_empty());
    assert_eq!(restored, dashboard);
    assert_eq!(restored_lists.get("easy").unwrap().name, "Easy <List>");
    // Hostile backups are refused whole.
    assert_eq!(Dashboard::parse_backup("{}"), Err(RestoreError::Format));
    assert_eq!(
        Dashboard::parse_backup(&text.replace("trusted-site: trusted.test", "trusted-site: *")),
        Err(RestoreError::Rules(1))
    );
    assert_eq!(
        Dashboard::parse_backup(&text.replace("https://lists.test", "http://lists.test")),
        Err(RestoreError::Field("lists"))
    );

    let popup = PopupModel::new(&engine, &url("https://site.test/page"), true);
    assert_eq!(popup.blocked, 1);
    assert!(popup.filtering);
    assert!(popup.switches.contains(&("no-popups", true)));
    assert!(!PopupModel::new(&engine, &url("https://trusted.test/"), false).filtering);

    let path = [
        PickedElement {
            tag: "div".into(),
            classes: vec!["ad".into(), "x y".into()],
            nth_of_type: 2,
            ..Default::default()
        },
        PickedElement {
            tag: "section".into(),
            id: Some("main".into()),
            nth_of_type: 1,
            ..Default::default()
        },
    ];
    let candidates = picker_candidates("site.test", &path);
    assert_eq!(
        candidates[0],
        "site.test##section#main > div.ad:nth-of-type(2)"
    );
    assert!(candidates.contains(&"site.test##.ad".to_owned()));
    assert!(candidates.iter().all(|c| !c.contains("x y")));
    assert!(zap_plan("div.ad").is_some());
    assert!(zap_plan("div:has-text(x)").is_none());

    let html = render_dashboard(&dashboard, &lists, &engine);
    assert!(html.contains("Easy &lt;List&gt;"));
    assert!(html.contains(UPSTREAM.tag));
}

#[test]
fn the_feature_matrix_is_pinned_and_gaps_cite_debt() {
    assert_eq!(UPSTREAM.commit.len(), 40);
    assert!(FEATURES.len() > 20);
    for feature in gaps() {
        let note = match feature.status {
            Status::Partial(note) | Status::NotPorted(note) => note,
            Status::Ported => unreachable!(),
        };
        assert!(note.contains("TD-"), "{} has no debt entry", feature.name);
    }
    // Options inventoried as not ported are refused, never half-applied.
    for option in [
        "cname",
        "ipaddress=1.2.3.4",
        "permissions=x",
        "replace=/a/b/",
        "urlskip=?url",
        "uritransform=/a/b/",
    ] {
        assert!(
            matches!(
                parse_line(&format!("||x.test^${option}")),
                Err(FilterError::UnknownOption(_))
            ),
            "{option}"
        );
    }
    let xpath = parse_line("x.test##div:xpath(//a)").unwrap().unwrap();
    let (index, refused) = rustic_block::cosmetic::CosmeticIndex::new(&[xpath]);
    assert!(index.is_empty());
    assert_eq!(refused, vec!["x.test##div:xpath(//a)".to_owned()]);
}
