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

#[test]
fn an_easylist_sized_list_fits_the_memory_build_and_latency_budgets() {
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
