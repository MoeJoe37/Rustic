//! M10 Beta Performance & Reliability Budget Gate (`release.performance`).
//!
//! Deterministic integration tests asserting time, memory, GC, and throughput
//! budgets for the M10 beta across the rendering pipeline, repeated scripted
//! document lifecycles, and JS/Wasm workloads.
//!
//! Hardware GPU frame timing and platform energy-counter measurements require
//! physical reference hardware outside this Linux VM and remain tracked under
//! `compositor.parity` / `TD-259`.

use std::time::{Duration, Instant};

use rustic_base::{CancellationToken, ManualClock};
use rustic_css::CssParser;
use rustic_engine::{Engine, TaskLimits};
use rustic_html::ParserLimits;
use rustic_js::runtime::{Agent, Roots, Value};
use rustic_layout::{BlockLayout, BoxTree, CssSize, DeviceScale, LayoutLimits};
use rustic_paint::{DisplayList, PaintLimits};
use rustic_raster::{RasterLimits, rasterize};
use rustic_style::{ComputeContext, MatchContext, document_cascade, style_tree};

/// Maximum wall-clock time allowed for a single full scripted page pipeline
/// (parse -> script -> style -> layout -> paint -> raster at 1280x720) in debug
/// or release builds.
const PAGE_PIPELINE_BUDGET_MS: u128 = 5_000;

/// Maximum resident-set growth (KiB) allowed across a pipeline or soak test.
const MAX_RSS_GROWTH_KIB: u64 = 128 * 1024;

/// Number of document parse -> script -> DOM mutation -> timer -> teardown
/// iterations in the reliability soak test.
const SOAK_ITERATIONS: usize = 24;

/// Maximum post-GC JS heap growth (bytes) permitted between the first and last
/// rounds of a transient-allocation GC soak.
const MAX_POST_GC_HEAP_GROWTH_BYTES: usize = 64 * 1024;

/// Maximum wall-clock time (ms) allowed for the JS throughput workload.
const JS_THROUGHPUT_BUDGET_MS: u128 = 5_000;

/// Maximum wall-clock time (ms) allowed for the WebAssembly throughput workload.
const WASM_THROUGHPUT_BUDGET_MS: u128 = 5_000;

/// Read current process resident set size (`VmRSS`) in KiB on Linux.
/// Returns `None` on non-Linux hosts so cross-platform tests stay portable.
fn current_rss_kib() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
                return Some(kib);
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Run a full scripted document through HTML parse, inline script execution,
/// CSS cascade, layout, display-list paint, and 1280x720 software rasterization.
fn run_scripted_page_pipeline(html: &str) -> (u128, usize, usize, u64) {
    let fonts = rustic_text::bundled::test_database();
    let cancel = CancellationToken::default();
    let start = Instant::now();

    let mut engine = Engine::new(4);
    let clock = ManualClock::default();
    let mut load = engine
        .begin_inline_scripted_document_with_clock(
            ParserLimits::default(),
            TaskLimits::default(),
            clock,
        )
        .expect("begin inline scripted document");
    load.feed(html.as_bytes()).expect("feed html");
    let mut scripted = load.finish().expect("finish scripted document");

    while let Some(_turn) = scripted.run_next().expect("run script turn") {}
    assert_eq!(
        scripted.take_inline_script_error_count(),
        0,
        "inline script must not error"
    );

    let engine_doc = scripted.into_document();
    let doc = engine_doc.parsed().document();

    let css_parser = CssParser::default();
    let (cascade, _) = document_cascade(doc, &css_parser).expect("document cascade");
    let styles = style_tree(
        doc,
        doc.root(),
        &cascade,
        &css_parser,
        &MatchContext::html(),
        &ComputeContext::default(),
    )
    .expect("style tree");

    let box_tree = BoxTree::build(doc, doc.root(), &styles, LayoutLimits::default(), &cancel)
        .expect("box tree");
    let viewport = CssSize::new(1280.0, 720.0).expect("viewport size");
    let layout = BlockLayout::compute_with_fonts(
        &box_tree,
        viewport,
        LayoutLimits::default(),
        &fonts,
        &cancel,
    )
    .expect("block layout");

    let display_list = DisplayList::build_with_fonts(
        doc,
        &box_tree,
        &layout,
        viewport,
        Some(&fonts),
        PaintLimits::default(),
        &cancel,
    )
    .expect("display list");

    let surface = rasterize(
        &display_list,
        DeviceScale::new(1.0).expect("scale"),
        RasterLimits::default(),
        &cancel,
    )
    .expect("rasterize");

    let pixel_sum = surface
        .premultiplied()
        .iter()
        .fold(0_u64, |acc, byte| acc.wrapping_add(u64::from(*byte)));

    let elapsed_ms = start.elapsed().as_millis();
    (
        elapsed_ms,
        box_tree.boxes().len(),
        display_list.items().len(),
        pixel_sum,
    )
}

