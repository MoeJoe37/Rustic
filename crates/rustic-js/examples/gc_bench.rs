//! Collector pause and heap evidence (PERF-05, catalog `perf.gc`): run the
//! allocation-heavy workloads in `benchmarks/gc/*.js` and print, per
//! workload, wall time, the number of collector pauses and their p50, p95
//! and maximum, the total pause, peak heap and the result.
//!
//! ```text
//! cargo run --release -p rustic-js --example gc_bench -- \
//!     [--size N] [--runs K] [--mode reference|generational] [name ...]
//! ```
//!
//! `--mode reference` runs the stop-the-world reference collector only;
//! `generational` (the default) runs minor collections and incremental
//! major cycles. Pause quantiles pool every pause of every run. Times
//! come from the host's monotonic clock, so they describe this machine
//! only.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use rustic_js::runtime::{Agent, GcMode, GcPause, GcPauseKind};

fn nanos() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    u64::try_from(START.get_or_init(Instant::now).elapsed().as_nanos()).unwrap_or(u64::MAX)
}

struct Sample {
    nanos: u64,
    peak: usize,
    pauses: Vec<GcPause>,
    result: String,
}

fn run_once(source: &str, size: u64, mode: GcMode) -> Result<Sample, String> {
    let mut agent = Agent::new().map_err(|_| "out of memory".to_owned())?;
    agent.heap.set_gc_mode(mode);
    agent.evaluate(source).map_err(|e| e.to_string())?;
    agent.heap.set_gc_clock(Some(nanos));
    let start = nanos();
    let value = agent
        .evaluate(&format!("run({size})"))
        .map_err(|e| e.to_string())?;
    let elapsed = nanos().saturating_sub(start);
    Ok(Sample {
        nanos: elapsed,
        peak: agent.heap.peak_bytes(),
        pauses: agent.heap.gc_pauses().to_vec(),
        result: agent.display(value),
    })
}

/// The value at quantile `q` of sorted `values` (nearest rank).
fn quantile(values: &[u64], q: f64) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let rank = (q * values.len() as f64).ceil() as usize;
    values[rank.clamp(1, values.len()) - 1]
}

fn millis(nanos: u64) -> f64 {
    nanos as f64 / 1e6
}

fn main() {
    let mut size = 200_000_u64;
    let mut runs = 5_usize;
    let mut mode = GcMode::Generational;
    let mut names = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--size" => size = args.next().and_then(|v| v.parse().ok()).unwrap_or(size),
            "--runs" => runs = args.next().and_then(|v| v.parse().ok()).unwrap_or(runs),
            "--mode" => {
                mode = match args.next().as_deref() {
                    Some("reference") => GcMode::Reference,
                    _ => GcMode::Generational,
                }
            }
            _ => names.push(arg),
        }
    }
    let runs = runs.max(1);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks/gc");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("the GC workloads are in the crate")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "js"))
        .collect();
    files.sort();
    println!("size {size}, {runs} runs each, mode {mode:?}");
    println!(
        "{:<16} {:>9} {:>6} {:>8} {:>8} {:>8} {:>9} {:>9} {:>9}  result",
        "workload",
        "median ms",
        "pauses",
        "p50 ms",
        "p95 ms",
        "max ms",
        "total ms",
        "peak KiB",
        "minor/sl"
    );
    let mut failed = false;
    for path in files {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        if !names.is_empty() && !names.iter().any(|n| *n == name) {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("a readable workload");
        let mut samples = Vec::with_capacity(runs);
        for _ in 0..runs {
            match run_once(&source, size, mode) {
                Ok(sample) => samples.push(sample),
                Err(e) => {
                    println!("{name:<16} not runnable: {e}");
                    failed = true;
                    break;
                }
            }
        }
        if samples.len() != runs {
            continue;
        }
        let mut times: Vec<u64> = samples.iter().map(|s| s.nanos).collect();
        times.sort_unstable();
        let mut pauses: Vec<u64> = samples
            .iter()
            .flat_map(|s| s.pauses.iter().map(|p| p.nanos))
            .collect();
        pauses.sort_unstable();
        let per_run = pauses.len() / runs;
        let total: u64 = pauses.iter().sum::<u64>() / runs as u64;
        let small = samples[0]
            .pauses
            .iter()
            .filter(|p| matches!(p.kind, GcPauseKind::Minor | GcPauseKind::Slice))
            .count();
        let last = &samples[samples.len() - 1];
        println!(
            "{:<16} {:>9.2} {:>6} {:>8.3} {:>8.3} {:>8.3} {:>9.2} {:>9} {:>9}  {}",
            name,
            millis(quantile(&times, 0.5)),
            per_run,
            millis(quantile(&pauses, 0.5)),
            millis(quantile(&pauses, 0.95)),
            millis(pauses.last().copied().unwrap_or(0)),
            millis(total),
            last.peak / 1024,
            small,
            last.result
        );
    }
    if failed {
        std::process::exit(1);
    }
}
