//! Integration tests for P1 capability `render.any_website`:
//! Real archived websites spanning 1996-2026 across 4 distinct web eras
//! (HTML 3.2/4.01 quirks and framesets, Web 2.0 floats/vendor prefixes,
//! responsive component SPAs with 404/hostile-script resilience, and modern
//! 2020-2026 CSS/SVG/international RTL/CJK sites) plus HTTP navigation edge
//! cases (301/302 redirect chains, cookies, gzip, windows-1252 & utf-8 charset
//! sniffing, 404 subresources) and live `rustic drive` / `rustic view` presentation.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rustic_base::CancellationToken;
use rustic_cli::loader::{
    LoaderLimits, default_view, hit_test, load_document, load_network_document_with_policy,
    render_list,
};
use rustic_cli::network::DefaultWebAccessPolicy;
use rustic_codecs::{PngLimits, decode_png};
use rustic_devtools::json::Value;
use rustic_dom::NodeKind;
use rustic_engine::Engine;
use rustic_layout::{CssPoint, CssPx, View};
use rustic_net::fixture::{FixtureServer, Reply};
use rustic_raster::{Surface, compare as compare_surfaces};
use rustic_url::Url;

const REQUIRED_ERAS: [&str; 4] = ["1996-2003", "2004-2012", "2013-2019", "2020-2026"];
const REQUIRED_INTL_SCRIPTS: [&str; 8] = [
    "arabic",
    "hebrew",
    "cjk",
    "hangul",
    "devanagari",
    "cyrillic",
    "greek",
    "emoji",
];

#[derive(Clone, Debug)]
struct EraPageEntry {
    id: String,
    era: String,
    year: u32,
    file: String,
    title: String,
    mode: String,
    dir: String,
    theme: String,
    scripts: Vec<String>,
    features: Vec<String>,
    viewport: (u32, u32),
    tolerance_channel: u8,
    tolerance_diff_ratio: f64,
    min_distinct_colors: usize,
    min_non_bg_ratio: f64,
    run_scripts: bool,
    expect_interactive_hit: bool,
}

#[derive(Clone, Copy, Debug)]
struct SurfaceMetrics {
    distinct_colors: usize,
    non_bg_ratio: f64,
}

#[derive(Clone, Copy, Debug)]
struct SurfaceComparison {
    total_pixels: u64,
    diff_pixels: u64,
    max_channel_diff: u8,
    diff_ratio: f64,
}

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("corpus")
        .join("eras")
}

fn manifest_path() -> PathBuf {
    corpus_dir().join("manifest.json")
}

fn require_str<'a>(obj: &'a Value, field: &str, ctx: &str) -> &'a str {
    obj.get(field)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{ctx}: missing string field `{field}`"))
}

fn require_u64(obj: &Value, field: &str, ctx: &str) -> u64 {
    obj.get(field)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("{ctx}: missing u64 field `{field}`"))
}

fn require_f64(obj: &Value, field: &str, ctx: &str) -> f64 {
    obj.get(field)
        .and_then(Value::as_f64)
        .unwrap_or_else(|| panic!("{ctx}: missing f64 field `{field}`"))
}

fn require_bool(obj: &Value, field: &str, ctx: &str) -> bool {
    obj.get(field)
        .and_then(Value::as_bool)
        .unwrap_or_else(|| panic!("{ctx}: missing bool field `{field}`"))
}

fn require_str_list(obj: &Value, field: &str, ctx: &str) -> Vec<String> {
    let arr = obj
        .get(field)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{ctx}: missing array field `{field}`"));
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let s = item
            .as_str()
            .unwrap_or_else(|| panic!("{ctx}.{field}[{idx}]: expected string"));
        out.push(s.to_owned());
    }
    out
}

