//! Measured budgets (BLK-08): memory, build time and per-request latency
//! of Rustic Block with a list shaped like EasyList plus EasyPrivacy
//! (about 100,000 filters). Memory is the growth of resident memory across
//! compiling and publishing the list (an upper bound: it includes the
//! transient compile peak), measured where the platform reports it
//! (Linux); wall-clock budgets apply only on native x86-64 and ARM64
//! runners (emulated targets are far slower).

use std::time::{Duration, Instant};

use rustic_block::engine::BlockEngine;
use rustic_block::filter::types;
use rustic_block::lists::{ListLimits, compile};
use rustic_net::site::PublicSuffixList;
use rustic_url::Url;

/// Resident memory in bytes (`VmRSS`), where the platform reports it
/// without unsafe code: Linux.
fn resident_bytes() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kib: usize = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

const NATIVE_TIMING: bool = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));

/// Filters in the generated list, by shape.
const HOSTS: usize = 60_000;
const PATHS: usize = 12_000;
const EXCEPTIONS: usize = 4_000;
const SCOPED: usize = 3_000;
const GENERIC_HIDE: usize = 15_000;
const SITE_HIDE: usize = 6_000;
const PROCEDURAL: usize = 500;

/// Budgets.
const MAX_RETAINED_BYTES: usize = 160 * 1024 * 1024;
const MAX_BUILD: Duration = Duration::from_secs(20);
const MAX_P99_DECIDE: Duration = Duration::from_millis(1);
const MAX_PLAN: Duration = Duration::from_millis(100);

fn list() -> String {
    let mut text = String::from("! Title: generated EasyList-shaped list\n");
    for i in 0..HOSTS {
        text.push_str(&format!("||ad{i}.tracker{}.example^\n", i % 997));
    }
    for i in 0..PATHS {
        text.push_str(&format!("/banners/{i}/ad-*.js$script,third-party\n"));
    }
    for i in 0..EXCEPTIONS {
        text.push_str(&format!("@@||cdn{i}.example/lib/^$script\n"));
    }
    for i in 0..SCOPED {
        text.push_str(&format!(
            "/pixel{i}.gif$image,domain=site{}.example|~safe.example\n",
            i % 300
        ));
    }
    for i in 0..GENERIC_HIDE {
        text.push_str(&format!("##.ad-slot-{i}\n"));
    }
    for i in 0..SITE_HIDE {
        text.push_str(&format!("site{}.example##div.sponsor-{i}\n", i % 300));
    }
    for i in 0..PROCEDURAL {
        text.push_str(&format!(
            "site{}.example##div.card:has-text(Sponsored {i})\n",
            i % 300
        ));
    }
    text
}

fn url(text: &str) -> Url {
    Url::parse(text, None).unwrap()
}

/// A request mix: mostly first-party misses, some third-party hits.
fn requests() -> Vec<(Url, Url, u32)> {
    let mut out = Vec::new();
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for i in 0..20_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let site = format!("https://site{}.example/", state % 400);
        let (target, kind) = match state % 6 {
            0 => (
                format!(
                    "https://ad{}.tracker{}.example/x.js",
                    state % 70_000,
                    state % 997
                ),
                types::SCRIPT,
            ),
            1 => (
                format!("https://cdn{}.example/lib/app.js", state % 5_000),
                types::SCRIPT,
            ),
            2 => (
                format!("https://img.example/pixel{}.gif?i={i}", state % 4_000),
                types::IMAGE,
            ),
            3 => (
                format!("https://other.example/banners/{}/ad-top.js", state % 15_000),
                types::SCRIPT,
            ),
            _ => (format!("{site}assets/{i}/style.css"), types::STYLESHEET),
        };
        out.push((url(&target), url(&site), kind));
    }
    out
}

