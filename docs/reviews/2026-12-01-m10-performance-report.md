# M10 Beta Performance, Memory & Reliability Budget Report — 2026-12-01

This report records the measured M10 beta time, memory, GC, and throughput
budgets gated by `crates/rustic-cli/tests/beta_budgets.rs`
(`release.performance`) on the Linux x86-64 development VM.

## Scope and Honesty Note

- **Measured and gated here:** end-to-end scripted page pipeline latency and
  process `VmRSS` growth (CSS Grid + Canvas 2D + scripted DOM, Flexbox + table
  + scripted DOM at 1280×720), 24-iteration document lifecycle soak + GC heap
  plateau stability, and deterministic `rustic-js` / `rustic-wasm` throughput
  workloads.
- **Not measured in this VM (external hardware dependency):** cross-engine
  comparisons on physical reference devices (Blink/Chrome, Gecko/Firefox,
  WebKit/Safari), hardware GPU frame timing, and platform energy-counter
  measurements (`RAPL` / `powermetrics` / battery telemetry). Those require
  physical reference hardware outside this Linux VM and remain explicitly
  tracked under `compositor.parity` and `TD-259`.

## Measured M10 Beta Budgets (Unoptimized Debug Build, Linux x86-64)

Command:

```sh
cargo test --locked -p rustic-cli --test beta_budgets -- --nocapture
```

| Gate test | Workload | Measured (debug) | CI budget (debug-safe) | Status |
| --- | --- | ---: | ---: | --- |
| `m10_beta_page_pipeline_time_and_memory_budgets` | CSS Grid + Canvas 2D + scripted DOM (parse → raster, 1280×720) | 430 ms | <= 5,000 ms | PASS |
| `m10_beta_page_pipeline_time_and_memory_budgets` | Flexbox + table + scripted DOM (parse → raster, 1280×720) | 298 ms | <= 5,000 ms | PASS |
| `m10_beta_page_pipeline_time_and_memory_budgets` | Process `VmRSS` growth across both 1280×720 pipelines | 38,236 KiB (37.3 MiB) | <= 131,072 KiB (128 MiB) | PASS |
| `m10_beta_reliability_navigation_soak_and_gc_bounds` | 24× parse → script → DOM mutation → timer → GC → teardown | 626 ms total (0 errors) | zero errors/panics | PASS |
| `m10_beta_reliability_navigation_soak_and_gc_bounds` | Process `VmRSS` growth across 24-iteration soak | 11,252 KiB (11.0 MiB) | <= 131,072 KiB (128 MiB) | PASS |
| `m10_beta_reliability_navigation_soak_and_gc_bounds` | Single-agent 24-round GC plateau (400 objects/round) | 0 bytes growth (142,679 → 142,679 B, 25 GCs) | <= 65,536 B growth | PASS |
| `m10_beta_js_and_wasm_throughput_budgets` | `rustic-js` objects/arrays/strings/loops workload | 13 ms | <= 5,000 ms | PASS |
| `m10_beta_js_and_wasm_throughput_budgets` | `rustic-wasm` compile + instantiate + 20× `sum_to(10_000)` via `WebAssembly.Instance` | 83 ms | <= 5,000 ms | PASS |

Notes:

- `VmRSS` is read from `/proc/self/status` on Linux and guarded with
  `#[cfg(target_os = "linux")]` so non-Linux platforms compile and pass
  portably without false failures.
- Debug-safe wall-clock ceilings (`5,000 ms`) prevent shared-runner CI flakes
  while still catching algorithmic regressions (e.g., quadratic blowups or
  runaway loops). Release-mode cross-engine timing continues to be tracked by
  `tools/cross_engine_bench.py` and `.github/workflows/perf.yml`.
- Zero post-GC JS heap growth across 24 transient-allocation rounds confirms
  that `rustic-js`'s mark/sweep collector reclaims transient objects and strings
  to a steady plateau with no retention leak.

## Verification Commands

```sh
rustfmt --edition 2024 --check crates/rustic-cli/tests/beta_budgets.rs
cargo test --locked -p rustic-cli --test beta_budgets
cargo clippy --locked -p rustic-cli --test beta_budgets -- -D warnings
```
