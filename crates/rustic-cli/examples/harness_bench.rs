//! The browser harness budgets of HARNESS.md section 12 (HAR-13), measured:
//!
//! ```text
//! cargo run --release -p rustic-cli --example harness_bench -- [--runs N] [--json FILE] [--check]
//! ```
//!
//! * `address`: classifying 2 KiB of address-field input (budget 50 us).
//! * `suggest`: suggestions over 10,000 history entries (budget 2 ms).
//! * `strip`: drawing the strip after a change at 2x, 1280 px (budget 4 ms).
//! * `start`: loading settings, history and session and drawing the first
//!   strip, without a window (budget 150 ms).
//! * `memory`: resident growth for 100 tabs' sessions and 10,000 history
//!   entries (budget 8 MiB; Linux only, `not measured` elsewhere).
//!
//! Medians of `--runs` runs (default 21). `--check` exits 1 when a budget is
//! missed. Times come from this machine's monotonic clock and describe it
//! only; the reference-device numbers come from the Performance workflow.

use std::time::Instant;

use rustic_cli::chrome::{self, AddressView, Strip, TabView};
use rustic_harness::history::History;
use rustic_harness::omnibox::{engine, interpret};
use rustic_harness::session::{SavedSession, SavedTab};

const DAY: u64 = 86_400;
const NOW: u64 = 20_000 * DAY;

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn time(runs: usize, mut f: impl FnMut()) -> f64 {
    median(
        (0..runs)
            .map(|_| {
                let start = Instant::now();
                f();
                start.elapsed().as_secs_f64() * 1e3
            })
            .collect(),
    )
}

fn history() -> History {
    let mut h = History::new();
    for i in 0..10_000u64 {
        h.record(
            &format!("https://site{}.example/page/{i}", i % 997),
            &format!("Page {i} of site {}", i % 997),
            i % 7 == 0,
            NOW - (i % 400) * DAY,
        );
    }
    h
}

fn session(tabs: usize) -> SavedSession {
    SavedSession {
        collapsed: false,
        tabs: (0..tabs)
            .map(|i| SavedTab {
                workspace: 0,
                selected: false,
                entries: (0..10)
                    .map(|e| (format!("https://tab{i}.example/entry/{e}"), (0.0, 120.0)))
                    .collect(),
                index: 9,
                pinned: i < 3,
                group: None,
            })
            .collect(),
        active: 0,
    }
}

fn strip_html(titles: &[TabView], width: u32) -> String {
    let url =
        rustic_url::Url::parse("https://docs.rustic.example/harness/budgets", None).expect("a URL");
    let view = Strip {
        tabs: titles,
        active: 1,
        back: true,
        forward: false,
        loading: true,
        address: AddressView::Committed(chrome::address(&url)),
        zoom: 1.0,
        find: None,
        prompt: None,
        download: None,
        profile: "Default",
        rtl: false,
        theme: chrome::theme(),
        site: None,
        suggestions: Vec::new(),
        selected: None,
        bookmarked: true,
        bar: None,
        downloads: None,
        private: false,
        shields_count: Some(12),
        shields: None,
        has_extensions: false,
        extensions: None,
        fullscreen: None,
        language: rustic_harness::i18n::Language::English,
    };
    chrome::document(&view, width)
}

/// Resident set size in bytes (Linux).
fn resident() -> Option<f64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: f64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096.0)
}

