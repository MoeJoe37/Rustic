//! Cosmetic filters, procedural selectors, HTML filters and scriptlets on
//! real documents (BLK-03), through the engine's cosmetic plan.

use rustic_block::content::{apply_cosmetics, apply_scriptlets, reapply};
use rustic_block::dynamic::{DynamicRules, Switch};
use rustic_block::engine::BlockEngine;
use rustic_block::filter::parse_line;
use rustic_block::procedural::{Action, ProceduralSelector, Step};
use rustic_block::resources::scriptlet_program;
use rustic_engine::{Engine, ScriptedDocument, TaskLimits};
use rustic_html::ParserLimits;
use rustic_net::site::PublicSuffixList;
use rustic_url::Url;

fn url(text: &str) -> Url {
    Url::parse(text, None).unwrap()
}

fn page(engine: &mut Engine, markup: &str) -> ScriptedDocument {
    let mut load = engine.begin_document(ParserLimits::default()).unwrap();
    load.feed(markup.as_bytes()).unwrap();
    load.finish()
        .unwrap()
        .into_scripted(TaskLimits::default())
        .unwrap()
}

fn eval(document: &mut ScriptedDocument, source: &str) -> String {
    document
        .evaluate_for_devtools(&rustic_js::Source::from_str_limited(source, 1 << 20).unwrap())
        .unwrap()
        .unwrap()
}

fn engine_with(lines: &[&str]) -> BlockEngine {
    let engine = BlockEngine::new(PublicSuffixList::parse("com\ntest\n").unwrap(), false);
    let filters = lines
        .iter()
        .filter_map(|line| parse_line(line).unwrap())
        .collect();
    engine.publish(filters, DynamicRules::default());
    engine
}

const MARKUP: &str = r#"<!DOCTYPE html><html><head></head><body>
<div id="ad-top" class="banner">Buy now</div>
<div class="post"><p>Story</p></div>
<div class="post"><p>Sponsored content</p><span class="x">!</span></div>
<section><article data-kind="promo">promo</article></section>
<p id="tracker" onclick="x()" class="keep strip-me">text</p>
<script>var page = 1;</script>
</body></html>"#;