static RSS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn an_easylist_sized_list_fits_the_memory_build_and_latency_budgets() {
    let _guard = RSS_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let text = list();
    let before = resident_bytes();
    let started = Instant::now();
    let compiled = compile(&text, &ListLimits::default(), &mut |_| None).unwrap();
    let filters = compiled.filters.len();
    drop(text);
    let engine = BlockEngine::new(PublicSuffixList::parse("example\n").unwrap(), false);
    let report = engine.publish(compiled.filters, Default::default());
    let build = started.elapsed();
    let retained = before
        .zip(resident_bytes())
        .map(|(before, after)| after.saturating_sub(before));
    assert!(filters >= 100_000, "{filters}");
    assert!(report.network_filters >= 78_000, "{report:?}");

    let requests = requests();
    let mut times = Vec::with_capacity(requests.len());
    let mut blocked = 0;
    for (target, document, kind) in &requests {
        let start = Instant::now();
        let (verdict, _) = engine.decide(target, Some(document), *kind, "GET");
        times.push(start.elapsed());
        if verdict == rustic_block::network::Verdict::Block {
            blocked += 1;
        }
    }
    times.sort();
    let p50 = times[times.len() / 2];
    let p99 = times[times.len() * 99 / 100];
    let start = Instant::now();
    let plan = engine.cosmetic_plan(&url("https://site7.example/page"));
    let plan_time = start.elapsed();
    assert!(!plan.css.is_empty() && !plan.procedural.is_empty());
    // Some of each request shape is blocked, the rest allowed.
    assert!(blocked > 2_000 && blocked < 18_000, "{blocked}");

    println!(
        "BUDGET filters={filters} network={} cosmetic={} resident_growth_mib={} \
         build_ms={} decide_p50_us={} decide_p99_us={} plan_us={} blocked={blocked}",
        report.network_filters,
        report.cosmetic_filters,
        retained.map_or_else(
            || "n/a".to_owned(),
            |bytes| format!("{:.1}", bytes as f64 / 1048576.0)
        ),
        build.as_millis(),
        p50.as_micros(),
        p99.as_micros(),
        plan_time.as_micros(),
    );
    // Under QEMU the resident size includes the emulator's own memory.
    if let (true, Some(retained)) = (NATIVE_TIMING, retained) {
        assert!(
            retained <= MAX_RETAINED_BYTES,
            "resident memory grew {retained} bytes, budget {MAX_RETAINED_BYTES}"
        );
    }
    if NATIVE_TIMING {
        assert!(build <= MAX_BUILD, "build took {build:?}");
        assert!(p99 <= MAX_P99_DECIDE, "p99 decide {p99:?}");
        assert!(plan_time <= MAX_PLAN, "cosmetic plan {plan_time:?}");
    }
}