/// `--memory-child`: build the 100-tab session and 10,000-entry history
/// first thing in a fresh process and print the resident growth in MiB.
fn memory_child() {
    let Some(before) = resident() else {
        println!("none");
        return;
    };
    let kept = (session(100), history());
    let after = resident().unwrap_or(before);
    std::hint::black_box(&kept);
    println!("{}", (after - before).max(0.0) / (1024.0 * 1024.0));
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--memory-child") {
        memory_child();
        return;
    }
    let mut runs = 21usize;
    let mut json = None;
    let mut check = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--runs" => {
                runs = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(runs)
                    .max(1)
            }
            "--json" => json = args.next(),
            "--check" => check = true,
            _ => {
                eprintln!("usage: harness_bench [--runs N] [--json FILE] [--check]");
                std::process::exit(2);
            }
        }
    }
    let search = engine("duckduckgo");
    let typed: String = "rust harness budgets "
        .repeat(100)
        .chars()
        .take(2048)
        .collect();
    let address = time(runs, || {
        std::hint::black_box(interpret(std::hint::black_box(&typed), search));
    });
    let h = history();
    let suggest = time(runs, || {
        for input in ["site4", "page 12", "example", "s"] {
            std::hint::black_box(h.complete(input, NOW, 6));
        }
    }) / 4.0;
    let tabs: Vec<TabView> = (0..8)
        .map(|i| TabView {
            title: format!("Tab {i}"),
            loading: i == 1,
            pinned: i == 0,
            group: None,
        })
        .collect();
    // A redraw after a state change: the loading tab finished, so its dot
    // and the progress line go (the window repaints the damaged tiles).
    let done: Vec<TabView> = tabs
        .iter()
        .map(|t| TabView {
            loading: false,
            ..t.clone()
        })
        .collect();
    let mut cache = chrome::StripCache::default();
    let mut flip = false;
    let strip = time(runs, || {
        flip = !flip;
        let html = strip_html(if flip { &tabs } else { &done }, 1280);
        std::hint::black_box(cache.paint(html, 2560, chrome::BASE, 2.0).expect("paints"));
    });
    let session_text = session(20).to_text();
    let history_text = h.to_text();
    let start = time(runs.min(7), || {
        let saved = SavedSession::from_text(&session_text);
        let (loaded, _) = History::from_text(&history_text);
        let titles: Vec<TabView> = saved
            .tabs
            .iter()
            .map(|t| TabView {
                title: t.entries[t.index].0.clone(),
                loading: false,
                pinned: t.pinned,
                group: None,
            })
            .collect();
        std::hint::black_box(loaded.len());
        std::hint::black_box(
            chrome::paint_trusted(strip_html(&titles, 1280), 1280, chrome::BASE, 1.0)
                .expect("paints"),
        );
    });
    let memory = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            std::process::Command::new(exe)
                .arg("--memory-child")
                .output()
                .ok()
        })
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<f64>()
                .ok()
        });
    let rows = [
        ("address", address * 1e3, 50.0, "us"),
        ("suggest", suggest, 2.0, "ms"),
        ("strip", strip, 4.0, "ms"),
        ("start", start, 150.0, "ms"),
    ];
    let mut missed = Vec::new();
    let mut entries = Vec::new();
    for (name, value, budget, unit) in rows {
        let met = value <= budget;
        println!(
            "{name}: median {value:.3} {unit} (budget {budget} {unit}) {}",
            if met { "met" } else { "MISSED" }
        );
        if !met {
            missed.push(name);
        }
        entries.push(format!(
            "\"{name}\": {{\"median\": {value:.4}, \"budget\": {budget}, \"unit\": \"{unit}\"}}"
        ));
    }
    match memory {
        Some(mib) => {
            let met = mib <= 8.0;
            println!(
                "memory: {mib:.2} MiB (budget 8 MiB) {}",
                if met { "met" } else { "MISSED" }
            );
            if !met {
                missed.push("memory");
            }
            entries.push(format!(
                "\"memory\": {{\"median\": {mib:.4}, \"budget\": 8, \"unit\": \"MiB\"}}"
            ));
        }
        None => println!("memory: not measured on this platform"),
    }
    if let Some(path) = json {
        let body = format!("{{{}}}\n", entries.join(", "));
        if let Err(error) = std::fs::write(&path, body) {
            eprintln!("harness_bench: {path}: {error}");
            std::process::exit(2);
        }
    }
    if check && !missed.is_empty() {
        eprintln!("harness_bench: missed {}", missed.join(", "));
        std::process::exit(1);
    }
}
