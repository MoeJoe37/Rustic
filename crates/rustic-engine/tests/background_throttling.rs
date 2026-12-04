//! PERF-11 (ADR 0119): visibility state, background timer alignment, CPU
//! budgets and hidden documents' animation frames, on a virtual clock.

use std::time::Duration;

use rustic_base::ManualClock;
use rustic_engine::{Engine, ScriptTurn, ScriptedDocument, TaskLimits, TimerPolicy, Visibility};
use rustic_html::ParserLimits;
use rustic_js::Source;

const MS: Duration = Duration::from_millis(1);
const SECOND: Duration = Duration::from_secs(1);

fn source(text: &str) -> Source {
    Source::from_str_limited(text, 4096).unwrap()
}

fn document(engine: &mut Engine) -> ScriptedDocument<ManualClock> {
    engine
        .begin_document(ParserLimits::default())
        .unwrap()
        .finish()
        .unwrap()
        .into_scripted_with_clock(TaskLimits::default(), ManualClock::default())
        .unwrap()
}

fn run(scripts: &mut ScriptedDocument<ManualClock>, text: &str) {
    scripts.queue_script(source(text)).unwrap();
    assert_eq!(scripts.run_next(), Ok(Some(ScriptTurn::Completed)));
}

/// Run every task due now.
fn drain(scripts: &mut ScriptedDocument<ManualClock>) -> usize {
    let mut turns = 0;
    while scripts.run_next().unwrap().is_some() {
        turns += 1;
    }
    turns
}

/// Advance the clock to each next timer deadline until `end`, counting the
/// wakeups (distinct times the host must wake the document).
fn wakeups_until(scripts: &mut ScriptedDocument<ManualClock>, end: Duration) -> usize {
    let mut wakeups = 0;
    let mut now = Duration::ZERO;
    while let Some(delay) = scripts.time_until_next_timer().unwrap() {
        if now + delay > end {
            break;
        }
        scripts.clock().advance(delay).unwrap();
        now += delay;
        wakeups += 1;
        drain(scripts);
    }
    wakeups
}

#[test]
fn visibility_state_and_visibilitychange_follow_the_host() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    run(
        &mut scripts,
        r#"
        var log = [];
        document.addEventListener("visibilitychange", (event) => {
            if (!event.bubbles || event.target !== document) throw "event shape";
            log.push(document.visibilityState + ":" + document.hidden);
            Promise.resolve().then(() => log.push("microtask"));
        });
        if (document.visibilityState !== "visible" || document.hidden) throw "initial state";
        "#,
    );
    assert_eq!(scripts.visibility(), Visibility::Visible);
    assert_eq!(scripts.set_visibility(Visibility::Hidden), Ok(true));
    assert_eq!(scripts.visibility(), Visibility::Hidden);
    // No change, no event.
    assert_eq!(scripts.set_visibility(Visibility::Hidden), Ok(false));
    assert_eq!(scripts.set_visibility(Visibility::Visible), Ok(true));
    run(
        &mut scripts,
        r#"
        const expected = "hidden:true,microtask,visible:false,microtask";
        if (log.join() !== expected) throw log.join();
        "#,
    );
}

#[test]
fn hidden_documents_align_timers_to_whole_seconds_in_due_order() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    scripts.set_visibility(Visibility::Hidden).unwrap();
    run(
        &mut scripts,
        r#"
        var trace = [];
        setTimeout(() => trace.push("c"), 700);
        setTimeout(() => trace.push("a"), 100);
        setTimeout(() => trace.push("b"), 250);
        setTimeout(() => trace.push("d"), 1700);
        "#,
    );
    // Three timers fall in the first second: one wakeup at 1 s, run in
    // due order (HTML timer ordering is kept).
    assert_eq!(scripts.time_until_next_timer(), Ok(Some(SECOND)));
    scripts.clock().advance(SECOND - MS).unwrap();
    assert_eq!(scripts.run_next(), Ok(None));
    scripts.clock().advance(MS).unwrap();
    assert_eq!(drain(&mut scripts), 3);
    assert_eq!(scripts.time_until_next_timer(), Ok(Some(SECOND)));
    scripts.clock().advance(SECOND).unwrap();
    assert_eq!(drain(&mut scripts), 1);
    run(
        &mut scripts,
        r#"if (trace.join("") !== "abcd") throw trace.join("");"#,
    );
}

#[test]
fn showing_a_document_restores_on_time_deadlines() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    scripts.set_visibility(Visibility::Hidden).unwrap();
    run(&mut scripts, "var ran = 0; setTimeout(() => ran++, 120);");
    assert_eq!(scripts.time_until_next_timer(), Ok(Some(SECOND)));
    scripts.clock().advance(20 * MS).unwrap();
    scripts.set_visibility(Visibility::Visible).unwrap();
    assert_eq!(scripts.time_until_next_timer(), Ok(Some(100 * MS)));
    scripts.clock().advance(100 * MS).unwrap();
    drain(&mut scripts);
    run(&mut scripts, "if (ran !== 1) throw ran;");
}