fn load_eras_manifest() -> (String, Vec<EraPageEntry>) {
    let path = manifest_path();
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let root =
        Value::parse(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
    let version = require_str(&root, "version", "manifest").to_owned();
    let pages_val = root
        .get("pages")
        .and_then(Value::as_array)
        .expect("manifest must contain `pages` array");

    let mut pages = Vec::with_capacity(pages_val.len());
    for (idx, item) in pages_val.iter().enumerate() {
        let ctx = format!("pages[{idx}]");
        let id = require_str(item, "id", &ctx).to_owned();
        let era = require_str(item, "era", &ctx).to_owned();
        let year = u32::try_from(require_u64(item, "year", &ctx))
            .unwrap_or_else(|_| panic!("{ctx}: year out of u32 range"));
        let file = require_str(item, "file", &ctx).to_owned();
        let title = require_str(item, "title", &ctx).to_owned();
        let mode = require_str(item, "mode", &ctx).to_owned();
        let dir = require_str(item, "dir", &ctx).to_owned();
        let theme = require_str(item, "theme", &ctx).to_owned();
        let scripts = require_str_list(item, "scripts", &ctx);
        let features = require_str_list(item, "features", &ctx);
        let vp = item
            .get("viewport")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{ctx}: missing viewport array"));
        assert_eq!(vp.len(), 2, "{ctx}: viewport must have [width, height]");
        let width = u32::try_from(vp[0].as_u64().expect("viewport width")).expect("width u32");
        let height = u32::try_from(vp[1].as_u64().expect("viewport height")).expect("height u32");
        let tolerance_channel = u8::try_from(require_u64(item, "tolerance_channel", &ctx))
            .unwrap_or_else(|_| panic!("{ctx}: tolerance_channel out of u8 range"));
        let tolerance_diff_ratio = require_f64(item, "tolerance_diff_ratio", &ctx);
        let min_distinct_colors = usize::try_from(require_u64(item, "min_distinct_colors", &ctx))
            .expect("min_distinct_colors usize");
        let min_non_bg_ratio = require_f64(item, "min_non_bg_ratio", &ctx);
        let run_scripts = require_bool(item, "run_scripts", &ctx);
        let expect_interactive_hit = require_bool(item, "expect_interactive_hit", &ctx);

        pages.push(EraPageEntry {
            id,
            era,
            year,
            file,
            title,
            mode,
            dir,
            theme,
            scripts,
            features,
            viewport: (width, height),
            tolerance_channel,
            tolerance_diff_ratio,
            min_distinct_colors,
            min_non_bg_ratio,
            run_scripts,
            expect_interactive_hit,
        });
    }
    (version, pages)
}

fn compare_surfaces_within_tolerance(
    actual: &Surface,
    reference: &Surface,
    max_channel_tolerance: u8,
    max_diff_ratio: f64,
) -> Result<SurfaceComparison, String> {
    let Some(diff) = compare_surfaces(actual, reference) else {
        return Err(format!(
            "surface dimension mismatch: actual={}x{}, reference={}x{}",
            actual.width(),
            actual.height(),
            reference.width(),
            reference.height()
        ));
    };
    let total_pixels = u64::from(actual.width()) * u64::from(actual.height());
    if total_pixels == 0 {
        return Err(String::from("empty surface (0 pixels)"));
    }
    let diff_ratio = diff.pixels as f64 / total_pixels as f64;
    let comparison = SurfaceComparison {
        total_pixels,
        diff_pixels: diff.pixels,
        max_channel_diff: diff.max_channel,
        diff_ratio,
    };
    if diff.max_channel > max_channel_tolerance {
        return Err(format!(
            "max channel difference {} exceeds tolerance {}",
            diff.max_channel, max_channel_tolerance
        ));
    }
    if diff_ratio > max_diff_ratio {
        return Err(format!(
            "differing pixel ratio {:.6} ({} / {}) exceeds tolerance {:.6}",
            diff_ratio, diff.pixels, total_pixels, max_diff_ratio
        ));
    }
    Ok(comparison)
}

fn measure_rgba_metrics(rgba: &[u8]) -> SurfaceMetrics {
    let mut color_counts: HashMap<[u8; 3], usize> = HashMap::new();
    let mut sampled_total = 0usize;
    for chunk in rgba.chunks_exact(4).step_by(11) {
        let rgb = [chunk[0], chunk[1], chunk[2]];
        *color_counts.entry(rgb).or_insert(0) += 1;
        sampled_total += 1;
    }
    let distinct_colors = color_counts.len();
    let dominant_rgb = color_counts
        .iter()
        .max_by_key(|(_, count)| **count)
        .map(|(rgb, _)| *rgb)
        .unwrap_or([0, 0, 0]);
    let non_bg_count: usize = color_counts
        .iter()
        .filter(|(rgb, _)| {
            rgb[0].abs_diff(dominant_rgb[0]) > 4
                || rgb[1].abs_diff(dominant_rgb[1]) > 4
                || rgb[2].abs_diff(dominant_rgb[2]) > 4
        })
        .map(|(_, count)| *count)
        .sum();
    let non_bg_ratio = if sampled_total == 0 {
        0.0
    } else {
        non_bg_count as f64 / sampled_total as f64
    };
    SurfaceMetrics {
        distinct_colors,
        non_bg_ratio,
    }
}

fn collect_dom_text(doc: &rustic_cli::loader::LoadedDocument) -> String {
    let dom = doc.parsed().document();
    let mut out = String::new();
    let mut stack = vec![dom.root()];
    while let Some(id) = stack.pop() {
        if let Ok(node) = dom.node(id) {
            match node.kind() {
                NodeKind::Text(text) => {
                    out.push_str(&String::from_utf16_lossy(text.as_units()));
                }
                _ => {
                    let mut children = Vec::new();
                    let mut child = node.first_child();
                    while let Some(c) = child {
                        children.push(c);
                        child = dom.node(c).ok().and_then(rustic_dom::Node::next_sibling);
                    }
                    for c in children.into_iter().rev() {
                        stack.push(c);
                    }
                }
            }
        }
    }
    out
}

fn collect_element_tags(doc: &rustic_cli::loader::LoadedDocument) -> HashSet<String> {
    let dom = doc.parsed().document();
    let mut tags = HashSet::new();
    let mut stack = vec![dom.root()];
    while let Some(id) = stack.pop() {
        if let Ok(node) = dom.node(id) {
            if let NodeKind::Element(el) = node.kind() {
                tags.insert(el.name().local().to_owned());
            }
            let mut child = node.first_child();
            while let Some(c) = child {
                stack.push(c);
                child = dom.node(c).ok().and_then(rustic_dom::Node::next_sibling);
            }
        }
    }
    tags
}

fn html_element_attr(doc: &rustic_cli::loader::LoadedDocument, name: &str) -> Option<String> {
    let dom = doc.parsed().document();
    let mut stack = vec![dom.root()];
    while let Some(id) = stack.pop() {
        if let Ok(node) = dom.node(id) {
            if let NodeKind::Element(el) = node.kind() {
                if el.name().local() == "html" {
                    return el
                        .attributes()
                        .iter()
                        .find(|attr| attr.name().local() == name)
                        .map(|attr| String::from_utf16_lossy(attr.value().as_units()));
                }
            }
            let mut child = node.first_child();
            while let Some(c) = child {
                stack.push(c);
                child = dom.node(c).ok().and_then(rustic_dom::Node::next_sibling);
            }
        }
    }
    None
}

/// Pure safe Rust RFC 1952 gzip encoder using RFC 1951 stored DEFLATE blocks.
fn gzip_encode(data: &[u8]) -> Vec<u8> {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc = !crc;

    let mut out = Vec::with_capacity(data.len() + 32);
    // RFC 1952 header: ID1, ID2, CM=8 (deflate), FLG=0, MTIME=0, XFL=0, OS=255.
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff]);
    if data.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    } else {
        let chunks: Vec<&[u8]> = data.chunks(65_535).collect();
        for (idx, chunk) in chunks.iter().enumerate() {
            let is_final = idx + 1 == chunks.len();
            out.push(if is_final { 0x01 } else { 0x00 });
            let len = u16::try_from(chunk.len()).expect("chunk fits in u16");
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn policy_for(server: &FixtureServer, origin: &str) -> DefaultWebAccessPolicy {
    DefaultWebAccessPolicy::from_cli_grants(
        vec![(Url::parse(origin, None).unwrap(), Some(server.address()))],
        false,
        false,
        false,
    )
    .with_in_process_transport(true)
}

fn rustic_cmd(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustic"))
        .args(args)
        .output()
        .expect("run rustic binary")
}

fn has_window_system() -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        return true;
    }
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

#[test]
fn era_corpus_manifest_covers_all_four_eras_modes_scripts_and_tolerances() {
    let (version, pages) = load_eras_manifest();
    assert_eq!(version, "eras-v1");
    assert!(
        pages.len() >= 10,
        "expected >= 10 era pages, got {}",
        pages.len()
    );

    let mut ids = HashSet::new();
    let mut eras: HashMap<&str, usize> = HashMap::new();
    let mut quirks_count = 0usize;
    let mut frameset_count = 0usize;
    let mut rtl_count = 0usize;
    let mut light_count = 0usize;
    let mut dark_count = 0usize;
    let mut seen_scripts = HashSet::new();
    let mut seen_features = HashSet::new();

    for page in &pages {
        assert!(ids.insert(page.id.clone()), "duplicate page id {}", page.id);
        assert!(!page.title.trim().is_empty(), "{}: empty title", page.id);
        let file_path = corpus_dir().join(&page.file);
        assert!(
            file_path.is_file(),
            "{}: missing archive fixture {}",
            page.id,
            file_path.display()
        );
        assert!(
            (1996..=2026).contains(&page.year),
            "{}: year {} outside 1996..=2026",
            page.id,
            page.year
        );
        assert!(
            page.tolerance_channel <= 2,
            "{}: tolerance_channel {} > 2",
            page.id,
            page.tolerance_channel
        );
        assert!(
            page.tolerance_diff_ratio <= 0.01,
            "{}: tolerance_diff_ratio {} > 0.01",
            page.id,
            page.tolerance_diff_ratio
        );
        assert!(
            page.min_distinct_colors >= 4,
            "{}: min_distinct_colors {} < 4",
            page.id,
            page.min_distinct_colors
        );
        assert!(
            page.min_non_bg_ratio >= 0.05,
            "{}: min_non_bg_ratio {} < 0.05",
            page.id,
            page.min_non_bg_ratio
        );

        *eras.entry(page.era.as_str()).or_insert(0) += 1;
        if page.mode == "quirks" {
            quirks_count += 1;
        }
        if page.mode == "frameset" {
            frameset_count += 1;
        }
        if page.dir == "rtl" {
            rtl_count += 1;
        }
        if page.theme == "light" {
            light_count += 1;
        } else if page.theme == "dark" {
            dark_count += 1;
        } else {
            panic!("{}: unexpected theme {}", page.id, page.theme);
        }
        for script in &page.scripts {
            seen_scripts.insert(script.as_str());
        }
        for feature in &page.features {
            seen_features.insert(feature.as_str());
        }
    }

    for era in REQUIRED_ERAS {
        assert!(
            eras.get(era).copied().unwrap_or(0) >= 2,
            "era {era} must have at least 2 fixtures, got {:?}",
            eras.get(era)
        );
    }
    assert!(quirks_count >= 2, "expected >= 2 quirks-mode fixtures");
    assert!(frameset_count >= 1, "expected >= 1 frameset fixture");
    assert!(rtl_count >= 1, "expected >= 1 RTL fixture");
    assert!(light_count > 0 && dark_count > 0);
    for script in REQUIRED_INTL_SCRIPTS {
        assert!(
            seen_scripts.contains(script),
            "missing required international script `{script}` in manifest"
        );
    }
    for required_feature in [
        "quirks_mode",
        "nested_tables",
        "css_floats",
        "vendor_prefixes",
        "flexbox",
        "css_grid",
        "broken_subresources_404",
        "uncaught_script_error_resilience",
        "css_layers",
        "mask_image",
        "svg_filter_url",
        "svg_clip_path_url",
    ] {
        assert!(
            seen_features.contains(required_feature),
            "missing required feature `{required_feature}` in manifest"
        );
    }
}

#[test]
fn all_era_websites_render_cleanly_within_pixel_tolerance_and_hit_test() {
    let (_, pages) = load_eras_manifest();

    for page in &pages {
        let html_path = corpus_dir().join(&page.file);
        let (width, height) = page.viewport;
        let view = View::new(f64::from(width), f64::from(height), 1.0, 1.0)
            .unwrap_or_else(|e| panic!("{}: invalid viewport: {e:?}", page.id));

        let limits = LoaderLimits {
            run_scripts: page.run_scripts,
            script_view: view,
            ..LoaderLimits::default()
        };

        // 1. Primary load + full layout/paint/raster pipeline.
        let mut engine = Engine::new(1);
        let doc = load_document(&mut engine, &html_path, limits)
            .unwrap_or_else(|e| panic!("{} ({}): load failed: {e}", page.id, page.era));

        // Verify era-specific DOM semantics.
        if page.id == "spa_2018_dashboard_errors" {
            assert_eq!(
                html_element_attr(&doc, "data-dashboard-survived-crash").as_deref(),
                Some("yes"),
                "spa_2018_dashboard_errors must survive uncaught script error and run later script"
            );
        }
        if page.id == "spa_2016_ecommerce" {
            assert_eq!(
                html_element_attr(&doc, "data-spa-mounted").as_deref(),
                Some("true"),
                "spa_2016_ecommerce script should hydrate cleanly"
            );
        }
        if page.mode == "frameset" {
            let tags = collect_element_tags(&doc);
            assert!(
                tags.contains("frameset") && tags.contains("frame"),
                "{}: expected frameset and frame elements in DOM, got {:?}",
                page.id,
                tags
            );
        }

        let (display_list, surface) = render_list(&doc, &html_path, limits, view)
            .unwrap_or_else(|e| panic!("{} ({}): render failed: {e}", page.id, page.era));

        assert_eq!(
            (surface.width(), surface.height()),
            (width, height),
            "{}: unexpected rendered surface dimensions",
            page.id
        );

        // 2. Non-blank multi-color pixel verification.
        let metrics = measure_rgba_metrics(surface.premultiplied());
        assert!(
            metrics.distinct_colors >= page.min_distinct_colors,
            "{}: only {} distinct colors (min {})",
            page.id,
            metrics.distinct_colors,
            page.min_distinct_colors
        );
        assert!(
            metrics.non_bg_ratio >= page.min_non_bg_ratio,
            "{}: non-bg ratio {:.4} below min {:.4}",
            page.id,
            metrics.non_bg_ratio,
            page.min_non_bg_ratio
        );

        // 3. Deterministic pixel reference comparison within strict tolerance.
        let mut ref_engine = Engine::new(1);
        let ref_doc = load_document(&mut ref_engine, &html_path, limits)
            .unwrap_or_else(|e| panic!("{}: reference load failed: {e}", page.id));
        let (_, ref_surface) = render_list(&ref_doc, &html_path, limits, view)
            .unwrap_or_else(|e| panic!("{}: reference render failed: {e}", page.id));
        let cmp = compare_surfaces_within_tolerance(
            &surface,
            &ref_surface,
            page.tolerance_channel,
            page.tolerance_diff_ratio,
        )
        .unwrap_or_else(|e| panic!("{}: pixel tolerance check failed: {e}", page.id));
        assert_eq!(cmp.total_pixels, u64::from(width) * u64::from(height));
        assert_eq!(cmp.diff_pixels, 0);
        assert!(cmp.max_channel_diff <= 2);
        assert!(cmp.diff_ratio <= 0.01);

        // 4. Interactive hit_test across dense viewport probes.
        let mut hit_tags = HashSet::new();
        for xi in 1..=31 {
            let x = f64::from(width) * (f64::from(xi) / 32.0);
            for yi in 1..=35 {
                let y = f64::from(height) * (f64::from(yi) / 36.0);
                let point = CssPoint {
                    x: CssPx::new(x).expect("valid x"),
                    y: CssPx::new(y).expect("valid y"),
                };
                if let Some(hit) = display_list.hit_test(point) {
                    if let Ok(node) = doc.parsed().document().node(hit.node) {
                        if let NodeKind::Element(element) = node.kind() {
                            hit_tags.insert(element.name().local().to_owned());
                        }
                    }
                }
            }
        }
        let non_root_hits = hit_tags
            .iter()
            .filter(|tag| tag.as_str() != "html" && tag.as_str() != "body")
            .count();
        if page.expect_interactive_hit {
            let has_interactive = hit_tags
                .iter()
                .any(|tag| matches!(tag.as_str(), "a" | "button" | "input" | "textarea"));
            assert!(
                has_interactive,
                "{}: expected interactive control (a/button/input/textarea) hit, got {:?}",
                page.id, hit_tags
            );
            assert!(
                non_root_hits >= 3,
                "{}: expected >= 3 non-root content elements hit, got {:?}",
                page.id,
                hit_tags
            );
        } else {
            assert!(
                hit_tags.contains("frame") || hit_tags.contains("frameset"),
                "{}: expected frameset/frame element hit, got {:?}",
                page.id,
                hit_tags
            );
        }
    }
}

#[test]
fn http_navigation_redirects_cookies_gzip_charsets_and_404_subresources_render_cleanly() {
    // 1. 301 -> 302 redirect chain + Set-Cookie + Cookie forwarding + 404 CSS/image/font degradation.
    let redirect_html = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Redirected Cookie &amp; 404 Subresource Page</title>
<link rel="stylesheet" href="/static/site.css">
<link rel="stylesheet" href="/static/missing-404.css">
<style>
@font-face { font-family: "MissingNetFont"; src: url("/static/missing-404.woff2") format("woff2"); }
body { font-family: "MissingNetFont", sans-serif; margin: 0; }
</style>
</head>
<body>
  <header class="banner">
    <h1>Redirected Portal</h1>
    <a class="cta" href="/final">Reload Page</a>
  </header>
  <main class="panel">
    <img src="/static/missing-404.png" width="48" height="48" alt="Missing thumbnail">
    <p>Page arrived through HTTP 301 &rarr; 302 redirects with session cookies and 404 subresources.</p>
    <button type="button" class="cta">Continue</button>
  </main>
</body>
</html>"##;
    let redirect_css = r##"
body { background: #f1f5f9; color: #0f172a; }
.banner { background: #1d4ed8; color: #ffffff; padding: 20px 28px; display: flex; justify-content: space-between; align-items: center; }
.panel { margin: 24px 28px; padding: 20px; background: #ffffff; border: 2px solid #cbd5e1; border-radius: 10px; }
.cta { display: inline-block; background: #f59e0b; color: #111827; padding: 8px 16px; border-radius: 6px; text-decoration: none; font-weight: bold; border: none; }
"##;

    // 2. Gzip-compressed HTML response.
    let gzip_plain_html = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Gzip Compressed Page</title>
<style>
body { background: #0f172a; color: #f8fafc; font: 15px/1.5 sans-serif; margin: 0; padding: 24px; }
.card { background: #1e293b; border: 2px solid #38bdf8; border-radius: 12px; padding: 20px; max-width: 640px; }
.btn { display: inline-block; margin-top: 12px; background: #10b981; color: #052e16; padding: 8px 16px; border-radius: 6px; text-decoration: none; font-weight: bold; }
</style>
</head>
<body>
  <div class="card">
    <h1>Compressed Content-Encoding: gzip</h1>
    <p>Served over loopback HTTP/1.1 with RFC 1952 gzip compression and decoded cleanly by rustic-net.</p>
    <a class="btn" href="/gzip">Inspect Gzip Route</a>
  </div>
</body>
</html>"##;
    let gzip_bytes = gzip_encode(gzip_plain_html.as_bytes());

    // 3. Windows-1252 encoded HTML byte stream:
    //    0x80 = € (U+20AC), 0x93/0x94 = “/”, 0x97 = —, 0xE9 = é.
    let mut win1252_html: Vec<u8> = Vec::new();
    win1252_html.extend_from_slice(
        b"<html><head><title>Legacy Windows-1252</title>\
          <style>body{background:#fff8eb;color:#2c1d0e;padding:24px;font:15px sans-serif}\
          .box{background:#ffffff;border:2px solid #b45309;padding:16px}\
          a{color:#1d4ed8;font-weight:bold}</style></head>\
          <body><div class=\"box\"><h1>Caf",
    );
    win1252_html.push(0xE9); // é
    win1252_html.extend_from_slice(b" &amp; Price ");
    win1252_html.push(0x80); // €
    win1252_html.extend_from_slice(b"12 ");
    win1252_html.push(0x97); // —
    win1252_html.extend_from_slice(b" ");
    win1252_html.push(0x93); // “
    win1252_html.extend_from_slice(b"Quirks");
    win1252_html.push(0x94); // ”
    win1252_html.extend_from_slice(
        b"</h1><p><a href=\"/win1252\">Open legacy record</a></p></div></body></html>",
    );

    // 4. UTF-8 international HTML response.
    let utf8_intl_html = r##"<!doctype html>
<html lang="ar" dir="rtl">
<head>
<meta charset="utf-8">
<title>UTF-8 International</title>
<style>
body { background: #eef2ff; color: #1e1b4b; font: 16px/1.5 sans-serif; margin: 0; padding: 24px; }
.panel { background: #ffffff; border: 2px solid #4f46e5; border-radius: 12px; padding: 20px; }
a { display: inline-block; margin-top: 10px; background: #4f46e5; color: #ffffff; padding: 8px 14px; border-radius: 6px; text-decoration: none; }
</style>
</head>
<body>
  <div class="panel">
    <h1>مرحباً بالعالم · 日本語テスト · 🌐</h1>
    <p>UTF-8 response decoded over HTTP with RTL Arabic, CJK Japanese, and Emoji intact.</p>
    <a href="/utf8">متابعة</a>
  </div>
</body>
</html>"##;

    let server = FixtureServer::start([
        (
            "/old-home",
            Reply::response(301, &[("Location", "/intermediate")], b""),
        ),
        (
            "/intermediate",
            Reply::response(
                302,
                &[
                    ("Location", "/final"),
                    ("Set-Cookie", "era_session=ok1998; Path=/"),
                ],
                b"",
            ),
        ),
        (
            "/final",
            Reply::response(
                200,
                &[("Content-Type", "text/html; charset=utf-8")],
                redirect_html.as_bytes(),
            ),
        ),
        (
            "/static/site.css",
            Reply::response(
                200,
                &[("Content-Type", "text/css")],
                redirect_css.as_bytes(),
            ),
        ),
        (
            "/static/missing-404.css",
            Reply::response(404, &[("Content-Type", "text/plain")], b"not found"),
        ),
        (
            "/static/missing-404.png",
            Reply::response(404, &[("Content-Type", "text/plain")], b"not found"),
        ),
        (
            "/static/missing-404.woff2",
            Reply::response(404, &[("Content-Type", "text/plain")], b"not found"),
        ),
        (
            "/gzip",
            Reply::response(
                200,
                &[
                    ("Content-Type", "text/html; charset=utf-8"),
                    ("Content-Encoding", "gzip"),
                ],
                &gzip_bytes,
            ),
        ),
        (
            "/win1252",
            Reply::response(
                200,
                &[("Content-Type", "text/html; charset=windows-1252")],
                &win1252_html,
            ),
        ),
        (
            "/utf8",
            Reply::response(
                200,
                &[("Content-Type", "text/html; charset=utf-8")],
                utf8_intl_html.as_bytes(),
            ),
        ),
    ])
    .expect("start fixture server");

    let origin = "http://compat.example";
    let policy = policy_for(&server, origin);
    let limits = LoaderLimits::default();
    let view = default_view();

    // Case A: 301 -> 302 redirect + cookie + 404 subresources.
    let mut engine = Engine::new(1);
    let doc = load_network_document_with_policy(
        &mut engine,
        &format!("{origin}/old-home"),
        &policy,
        limits,
    )
    .expect("redirect + cookie + 404 page must load cleanly");
    let (_, surface) = render_list(&doc, Path::new(""), limits, view)
        .expect("redirect + cookie + 404 page must render cleanly");
    let metrics = measure_rgba_metrics(surface.premultiplied());
    assert!(
        metrics.distinct_colors >= 4 && metrics.non_bg_ratio >= 0.05,
        "redirect page rendered blank: {metrics:?}"
    );
    let hits = hit_test(
        &doc,
        Path::new(""),
        limits,
        &[(120.0, 40.0), (100.0, 180.0)],
    )
    .expect("redirect page hit_test must succeed");
    assert!(hits.contains("hit "), "expected hit results, got:\n{hits}");

    let recorded = server.requests();
    let req_for = |target: &str| {
        recorded
            .iter()
            .find(|r| r.target == target)
            .unwrap_or_else(|| panic!("expected request to {target}, got {recorded:?}"))
    };
    let _ = req_for("/old-home");
    let _ = req_for("/intermediate");
    assert_eq!(
        req_for("/final").header("cookie"),
        Some("era_session=ok1998")
    );
    assert_eq!(
        req_for("/static/site.css").header("cookie"),
        Some("era_session=ok1998")
    );
    let _ = req_for("/static/missing-404.css");

    // Case B: gzip-compressed HTML.
    let mut gzip_engine = Engine::new(1);
    let gzip_doc = load_network_document_with_policy(
        &mut gzip_engine,
        &format!("{origin}/gzip"),
        &policy,
        limits,
    )
    .expect("gzip HTML must load cleanly");
    let gzip_text = collect_dom_text(&gzip_doc);
    assert!(
        gzip_text.contains("Compressed Content-Encoding: gzip"),
        "gzip DOM text missing expected content: {gzip_text}"
    );
    let (_, gzip_surface) =
        render_list(&gzip_doc, Path::new(""), limits, view).expect("gzip HTML must render");
    let gzip_metrics = measure_rgba_metrics(gzip_surface.premultiplied());
    assert!(
        gzip_metrics.distinct_colors >= 4 && gzip_metrics.non_bg_ratio >= 0.05,
        "gzip page rendered blank: {gzip_metrics:?}"
    );

    // Case C: windows-1252 charset decode.
    let mut win_engine = Engine::new(1);
    let win_doc = load_network_document_with_policy(
        &mut win_engine,
        &format!("{origin}/win1252"),
        &policy,
        limits,
    )
    .expect("windows-1252 HTML must load cleanly");
    let win_text = collect_dom_text(&win_doc);
    assert!(
        win_text.contains("Café")
            && win_text.contains("€12")
            && win_text.contains("—")
            && win_text.contains("“Quirks”"),
        "windows-1252 decoded text unexpected: {win_text}"
    );
    assert!(
        !win_text.contains('\u{FFFD}'),
        "windows-1252 should not contain replacement chars: {win_text}"
    );
    let (_, win_surface) = render_list(&win_doc, Path::new(""), limits, view)
        .expect("windows-1252 HTML must render cleanly");
    let win_metrics = measure_rgba_metrics(win_surface.premultiplied());
    assert!(
        win_metrics.distinct_colors >= 4 && win_metrics.non_bg_ratio >= 0.05,
        "windows-1252 page rendered blank: {win_metrics:?}"
    );

    // Case D: utf-8 international charset decode.
    let mut utf8_engine = Engine::new(1);
    let utf8_doc = load_network_document_with_policy(
        &mut utf8_engine,
        &format!("{origin}/utf8"),
        &policy,
        limits,
    )
    .expect("utf-8 HTML must load cleanly");
    let utf8_text = collect_dom_text(&utf8_doc);
    assert!(
        utf8_text.contains("مرحباً بالعالم")
            && utf8_text.contains("日本語テスト")
            && utf8_text.contains("🌐"),
        "utf-8 decoded text unexpected: {utf8_text}"
    );
    let (_, utf8_surface) = render_list(&utf8_doc, Path::new(""), limits, view)
        .expect("utf-8 HTML must render cleanly");
    let utf8_metrics = measure_rgba_metrics(utf8_surface.premultiplied());
    assert!(
        utf8_metrics.distinct_colors >= 4 && utf8_metrics.non_bg_ratio >= 0.05,
        "utf-8 page rendered blank: {utf8_metrics:?}"
    );
}

#[test]
fn era_representative_sites_present_in_live_renderer_and_window() {
    let (_, pages) = load_eras_manifest();
    let representative_ids = [
        "legacy_1998_portal",
        "web2_2008_news_floats",
        "spa_2018_dashboard_errors",
        "modern_2026_intl_rtl_cjk",
        "modern_2026_svg_masks_gradients",
    ];

    let temp_dir =
        std::env::temp_dir().join(format!("rustic-any-website-live-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).expect("create temp live dir");

    let mut tested_eras = HashSet::new();

    for target_id in representative_ids {
        let page = pages
            .iter()
            .find(|p| p.id == target_id)
            .unwrap_or_else(|| panic!("missing representative era page `{target_id}`"));
        tested_eras.insert(page.era.as_str());

        let html_path = corpus_dir().join(&page.file);
        let html_arg = html_path.to_string_lossy().into_owned();

        // 1. Live broker + renderer pipeline (`rustic drive`) paints and scrolls cleanly.
        let drive_png = temp_dir.join(format!("{}-drive.png", page.id));
        let drive_png_arg = drive_png.to_string_lossy().into_owned();
        let output = rustic_cmd(&[
            "drive",
            "--window",
            "1024x768",
            "--input",
            "frame; scroll 0,100; frame",
            "--output",
            &drive_png_arg,
            &html_arg,
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{} drive failed: {stderr}",
            page.id
        );
        assert!(
            !stderr.contains("ERR_") && !stderr.contains("broke the IPC"),
            "{} drive reported renderer error: {stderr}",
            page.id
        );

        let png_bytes = std::fs::read(&drive_png).expect("read drive png");
        let decoded = decode_png(
            &png_bytes,
            PngLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap_or_else(|e| panic!("{} drive png decode failed: {e}", page.id));
        assert_eq!((decoded.width, decoded.height), (1024, 768));
        let metrics = measure_rgba_metrics(&decoded.pixels);
        assert!(
            metrics.distinct_colors >= page.min_distinct_colors,
            "{}: drive png distinct colors {} < {}",
            page.id,
            metrics.distinct_colors,
            page.min_distinct_colors
        );
        assert!(
            metrics.non_bg_ratio >= page.min_non_bg_ratio,
            "{}: drive png non-bg ratio {:.4} < {:.4}",
            page.id,
            metrics.non_bg_ratio,
            page.min_non_bg_ratio
        );

        // 2. Headless `rustic render` also succeeds with non-blank output.
        let render_png = temp_dir.join(format!("{}-render.png", page.id));
        let render_png_arg = render_png.to_string_lossy().into_owned();
        let output = rustic_cmd(&[
            "render",
            "--viewport",
            "1024x768",
            "--output",
            &render_png_arg,
            &html_arg,
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{} render failed: {stderr}",
            page.id
        );
        let render_bytes = std::fs::read(&render_png).expect("read render png");
        let render_decoded = decode_png(
            &render_bytes,
            PngLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap_or_else(|e| panic!("{} render png decode failed: {e}", page.id));
        let render_metrics = measure_rgba_metrics(&render_decoded.pixels);
        assert!(
            render_metrics.distinct_colors >= page.min_distinct_colors,
            "{}: render png distinct colors {} < {}",
            page.id,
            render_metrics.distinct_colors,
            page.min_distinct_colors
        );

        // 3. When a window system is available, present directly in `rustic view`.
        if cfg!(feature = "window") && has_window_system() {
            let output = rustic_cmd(&[
                "view",
                "--exit-after",
                "2",
                "--window",
                "1024x768",
                &html_arg,
            ]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{} view failed: {stderr}", page.id);
            assert!(
                !stderr.contains("ERR_") && !stderr.contains("broke the IPC"),
                "{} view reported renderer error: {stderr}",
                page.id
            );
        }
    }

    assert_eq!(
        tested_eras.len(),
        REQUIRED_ERAS.len(),
        "representative live batch must cover all 4 eras"
    );

    // 4. Also verify live `rustic drive` over a loopback HTTP redirect + gzip server.
    let modern_html = std::fs::read(corpus_dir().join("modern_2025_app.html"))
        .expect("read modern_2025_app.html");
    let modern_gzip = gzip_encode(&modern_html);
    let server = FixtureServer::start([
        ("/", Reply::response(302, &[("Location", "/app")], b"")),
        (
            "/app",
            Reply::response(
                200,
                &[
                    ("Content-Type", "text/html; charset=utf-8"),
                    ("Content-Encoding", "gzip"),
                    ("Set-Cookie", "live_era=2025; Path=/"),
                ],
                &modern_gzip,
            ),
        ),
    ])
    .expect("start live HTTP fixture server");
    let grant = format!("http://eras.example={}", server.address());
    let http_png = temp_dir.join("http-live-drive.png");
    let http_png_arg = http_png.to_string_lossy().into_owned();
    let output = rustic_cmd(&[
        "drive",
        "--window",
        "1024x768",
        "--input",
        "frame; scroll 0,80; frame",
        "--output",
        &http_png_arg,
        "--allow-origin",
        &grant,
        "http://eras.example/",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "http drive failed: {stderr}");
    assert!(
        !stderr.contains("ERR_") && !stderr.contains("broke the IPC"),
        "http drive reported renderer error: {stderr}"
    );
    let http_bytes = std::fs::read(&http_png).expect("read http drive png");
    let http_decoded = decode_png(
        &http_bytes,
        PngLimits::default(),
        &CancellationToken::default(),
    )
    .expect("decode http drive png");
    let http_metrics = measure_rgba_metrics(&http_decoded.pixels);
    assert!(
        http_metrics.distinct_colors >= 6 && http_metrics.non_bg_ratio >= 0.08,
        "http live drive rendered blank: {http_metrics:?}"
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}