#[test]
fn m10_beta_page_pipeline_time_and_memory_budgets() {
    let grid_canvas_page = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<style>
  body { margin: 0; font: 16px 'Rustic Test'; background: #ffffff; color: #0f172a; }
  .dash { display: grid; grid-template-columns: 200px 1fr 1fr; gap: 12px; padding: 16px; }
  .panel { background: #f1f5f9; border: 1px solid #cbd5e1; padding: 12px; }
  .row { display: flex; justify-content: space-between; margin: 4px 0; }
</style>
</head>
<body>
  <div class="dash">
    <aside class="panel"><h2>Metrics</h2><div id="summary">pending</div></aside>
    <section class="panel" id="feed"></section>
    <section class="panel"><canvas id="c" width="160" height="80"></canvas></section>
  </div>
  <script>
    var feed = document.getElementById('feed');
    for (var i = 0; i < 24; i++) {
      var row = document.createElement('div');
      row.setAttribute('class', 'row');
      row.textContent = 'Item ' + i + ' value ' + (i * 7);
      feed.appendChild(row);
    }
    var c = document.getElementById('c');
    var ctx = c.getContext('2d');
    ctx.fillStyle = '#2563eb';
    ctx.fillRect(8, 8, 120, 48);
    var p = ctx.getImageData(16, 16, 1, 1).data;
    document.getElementById('summary').textContent = 'rgba=' + p[0] + ',' + p[1] + ',' + p[2] + ',' + p[3];
  </script>
</body>
</html>"#;

    let flex_table_page = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<style>
  body { margin: 8px; font: 15px 'Rustic Test'; }
  header { display: flex; justify-content: space-between; background: #1e293b; color: #fff; padding: 10px 16px; }
  main { display: flex; gap: 16px; margin-top: 12px; }
  article { flex: 1 1 500px; }
  aside { flex: 0 0 220px; background: #f8fafc; padding: 10px; }
  table { width: 100%; border-collapse: collapse; margin-top: 8px; }
  th, td { border: 1px solid #94a3b8; padding: 4px 8px; }
</style>
</head>
<body>
  <header><strong>Reader</strong><nav>Overview | Data | Notes</nav></header>
  <main>
    <article>
      <h1>Structured Report</h1>
      <p>Representative editorial text wrapping across multiple lines with a dynamically populated summary table.</p>
      <table><thead><tr><th>Key</th><th>Score</th></tr></thead><tbody id="rows"></tbody></table>
    </article>
    <aside><p>Sidebar context for flexbox column sizing.</p></aside>
  </main>
  <script>
    var tbody = document.getElementById('rows');
    var html = '';
    for (var i = 0; i < 20; i++) {
      html += '<tr><td>Metric ' + i + '</td><td>' + (100 + i * 3) + '</td></tr>';
    }
    tbody.innerHTML = html;
  </script>
</body>
</html>"#;

    let rss_before = current_rss_kib();

    let (grid_ms, grid_boxes, grid_items, grid_pixels) =
        run_scripted_page_pipeline(grid_canvas_page);
    let (flex_ms, flex_boxes, flex_items, flex_pixels) =
        run_scripted_page_pipeline(flex_table_page);

    let rss_after = current_rss_kib();

    assert!(
        grid_boxes > 20,
        "grid page should lay out boxes: {grid_boxes}"
    );
    assert!(
        grid_items > 10,
        "grid page should emit display items: {grid_items}"
    );
    assert!(grid_pixels > 0, "grid page raster surface must be non-zero");
    assert!(
        grid_ms <= PAGE_PIPELINE_BUDGET_MS,
        "grid+canvas pipeline took {grid_ms} ms > budget {PAGE_PIPELINE_BUDGET_MS} ms"
    );

    assert!(
        flex_boxes > 20,
        "flex page should lay out boxes: {flex_boxes}"
    );
    assert!(
        flex_items > 10,
        "flex page should emit display items: {flex_items}"
    );
    assert!(flex_pixels > 0, "flex page raster surface must be non-zero");
    assert!(
        flex_ms <= PAGE_PIPELINE_BUDGET_MS,
        "flex+table pipeline took {flex_ms} ms > budget {PAGE_PIPELINE_BUDGET_MS} ms"
    );

    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let growth = after.saturating_sub(before);
        assert!(
            growth <= MAX_RSS_GROWTH_KIB,
            "RSS grew by {growth} KiB > budget {MAX_RSS_GROWTH_KIB} KiB"
        );
        eprintln!(
            "m10_beta_page_pipeline: grid_ms={grid_ms} flex_ms={flex_ms} rss_before_kib={before} rss_after_kib={after} rss_growth_kib={growth}"
        );
    } else {
        eprintln!("m10_beta_page_pipeline: grid_ms={grid_ms} flex_ms={flex_ms} rss=unavailable");
    }
}

#[test]
fn m10_beta_reliability_navigation_soak_and_gc_bounds() {
    let soak_html = r#"<!doctype html>
<html><body>
<div id="host"></div>
<script>
  var host = document.getElementById('host');
  var scratch = [];
  for (var i = 0; i < 40; i++) {
    var node = document.createElement('span');
    node.setAttribute('data-idx', String(i));
    node.textContent = 'entry-' + i;
    host.appendChild(node);
    scratch.push({ idx: i, tag: 'payload-' + i });
  }
  scratch.length = 0;
  var cancelled = setTimeout(function () {
    host.setAttribute('data-bad', '1');
  }, 50);
  clearTimeout(cancelled);
  setTimeout(function () {
    host.setAttribute('data-done', '1');
  }, 10);
</script>
</body></html>"#;

    let rss_before = current_rss_kib();
    let soak_start = Instant::now();

    for iter in 0..SOAK_ITERATIONS {
        let mut engine = Engine::new(4);
        let clock = ManualClock::default();
        let mut load = engine
            .begin_inline_scripted_document_with_clock(
                ParserLimits::default(),
                TaskLimits::default(),
                clock,
            )
            .expect("begin soak document");
        load.feed(soak_html.as_bytes()).expect("feed soak html");
        let mut scripted = load.finish().expect("finish soak document");

        // Advance virtual clock past the 10ms timer and drain all tasks.
        scripted
            .clock()
            .advance(Duration::from_millis(20))
            .expect("advance virtual clock");
        while let Some(_turn) = scripted.run_next().expect("run soak turn") {}

        assert_eq!(
            scripted.take_inline_script_error_count(),
            0,
            "soak iteration {iter} had inline script errors"
        );
        assert_eq!(
            scripted.take_listener_error_count(),
            0,
            "soak iteration {iter} had listener errors"
        );

        // Explicit GC cycle before teardown.
        let agent = scripted.devtools_agent().expect("devtools agent");
        let _stats = agent.collect_garbage(Roots {
            values: &[],
            envs: &[],
            codes: &[],
        });
        drop(scripted);
    }

    let soak_ms = soak_start.elapsed().as_millis();
    let rss_after = current_rss_kib();
    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let growth = after.saturating_sub(before);
        assert!(
            growth <= MAX_RSS_GROWTH_KIB,
            "soak RSS grew by {growth} KiB > budget {MAX_RSS_GROWTH_KIB} KiB"
        );
        eprintln!(
            "m10_beta_soak: iterations={SOAK_ITERATIONS} elapsed_ms={soak_ms} rss_growth_kib={growth}"
        );
    }

    // Single-agent GC stability check: 24 rounds of transient object/string churn
    // followed by explicit collection must reach a steady post-GC heap plateau.
    let mut agent = Agent::new().expect("new js agent");
    let mut first_post_gc_bytes = 0_usize;
    let mut last_post_gc_bytes = 0_usize;

    for round in 0..SOAK_ITERATIONS {
        let result = agent
            .evaluate(
                "(function () { \
                    var total = 0; \
                    for (var i = 0; i < 400; i++) { \
                        var obj = { a: i, b: i + 1, label: 'k' + i }; \
                        total += obj.a + obj.b; \
                    } \
                    return total; \
                 })();",
            )
            .expect("gc churn script");
        assert_eq!(result, Value::number(160_000.0));
        let _stats = agent.collect_garbage(Roots {
            values: &[],
            envs: &[],
            codes: &[],
        });
        let used = agent.heap.bytes_used();
        if round == 0 {
            first_post_gc_bytes = used;
        }
        last_post_gc_bytes = used;
    }

    assert!(
        agent.heap.collections() >= SOAK_ITERATIONS as u64,
        "expected at least {SOAK_ITERATIONS} GC cycles, got {}",
        agent.heap.collections()
    );
    let heap_growth = last_post_gc_bytes.saturating_sub(first_post_gc_bytes);
    assert!(
        heap_growth <= MAX_POST_GC_HEAP_GROWTH_BYTES,
        "post-GC JS heap grew by {heap_growth} bytes (first={first_post_gc_bytes}, last={last_post_gc_bytes}) > budget {MAX_POST_GC_HEAP_GROWTH_BYTES}"
    );
    eprintln!(
        "m10_beta_gc_plateau: first_bytes={first_post_gc_bytes} last_bytes={last_post_gc_bytes} growth_bytes={heap_growth} collections={}",
        agent.heap.collections()
    );
}

#[test]
fn m10_beta_js_and_wasm_throughput_budgets() {
    // 1. Representative rustic-js throughput workload (objects, arrays, strings, loops).
    let js_start = Instant::now();
    let mut agent = Agent::new().expect("new js agent");
    let js_val = agent
        .evaluate(
            "(function () { \
                var items = []; \
                for (var i = 0; i < 1000; i++) { \
                    items.push({ x: i, y: (i * 3) % 97 }); \
                } \
                var acc = 0; \
                for (var j = 0; j < items.length; j++) { \
                    acc += items[j].x + items[j].y; \
                } \
                var s = ''; \
                for (var k = 0; k < 200; k++) { \
                    s += 'ab'; \
                } \
                return acc + s.length; \
             })();",
        )
        .expect("js throughput workload");
    let js_ms = js_start.elapsed().as_millis();

    // Expected: sum(0..1000) = 499500, sum((i*3)%97 for i in 0..1000) = 47840, s.length = 400.
    let expected_mod_sum: i32 = (0..1000).map(|i| (i * 3) % 97).sum();
    let expected_js = 499_500 + expected_mod_sum + 400;
    assert_eq!(js_val, Value::number(f64::from(expected_js)));
    assert!(
        js_ms <= JS_THROUGHPUT_BUDGET_MS,
        "JS throughput workload took {js_ms} ms > budget {JS_THROUGHPUT_BUDGET_MS} ms"
    );

    // 2. Representative WebAssembly workload executed through rustic-wasm via WebAssembly.Instance.
    // Module exports `sum_to(n: i32) -> i32` computing 0 + 1 + ... + n.
    let wasm_html = r#"<!doctype html>
<html><body>
<div id="out"></div>
<script>
  var bytes = new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x06, 0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f,
    0x03, 0x02, 0x01, 0x00,
    0x07, 0x0a, 0x01, 0x06, 0x73, 0x75, 0x6d, 0x5f, 0x74, 0x6f, 0x00, 0x00,
    0x0a, 0x23, 0x01, 0x21,
      0x01, 0x02, 0x7f,
      0x03, 0x40,
        0x20, 0x02,
        0x20, 0x00,
        0x4c,
        0x04, 0x40,
          0x20, 0x01,
          0x20, 0x02,
          0x6a,
          0x21, 0x01,
          0x20, 0x02,
          0x41, 0x01,
          0x6a,
          0x21, 0x02,
          0x0c, 0x01,
        0x0b,
      0x0b,
      0x20, 0x01,
    0x0b
  ]);
  var mod = new WebAssembly.Module(bytes);
  var inst = new WebAssembly.Instance(mod);
  var last = 0;
  for (var r = 0; r < 20; r++) {
    last = inst.exports.sum_to(10000);
  }
  document.getElementById('out').setAttribute('data-result', String(last));
</script>
</body></html>"#;

    let wasm_start = Instant::now();
    let mut engine = Engine::new(4);
    let mut load = engine
        .begin_inline_scripted_document(ParserLimits::default(), TaskLimits::default())
        .expect("begin wasm document");
    load.feed(wasm_html.as_bytes()).expect("feed wasm html");
    let mut scripted = load.finish().expect("finish wasm document");
    while let Some(_turn) = scripted.run_next().expect("run wasm turn") {}
    let wasm_ms = wasm_start.elapsed().as_millis();

    assert_eq!(
        scripted.take_inline_script_error_count(),
        0,
        "wasm script must not error"
    );

    let readback_src = rustic_js::Source::from_str_limited(
        "document.getElementById('out').getAttribute('data-result')",
        rustic_js::MAX_SOURCE_UNITS,
    )
    .expect("readback source");
    let readback = scripted
        .evaluate_for_devtools(&readback_src)
        .expect("devtools eval")
        .expect("readback value");
    assert_eq!(
        readback, "50005000",
        "expected Wasm sum_to(10000) == 50005000 in #out[data-result]"
    );
    assert!(
        wasm_ms <= WASM_THROUGHPUT_BUDGET_MS,
        "Wasm throughput workload took {wasm_ms} ms > budget {WASM_THROUGHPUT_BUDGET_MS} ms"
    );
    eprintln!("m10_beta_throughput: js_ms={js_ms} wasm_ms={wasm_ms}");
}