#[test]
fn nested_clamping_still_applies_and_long_hidden_chains_align_to_a_minute() {
    let mut engine = Engine::new(2);
    let mut scripts = document(&mut engine);
    // Visible: the spec's 4 ms clamp after five nested levels is unchanged.
    run(
        &mut scripts,
        "var count = 0; function tick() { if (++count < 8) setTimeout(tick); } setTimeout(tick);",
    );
    for _ in 0..6 {
        assert_eq!(scripts.time_until_next_timer(), Ok(Some(Duration::ZERO)));
        assert_eq!(scripts.run_next(), Ok(Some(ScriptTurn::Completed)));
    }
    assert_eq!(scripts.time_until_next_timer(), Ok(Some(4 * MS)));

    // Hidden for more than five minutes: a chained timer waits for the
    // next whole minute, an unchained one for the next whole second.
    let mut scripts = document(&mut engine);
    scripts.set_visibility(Visibility::Hidden).unwrap();
    scripts.clock().advance(Duration::from_secs(301)).unwrap();
    run(
        &mut scripts,
        r#"
        var chained = 0, plain = 0;
        function chain() { chained++; setTimeout(chain, 10); }
        setTimeout(chain, 10);
        setTimeout(() => plain++, 10);
        "#,
    );
    let mut woke_at = Vec::new();
    let mut now = Duration::from_secs(301);
    while now < Duration::from_secs(480) {
        let delay = scripts.time_until_next_timer().unwrap().unwrap();
        scripts.clock().advance(delay).unwrap();
        now += delay;
        woke_at.push(now);
        drain(&mut scripts);
    }
    // 302 s (levels 1..5 and the plain timer run once a second), then
    // chained levels above five only on whole minutes.
    assert!(woke_at.iter().all(|t| t.subsec_nanos() == 0), "{woke_at:?}");
    let after_level_five: Vec<_> = woke_at.iter().skip(5).collect();
    assert!(
        after_level_five.iter().all(|t| t.as_secs() % 60 == 0),
        "{woke_at:?}"
    );
    run(
        &mut scripts,
        "if (plain !== 1 || chained < 6) throw [plain, chained];",
    );
}

#[test]
fn an_overdrawn_cpu_budget_delays_hidden_timers_until_repaid() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    scripts.set_visibility(Visibility::Hidden).unwrap();
    assert_eq!(scripts.timer_budget_us(), 100_000);
    run(&mut scripts, "var ran = 0; setTimeout(() => ran++, 0);");
    // 300 ms of background work: 200 ms overdrawn, repaid at 1% in 20 s.
    scripts.charge_timer_work(300 * MS);
    let wait = scripts.time_until_next_timer().unwrap().unwrap();
    assert!(
        wait > Duration::from_secs(19) && wait <= Duration::from_secs(20),
        "{wait:?}"
    );
    scripts.clock().advance(SECOND).unwrap();
    assert_eq!(scripts.run_next(), Ok(None));
    scripts.clock().advance(Duration::from_secs(19)).unwrap();
    drain(&mut scripts);
    run(&mut scripts, "if (ran !== 1) throw ran;");
    // A visible document is never charged.
    scripts.set_visibility(Visibility::Visible).unwrap();
    scripts.charge_timer_work(Duration::from_secs(10));
    assert_eq!(scripts.timer_budget_us(), 100_000);
}

#[test]
fn hidden_documents_get_no_animation_frames_until_shown() {
    let mut engine = Engine::new(1);
    let mut scripts = document(&mut engine);
    run(
        &mut scripts,
        "var frames = 0; requestAnimationFrame(() => frames++);",
    );
    assert!(scripts.wants_animation_frame());
    scripts.set_visibility(Visibility::Hidden).unwrap();
    assert!(!scripts.wants_animation_frame());
    scripts.set_visibility(Visibility::Visible).unwrap();
    assert!(scripts.wants_animation_frame());
}

#[test]
fn background_alignment_cuts_wakeups_of_a_timer_heavy_page() {
    let page = r#"
        var ticks = 0;
        for (const period of [16, 50, 100, 250, 333, 500, 1000, 1500, 2000, 5000]) {
            setInterval(() => ticks++, period);
        }
    "#;
    let minute = Duration::from_secs(60);
    let mut engine = Engine::new(2);
    let mut visible = document(&mut engine);
    run(&mut visible, page);
    let visible_wakeups = wakeups_until(&mut visible, minute);
    let mut hidden = document(&mut engine);
    hidden
        .set_timer_policy(TimerPolicy {
            // Measure alignment alone (the budget is covered above).
            budget_rate: 1.0,
            ..TimerPolicy::default()
        })
        .unwrap();
    hidden.set_visibility(Visibility::Hidden).unwrap();
    run(&mut hidden, page);
    let hidden_wakeups = wakeups_until(&mut hidden, minute);
    println!(
        "one minute, ten intervals: visible {visible_wakeups} wakeups, hidden {hidden_wakeups}"
    );
    assert!(visible_wakeups > 3_000, "{visible_wakeups}");
    assert!(hidden_wakeups <= 60, "{hidden_wakeups}");
}