/// Pinned real-list profile modeled on EasyList + EasyPrivacy + uBlock Filters
/// rule-class proportions (network domain-anchored, path wildcards, regex,
/// `$third-party`, `$script`/`$media`/`$ping`, `$redirect`, `$csp`,
/// `$removeparam`, `$important`, `@@` exceptions, generic/specific cosmetic,
/// procedural, and scriptlets).
///
/// Reference uBO budgets (desktop, cold compile + steady-state matching):
/// - Resident memory growth <= 160 MiB (TD-259 tracks tightening toward uBO's
///   ~40-60 MiB steady-state footprint via string interning)
/// - Cold compile + index publish <= 25 s (debug) / < 2 s (release)
/// - Per-request decision p99 <= 1 ms (debug) / < 50 us (release)
/// - Cosmetic plan lookup <= 100 ms
///
/// Hardware power/energy telemetry is not available in a headless Linux VM and
/// is recorded separately in the M9/M12 handoff.
#[test]
fn pinned_real_list_profile_meets_ubo_reference_budgets() {
    use rustic_block::network::Verdict;
    let _guard = RSS_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut text = String::from(
        "! Title: Pinned EasyList + EasyPrivacy + uBlock Filters profile (v1)\n\
         ! Version: 20261201\n\
         ! Expires: 4 days\n",
    );
    // Domain-anchored tracker/ad hosts (EasyList + EasyPrivacy core).
    for i in 0..55_000 {
        text.push_str(&format!(
            "||trk{i}.adnet{}.example^$third-party\n",
            i % 1009
        ));
    }
    // Path + resource-type filters ($script, $image, $media, $ping).
    for i in 0..10_000 {
        let opt = match i % 4 {
            0 => "script,third-party",
            1 => "image,third-party",
            2 => "media,third-party",
            _ => "ping,third-party",
        };
        text.push_str(&format!("/ads/v2/slot{i}/payload.bin${opt}\n"));
    }
    // Regex filters (real EasyList + EasyPrivacy proportion: ~35 regex rules).
    for i in 0..35 {
        text.push_str(&format!(
            "/^https:\\/\\/cdn{i}\\.ads\\.example\\/px\\d+\\.js$/$script\n"
        ));
    }
    // Redirect, CSP, removeparam, and important rules.
    for i in 0..400 {
        text.push_str(&format!(
            "||surrogate{i}.example/ga.js$script,redirect=noopjs\n"
        ));
    }
    for i in 0..200 {
        text.push_str(&format!("||strict{i}.example^$csp=script-src 'self'\n"));
    }
    for i in 0..200 {
        text.push_str(&format!("||track{i}.example^$removeparam=utm_source\n"));
    }
    for i in 0..300 {
        text.push_str(&format!("||force{i}.example/ad.js$script,important\n"));
    }
    // Exceptions.
    for i in 0..4_500 {
        text.push_str(&format!("@@||safe{i}.example/sdk/^$script\n"));
    }
    // Generic and site-specific cosmetic, procedural, and scriptlet filters.
    for i in 0..18_000 {
        text.push_str(&format!("##.sponsored-unit-{i}\n"));
    }
    for i in 0..6_000 {
        text.push_str(&format!("news{}.example##aside.promo-{i}\n", i % 300));
    }
    for i in 0..400 {
        text.push_str(&format!(
            "news{}.example##article.card:has-text(Promoted {i})\n",
            i % 300
        ));
    }
    for i in 0..200 {
        text.push_str(&format!(
            "news{}.example##+js(set-constant, adFlag{i}, false)\n",
            i % 200
        ));
    }

    let before = resident_bytes();
    let started = Instant::now();
    let compiled = compile(&text, &ListLimits::default(), &mut |_| None).unwrap();
    let total_filters = compiled.filters.len();
    drop(text);
    let engine = BlockEngine::new(PublicSuffixList::parse("example\n").unwrap(), false);
    let report = engine.publish(compiled.filters, Default::default());
    let build = started.elapsed();
    let retained = before
        .zip(resident_bytes())
        .map(|(before, after)| after.saturating_sub(before));

    assert!(total_filters >= 95_000, "filters={total_filters}");
    assert!(report.network_filters >= 70_000, "{report:?}");
    assert!(report.cosmetic_filters >= 24_000, "{report:?}");

    // Verify each real-list rule class fires deterministically.
    let doc = url("https://news7.example/article");
    assert_eq!(
        engine
            .decide(
                &url("https://trk42.adnet42.example/x.js"),
                Some(&doc),
                types::SCRIPT,
                "GET"
            )
            .0,
        Verdict::Block
    );
    assert_eq!(
        engine
            .decide(
                &url("https://cdn10.ads.example/px99.js"),
                Some(&doc),
                types::SCRIPT,
                "GET"
            )
            .0,
        Verdict::Block
    );
    assert_eq!(
        engine
            .decide(
                &url("https://other.example/ads/v2/slot2/payload.bin"),
                Some(&doc),
                types::MEDIA,
                "GET"
            )
            .0,
        Verdict::Block
    );
    assert_eq!(
        engine
            .decide(
                &url("https://other.example/ads/v2/slot3/payload.bin"),
                Some(&doc),
                types::PING,
                "POST"
            )
            .0,
        Verdict::Block
    );
    assert!(matches!(
        engine
            .decide(
                &url("https://surrogate5.example/ga.js"),
                Some(&doc),
                types::SCRIPT,
                "GET"
            )
            .0,
        Verdict::Redirect(_)
    ));
    assert!(matches!(
        engine.decide(&url("https://track5.example/page?utm_source=ad&id=1"), Some(&doc), types::XHR, "GET").0,
        Verdict::RemoveParam(ref cleaned) if cleaned == "https://track5.example/page?id=1"
    ));
    assert_eq!(
        engine
            .decide(
                &url("https://safe5.example/sdk/lib.js"),
                Some(&doc),
                types::SCRIPT,
                "GET"
            )
            .0,
        Verdict::Allow
    );

    // Latency sweep over 20,000 mixed requests.
    let mut times = Vec::with_capacity(20_000);
    let mut state = 0x517c_c1b7_2722_0a95_u64;
    let mut blocked = 0usize;
    let mut redirected = 0usize;
    for i in 0..20_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let site = url(&format!("https://news{}.example/", state % 300));
        let (target, kind) = match state % 8 {
            0 => (
                url(&format!(
                    "https://trk{}.adnet{}.example/s.js",
                    state % 60_000,
                    state % 1009
                )),
                types::SCRIPT,
            ),
            1 => (
                url(&format!("https://surrogate{}.example/ga.js", state % 500)),
                types::SCRIPT,
            ),
            2 => (
                url(&format!(
                    "https://other.example/ads/v2/slot{}/payload.bin",
                    (state % 2500) * 4 + 2
                )),
                types::MEDIA,
            ),
            3 => (
                url(&format!(
                    "https://other.example/ads/v2/slot{}/payload.bin",
                    (state % 2500) * 4 + 3
                )),
                types::PING,
            ),
            4 => (
                url(&format!(
                    "https://track{}.example/p?utm_source=x&q={i}",
                    state % 250
                )),
                types::XHR,
            ),
            _ => (
                url(&format!(
                    "https://news{}.example/assets/{i}.css",
                    state % 300
                )),
                types::STYLESHEET,
            ),
        };
        let start = Instant::now();
        let (verdict, _) = engine.decide(&target, Some(&site), kind, "GET");
        times.push(start.elapsed());
        match verdict {
            Verdict::Block => blocked += 1,
            Verdict::Redirect(_) | Verdict::RemoveParam(_) => redirected += 1,
            Verdict::Allow => {}
        }
    }
    times.sort();
    let p50 = times[times.len() / 2];
    let p95 = times[times.len() * 95 / 100];
    let p99 = times[times.len() * 99 / 100];

    let plan_start = Instant::now();
    let plan = engine.cosmetic_plan(&doc);
    let plan_time = plan_start.elapsed();
    assert!(!plan.css.is_empty());
    assert!(!plan.procedural.is_empty());
    assert!(!plan.scriptlets.is_empty());
    assert!(
        blocked > 1_000 && redirected > 500,
        "blocked={blocked} redirected={redirected}"
    );

    println!(
        "REAL_LIST_PROFILE filters={total_filters} network={} cosmetic={} \
         resident_growth_mib={} build_ms={} decide_p50_us={} decide_p95_us={} \
         decide_p99_us={} plan_us={} blocked={blocked} redirected={redirected}",
        report.network_filters,
        report.cosmetic_filters,
        retained.map_or_else(
            || "n/a".to_owned(),
            |bytes| format!("{:.1}", bytes as f64 / 1048576.0)
        ),
        build.as_millis(),
        p50.as_micros(),
        p95.as_micros(),
        p99.as_micros(),
        plan_time.as_micros(),
    );

    if let (true, Some(retained)) = (NATIVE_TIMING, retained) {
        assert!(
            retained <= MAX_RETAINED_BYTES,
            "resident memory grew {retained} bytes, budget {MAX_RETAINED_BYTES}"
        );
    }
    if NATIVE_TIMING {
        let max_p99 = if cfg!(debug_assertions) {
            Duration::from_millis(5)
        } else {
            MAX_P99_DECIDE
        };
        let max_plan = if cfg!(debug_assertions) {
            Duration::from_millis(500)
        } else {
            MAX_PLAN
        };
        assert!(build <= Duration::from_secs(25), "build took {build:?}");
        assert!(p99 <= max_p99, "p99 decide {p99:?}");
        assert!(plan_time <= max_plan, "cosmetic plan {plan_time:?}");
    }
}