#[test]
fn procedural_selectors_parse_into_bounded_plans() {
    let plan = ProceduralSelector::parse("div.post:has-text(/sponsored/i):upward(1)").unwrap();
    assert_eq!(plan.steps[0], Step::Css("div.post".to_owned()));
    assert_eq!(plan.steps.len(), 3);
    assert_eq!(plan.action, Action::Hide);
    let plan = ProceduralSelector::parse(".a:has(> span:has-text(x)):remove()").unwrap();
    assert!(matches!(plan.steps[1], Step::Has(_)));
    assert_eq!(plan.action, Action::Remove);
    // Plain CSS `:has()`/`:not()` stays CSS and becomes a style rule.
    let plain = ProceduralSelector::parse("div:not(.x):has(p)").unwrap();
    assert_eq!(
        plain.as_css().unwrap(),
        "div:not(.x):has(p){display:none!important}"
    );
    let style = ProceduralSelector::parse("#x:style(color: red !important)").unwrap();
    assert_eq!(style.as_css().unwrap(), "#x{color: red !important}");
    // Hostile input.
    for bad in [
        "div:style(background: url(https://evil/))",
        "div:has-text(/(unclosed/)",
        "div:xpath(//a)",
        "div:remove():has-text(x)",
        "div:upward(0)",
        "div:upward(100000)",
        &"div:has(".repeat(10),
        &format!("div{}", ":has-text(a)".repeat(20)),
    ] {
        assert!(ProceduralSelector::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn cosmetic_filters_hide_and_remove_in_an_isolated_world() {
    let engine = engine_with(&[
        "##.banner",
        "example.test##div.post:has-text(Sponsored)",
        "example.test##article[data-kind]:upward(1):style(outline: 1px solid red)",
        "example.test##p#tracker:remove-attr(onclick)",
        "example.test##p#tracker:remove-class(/^strip/)",
        "example.test##span.x:remove()",
        "other.test##div.post",
        "example.test#@#.banner",
        "example.test##^script:has-text(page)",
    ]);
    let plan = engine.cosmetic_plan(&url("https://www.example.test/"));
    // The exception removes the generic rule here.
    assert!(!plan.css.contains(".banner"), "{}", plan.css);
    assert_eq!(plan.procedural.len(), 5);
    assert_eq!(plan.html.len(), 1);
    let elsewhere = engine.cosmetic_plan(&url("https://other.test/"));
    assert!(elsewhere.css.contains(".banner{display:none!important}"));
    assert!(elsewhere.css.contains("div.post{display:none!important}"));

    let mut engine_host = Engine::new(8);
    let mut document = page(&mut engine_host, MARKUP);
    let (mut world, matched) = apply_cosmetics(&mut document, &plan).unwrap();
    assert!(matched >= 5, "{matched}");
    let style = eval(
        &mut document,
        "document.querySelectorAll('.post')[1].getAttribute('style')",
    );
    assert!(style.contains("display:none"), "{style}");
    assert_eq!(
        eval(
            &mut document,
            "document.querySelectorAll('.post')[0].getAttribute('style')"
        ),
        "null"
    );
    assert!(
        eval(
            &mut document,
            "document.querySelector('section').getAttribute('style')"
        )
        .contains("outline")
    );
    assert_eq!(
        eval(
            &mut document,
            "document.getElementById('tracker').hasAttribute('onclick')"
        ),
        "false"
    );
    assert_eq!(
        eval(
            &mut document,
            "document.getElementById('tracker').className"
        ),
        "keep"
    );
    assert_eq!(
        eval(&mut document, "document.querySelectorAll('span.x').length"),
        "0"
    );
    assert_eq!(
        eval(&mut document, "document.querySelectorAll('script').length"),
        "0"
    );
    // The page cannot see the evaluator.
    assert_eq!(
        eval(&mut document, "typeof __rusticBlockApply"),
        "undefined"
    );
    // New content is filtered on re-application.
    eval(
        &mut document,
        "var d = document.createElement('div'); d.className = 'post'; d.textContent = 'Sponsored'; document.body.appendChild(d); 1",
    );
    assert!(reapply(&mut document, &mut world).unwrap() >= 1);
    assert!(
        eval(
            &mut document,
            "document.querySelectorAll('.post')[2].getAttribute('style')"
        )
        .contains("display:none")
    );

    // The style sheet goes in for plain rules.
    let mut other = page(&mut engine_host, MARKUP);
    apply_cosmetics(&mut other, &elsewhere).unwrap();
    assert!(
        eval(
            &mut other,
            "document.querySelector('style[data-rustic-block]').textContent"
        )
        .contains(".banner")
    );
}

#[test]
fn document_options_switches_and_trust_turn_cosmetics_off() {
    let engine = engine_with(&[
        "##.banner",
        "example.test##.specific",
        "@@||quiet.test^$elemhide",
        "@@||generic.test^$generichide",
        "generic.test##.only-here",
    ]);
    assert!(engine.cosmetic_plan(&url("https://quiet.test/")).is_empty());
    let generic = engine.cosmetic_plan(&url("https://generic.test/"));
    assert!(!generic.css.contains(".banner") && generic.css.contains(".only-here"));
    let mut rules = DynamicRules::default();
    rules.set_switch(Switch::NoCosmeticFiltering, "example.test", Some(true));
    rules.trust("trusted.test");
    engine.set_rules(rules);
    assert!(
        engine
            .cosmetic_plan(&url("https://example.test/"))
            .is_empty()
    );
    assert!(
        engine
            .cosmetic_plan(&url("https://trusted.test/"))
            .is_empty()
    );
    assert!(
        !engine
            .cosmetic_plan(&url("https://another.test/"))
            .is_empty()
    );
}

#[test]
fn scriptlets_run_in_the_page_world_with_json_arguments() {
    let engine = engine_with(&[
        "example.test##+js(set-constant, adsEnabled, false)",
        "example.test##+js(aopr, trackUser)",
        "example.test##+js(nostif, popup)",
        "example.test##+js(json-prune, ads)",
        "example.test##+js(set-constant, injected, \"); throw 1; (\")",
        "example.test##+js(no-such-scriptlet)",
        "example.test#@#+js(nostif, popup)",
        "other.test##+js(set-constant, adsEnabled, true)",
    ]);
    let plan = engine.cosmetic_plan(&url("https://example.test/"));
    assert_eq!(plan.scriptlets.len(), 5, "{:?}", plan.scriptlets);
    let mut host = Engine::new(8);
    let mut document = page(&mut host, "<!DOCTYPE html><html><body></body></html>");
    let unknown = apply_scriptlets(&mut document, &plan).unwrap();
    assert_eq!(unknown, vec!["no-such-scriptlet".to_owned()]);
    assert_eq!(
        eval(&mut document, "adsEnabled = true; adsEnabled"),
        "false"
    );
    assert_eq!(
        eval(
            &mut document,
            "try { trackUser; 'read' } catch (e) { e instanceof ReferenceError }"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut document,
            "JSON.stringify(JSON.parse('{\"ads\":1,\"x\":2}'))"
        ),
        "{\"x\":2}"
    );
    // A hostile argument stays data: the value is not a known constant.
    assert_eq!(eval(&mut document, "typeof injected"), "undefined");
    // No generic scriptlets, and the program only names packaged code.
    assert!(parse_line("##+js(set-constant, a, 1)").is_err());
    let (source, _) = scriptlet_program(&[(
        "set".to_owned(),
        vec!["a\u{2028}b".to_owned(), "1".to_owned()],
    )]);
    assert!(!source.contains('\u{2028}'));
}
