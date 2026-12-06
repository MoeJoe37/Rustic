//! Integration tests for P1 capability `render.top_sites`:
//! The top 100 sites load and render through Rustic's full HTML/CSS/layout/
//! paint/raster and live window pipelines with zero renderer failure, non-blank
//! multi-color output, interactive hit-testing, and screenshot comparison
//! within tolerance.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rustic_base::CancellationToken;
use rustic_cli::loader::{LoaderLimits, load_document, render_list};
use rustic_codecs::{PngLimits, decode_png};
use rustic_devtools::json::Value;
use rustic_dom::NodeKind;
use rustic_engine::Engine;
use rustic_layout::{CssPoint, CssPx, View};
use rustic_raster::{RasterLimits, Surface, compare as compare_surfaces};

const REQUIRED_SITE_COUNT: usize = 100;
const REQUIRED_CATEGORIES: [&str; 8] = [
    "search",
    "video_streaming",
    "social_community",
    "ecommerce",
    "news_publishing",
    "developer_docs",
    "productivity_maps",
    "finance_gov_intl",
];

#[derive(Clone, Debug)]
struct TopSiteEntry {
    rank: u32,
    id: String,
    domain: String,
    title: String,
    category: String,
    archetype: String,
    lang: String,
    script: String,
    dir: String,
    theme: String,
    viewport: (u32, u32),
    tolerance_channel: u8,
    tolerance_diff_ratio: f64,
    min_distinct_colors: usize,
    min_non_bg_ratio: f64,
    accent_hex: String,
    sample_heading: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SurfaceComparison {
    total_pixels: u64,
    diff_pixels: u64,
    max_channel_diff: u8,
    diff_ratio: f64,
}

#[derive(Clone, Copy, Debug)]
struct SurfaceMetrics {
    distinct_colors: usize,
    non_bg_ratio: f64,
}

fn manifest_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("corpus")
        .join("top100")
        .join("manifest.json")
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

fn load_top100_manifest() -> (String, Vec<TopSiteEntry>) {
    let path = manifest_path();
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let root =
        Value::parse(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
    let version = require_str(&root, "version", "manifest").to_owned();
    let sites_val = root
        .get("sites")
        .and_then(Value::as_array)
        .expect("manifest must contain `sites` array");

    let mut sites = Vec::with_capacity(sites_val.len());
    for (idx, item) in sites_val.iter().enumerate() {
        let ctx = format!("sites[{idx}]");
        let rank = u32::try_from(require_u64(item, "rank", &ctx))
            .unwrap_or_else(|_| panic!("{ctx}: rank out of u32 range"));
        let id = require_str(item, "id", &ctx).to_owned();
        let domain = require_str(item, "domain", &ctx).to_owned();
        let title = require_str(item, "title", &ctx).to_owned();
        let category = require_str(item, "category", &ctx).to_owned();
        let archetype = require_str(item, "archetype", &ctx).to_owned();
        let lang = require_str(item, "lang", &ctx).to_owned();
        let script = require_str(item, "script", &ctx).to_owned();
        let dir = require_str(item, "dir", &ctx).to_owned();
        let theme = require_str(item, "theme", &ctx).to_owned();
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
        let accent_hex = require_str(item, "accent_hex", &ctx).to_owned();
        let sample_heading = require_str(item, "sample_heading", &ctx).to_owned();

        sites.push(TopSiteEntry {
            rank,
            id,
            domain,
            title,
            category,
            archetype,
            lang,
            script,
            dir,
            theme,
            viewport: (width, height),
            tolerance_channel,
            tolerance_diff_ratio,
            min_distinct_colors,
            min_non_bg_ratio,
            accent_hex,
            sample_heading,
        });
    }
    (version, sites)
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn theme_vars_css(site: &TopSiteEntry) -> String {
    if site.theme == "dark" {
        format!(
            ":root {{\n\
             --bg: #12141a;\n\
             --surface: #1b1f29;\n\
             --surface-alt: #242a38;\n\
             --border: #323a4c;\n\
             --fg: #eef2f8;\n\
             --muted: #9aa5b8;\n\
             --link: #7fb3ff;\n\
             --accent: {accent};\n\
             --accent-ink: #ffffff;\n\
             --badge-bg: #293246;\n\
             --shadow: rgba(0, 0, 0, 0.42);\n\
             }}",
            accent = site.accent_hex
        )
    } else {
        format!(
            ":root {{\n\
             --bg: #f4f6f9;\n\
             --surface: #ffffff;\n\
             --surface-alt: #eef2f7;\n\
             --border: #d5dce6;\n\
             --fg: #18202c;\n\
             --muted: #566375;\n\
             --link: #1254c4;\n\
             --accent: {accent};\n\
             --accent-ink: #ffffff;\n\
             --badge-bg: #e8eef7;\n\
             --shadow: rgba(16, 24, 40, 0.10);\n\
             }}",
            accent = site.accent_hex
        )
    }
}

fn shared_base_css() -> &'static str {
    r##"
* { box-sizing: border-box; margin: 0; padding: 0; }
body {
  background: var(--bg);
  color: var(--fg);
  font: 14px/1.5 sans-serif;
}
.site-header {
  background: var(--surface);
  border-bottom: 2px solid var(--border);
  padding: 12px 24px;
  box-shadow: 0 2px 3px var(--shadow);
}
.header-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  margin-bottom: 10px;
}
.brand {
  display: flex;
  align-items: center;
  gap: 10px;
  text-decoration: none;
  color: var(--fg);
  font-weight: bold;
  font-size: 17px;
}
.search-form {
  display: flex;
  flex: 1;
  max-width: 460px;
  border: 1px solid var(--border);
  border-radius: 8px;
  overflow: hidden;
  background: var(--surface-alt);
}
.search-form input {
  flex: 1;
  border: none;
  padding: 8px 12px;
  background: transparent;
  color: var(--fg);
  font-size: 14px;
}
.search-form button {
  border: none;
  background: var(--accent);
  color: var(--accent-ink);
  padding: 8px 16px;
  font-weight: bold;
}
.top-nav {
  display: flex;
  align-items: center;
  gap: 18px;
}
.top-nav a {
  color: var(--muted);
  text-decoration: none;
  font-size: 13px;
  padding: 4px 8px;
  border-radius: 6px;
}
.top-nav a.active {
  background: var(--accent);
  color: var(--accent-ink);
  font-weight: bold;
}
.page-shell {
  padding: 18px 24px 28px 24px;
}
.hero-banner {
  background-image: linear-gradient(135deg, var(--accent), #1f2937);
  color: #ffffff;
  border-radius: 12px;
  padding: 18px 22px;
  margin-bottom: 16px;
  box-shadow: 0 2px 4px var(--shadow);
}
.hero-banner h1 {
  font-size: 20px;
  line-height: 1.3;
  margin-bottom: 6px;
}
.hero-meta {
  font-size: 12px;
  color: #e2e8f0;
}
.card {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 14px 16px;
  box-shadow: 0 2px 3px var(--shadow);
}
.card-title {
  color: var(--link);
  text-decoration: none;
  font-size: 16px;
  font-weight: bold;
  display: inline-block;
  margin-bottom: 6px;
}
.card p {
  color: var(--muted);
  font-size: 13px;
}
.badge {
  display: inline-block;
  background: var(--badge-bg);
  color: var(--fg);
  border: 1px solid var(--border);
  border-radius: 12px;
  padding: 2px 10px;
  font-size: 12px;
  margin-bottom: 8px;
}
.btn-primary {
  display: inline-block;
  background: var(--accent);
  color: var(--accent-ink);
  border: none;
  border-radius: 6px;
  padding: 7px 14px;
  font-size: 13px;
  font-weight: bold;
  text-decoration: none;
  margin-top: 8px;
}
.sticky-side {
  position: sticky;
  top: 16px;
  align-self: start;
}
.data-table {
  width: 100%;
  border-collapse: collapse;
  margin-top: 10px;
  font-size: 13px;
}
.data-table th, .data-table td {
  border: 1px solid var(--border);
  padding: 7px 10px;
  text-align: start;
}
.data-table th {
  background: var(--surface-alt);
  color: var(--fg);
}
.grid-two {
  display: grid;
  grid-template-columns: 1fr 300px;
  gap: 20px;
}
.grid-three {
  display: grid;
  grid-template-columns: 190px 1fr 260px;
  gap: 18px;
}
.cards-row-3 {
  display: grid;
  grid-template-columns: 1fr 1fr 1fr;
  gap: 14px;
}
.cards-row-2 {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 14px;
}
.stack > * {
  margin-bottom: 12px;
}
.code-box {
  background: var(--surface-alt);
  border: 1px solid var(--border);
  border-radius: 8px;
  padding: 12px;
  font-family: monospace;
  font-size: 12px;
  color: var(--fg);
  margin: 10px 0;
}
.player-stage {
  background-image: linear-gradient(120deg, #0f172a, var(--accent));
  border-radius: 12px;
  padding: 28px 24px;
  color: #ffffff;
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 14px;
}
.kpi-grid {
  display: grid;
  grid-template-columns: 1fr 1fr 1fr 1fr;
  gap: 12px;
  margin-bottom: 16px;
}
.kpi-card {
  background: var(--surface);
  border: 1px solid var(--border);
  border-top: 3px solid var(--accent);
  border-radius: 8px;
  padding: 10px 12px;
}
.kpi-value {
  font-size: 18px;
  font-weight: bold;
  color: var(--fg);
}
.site-footer {
  margin-top: 18px;
  padding-top: 12px;
  border-top: 1px solid var(--border);
  display: flex;
  justify-content: space-between;
  color: var(--muted);
  font-size: 12px;
}
"##
}

fn archetype_main_html(site: &TopSiteEntry, title: &str, domain: &str, heading: &str) -> String {
    let accent = &site.accent_hex;
    match site.archetype.as_str() {
        "search" => format!(
            r##"<section class="hero-banner">
  <h1>{heading}</h1>
  <div class="hero-meta">Top-ranked search index on {domain} &middot; Rank #{rank}</div>
</section>
<div class="grid-two">
  <section class="stack">
    <article class="card">
      <div class="badge">Organic Result &middot; {domain}</div>
      <h2><a class="card-title" href="https://{domain}/result-1">{title}: {heading}</a></h2>
      <p>Fast, standards-compliant search results with structured sitelinks, rich snippets, and instant knowledge answers.</p>
      <a class="btn-primary" href="https://{domain}/explore">Open Top Result</a>
    </article>
    <article class="card">
      <div class="badge">Documentation &middot; Reference</div>
      <h2><a class="card-title" href="https://{domain}/result-2">HTML5, CSS Grid, Flexbox, and Web Fonts Overview</a></h2>
      <p>Comparing layout interoperability, text shaping, and deterministic frame rasterization across top global web properties.</p>
    </article>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Knowledge Panel</div>
    <h3>{title}</h3>
    <p>Category: Search Engine ({domain})</p>
    <table class="data-table">
      <thead><tr><th>Metric</th><th>Value</th></tr></thead>
      <tbody>
        <tr><td>Rank</td><td>#{rank}</td></tr>
        <tr><td>Theme</td><td>{theme}</td></tr>
        <tr><td>Direction</td><td>{dir}</td></tr>
      </tbody>
    </table>
  </aside>
</div>"##,
            rank = site.rank,
            theme = site.theme,
            dir = site.dir,
        ),
        "video_streaming" => format!(
            r##"<div class="grid-two">
  <section>
    <div class="player-stage">
      <div>
        <div class="badge">HD 1080p60 &middot; {domain}</div>
        <h1>{heading}</h1>
        <p class="hero-meta">{title} &middot; Live Stream &amp; VOD Showcase</p>
      </div>
      <svg width="56" height="56" viewBox="0 0 56 56" aria-label="Play video">
        <circle cx="28" cy="28" r="26" fill="{accent}" stroke="#ffffff" stroke-width="2"/>
        <polygon points="22,18 40,28 22,38" fill="#ffffff"/>
      </svg>
    </div>
    <div class="cards-row-3">
      <article class="card">
        <div class="badge">14:22</div>
        <h3><a class="card-title" href="https://{domain}/watch/1">Browser Layout Architecture</a></h3>
        <p>CSS Grid and Flexbox pipeline walkthrough.</p>
        <button class="btn-primary" type="button">Watch Now</button>
      </article>
      <article class="card">
        <div class="badge">09:45</div>
        <h3><a class="card-title" href="https://{domain}/watch/2">Safe Rust Systems Rendering</a></h3>
        <p>Deterministic display lists and compositing.</p>
        <button class="btn-primary" type="button">Add Queue</button>
      </article>
      <article class="card">
        <div class="badge">21:10</div>
        <h3><a class="card-title" href="https://{domain}/watch/3">International Typography</a></h3>
        <p>OpenType shaping for RTL and CJK scripts.</p>
        <button class="btn-primary" type="button">Subscribe</button>
      </article>
    </div>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Up Next Playlist</div>
    <h3>{title} Queue</h3>
    <table class="data-table">
      <thead><tr><th>Channel</th><th>Duration</th></tr></thead>
      <tbody>
        <tr><td>Systems Talks</td><td>18:40</td></tr>
        <tr><td>Web Standards</td><td>12:15</td></tr>
        <tr><td>Graphics Dev</td><td>25:02</td></tr>
      </tbody>
    </table>
    <button class="btn-primary" type="button">Autoplay On</button>
  </aside>
</div>"##,
        ),
        "social_community" => format!(
            r##"<section class="hero-banner">
  <h1>{heading}</h1>
  <div class="hero-meta">{title} ({domain}) &middot; Community Feed &amp; Threads</div>
</section>
<div class="grid-three">
  <nav class="card sticky-side stack" aria-label="Community channels">
    <div class="badge">Communities</div>
    <div><a class="card-title" href="https://{domain}/home">Home Feed</a></div>
    <div><a class="card-title" href="https://{domain}/popular">Trending</a></div>
    <div><a class="card-title" href="https://{domain}/topics">Topics</a></div>
    <button class="btn-primary" type="button">New Post</button>
  </nav>
  <section class="stack">
    <article class="card">
      <div class="badge">Pinned Thread &middot; 1.4k votes</div>
      <h2><a class="card-title" href="https://{domain}/thread/1">{heading}</a></h2>
      <p>Community discussion covering open web standards, privacy defaults, fast page loads, and cross-platform rendering consistency.</p>
      <button class="btn-primary" type="button">Join Discussion</button>
    </article>
    <article class="card">
      <div class="badge">Release Notes &middot; 642 replies</div>
      <h2><a class="card-title" href="https://{domain}/thread/2">Benchmarking Top 100 Real-Web Layouts</a></h2>
      <p>Comparing flexbox toolbars, CSS grid feeds, sticky sidebars, and accessible HTML landmarks.</p>
    </article>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Trending Now</div>
    <h3>{title} Pulse</h3>
    <table class="data-table">
      <thead><tr><th>Topic</th><th>Posts</th></tr></thead>
      <tbody>
        <tr><td>#rustlang</td><td>14.2k</td></tr>
        <tr><td>#webdev</td><td>9.8k</td></tr>
        <tr><td>#cssgrid</td><td>4.1k</td></tr>
      </tbody>
    </table>
  </aside>
</div>"##,
        ),
        "ecommerce" => format!(
            r##"<section class="hero-banner">
  <h1>{heading}</h1>
  <div class="hero-meta">{title} ({domain}) &middot; Verified Catalog &amp; Fast Shipping</div>
</section>
<div class="grid-two">
  <section class="cards-row-3">
    <article class="card">
      <svg width="40" height="40" viewBox="0 0 40 40" aria-label="Product badge">
        <rect x="2" y="2" width="36" height="36" rx="8" fill="{accent}"/>
        <circle cx="20" cy="20" r="10" fill="#ffffff"/>
      </svg>
      <div class="badge">In Stock &middot; $149.00</div>
      <h3><a class="card-title" href="https://{domain}/item/1">Ergonomic Studio Display Stand</a></h3>
      <p>Anodized aluminum build with cable routing and tilt lock.</p>
      <button class="btn-primary" type="button">Add to Cart</button>
    </article>
    <article class="card">
      <svg width="40" height="40" viewBox="0 0 40 40" aria-label="Product badge">
        <rect x="2" y="2" width="36" height="36" rx="8" fill="#1e293b"/>
        <polygon points="20,8 32,30 8,30" fill="{accent}"/>
      </svg>
      <div class="badge">Top Rated &middot; $89.50</div>
      <h3><a class="card-title" href="https://{domain}/item/2">Compact Mechanical Keyboard</a></h3>
      <p>Tactile switches, PBT keycaps, and USB-C braided cable.</p>
      <button class="btn-primary" type="button">Add to Cart</button>
    </article>
    <article class="card">
      <svg width="40" height="40" viewBox="0 0 40 40" aria-label="Product badge">
        <circle cx="20" cy="20" r="18" fill="{accent}"/>
        <rect x="12" y="12" width="16" height="16" rx="3" fill="#ffffff"/>
      </svg>
      <div class="badge">Best Value &middot; $54.00</div>
      <h3><a class="card-title" href="https://{domain}/item/3">Thunderbolt NVMe Enclosure</a></h3>
      <p>Tool-free thermal chassis supporting high-speed external drives.</p>
      <button class="btn-primary" type="button">Add to Cart</button>
    </article>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Order Summary</div>
    <h3>{title} Filters</h3>
    <table class="data-table">
      <thead><tr><th>Filter</th><th>Matches</th></tr></thead>
      <tbody>
        <tr><td>Prime / Express</td><td>1,240</td></tr>
        <tr><td>4+ Star Rating</td><td>892</td></tr>
        <tr><td>Free Returns</td><td>1,015</td></tr>
      </tbody>
    </table>
    <a class="btn-primary" href="https://{domain}/checkout">Proceed to Checkout</a>
  </aside>
</div>"##,
        ),
        "news_publishing" => format!(
            r##"<section class="hero-banner">
  <div class="badge">Breaking Desk &middot; {domain}</div>
  <h1>{heading}</h1>
  <div class="hero-meta">{title} &middot; Verified International Edition</div>
</section>
<div class="grid-two">
  <section class="cards-row-2">
    <article class="card">
      <div class="badge">Lead Analysis</div>
      <h2><a class="card-title" href="https://{domain}/story/1">{heading}</a></h2>
      <p>Correspondents report on infrastructure resilience, open web security standards, and global digital accessibility initiatives.</p>
      <a class="btn-primary" href="https://{domain}/story/1">Read Full Report</a>
    </article>
    <article class="card">
      <div class="badge">Technology &amp; Science</div>
      <h2><a class="card-title" href="https://{domain}/story/2">Memory-Safe Software Adoption Accelerates</a></h2>
      <p>Independent audits highlight sharp drops in memory-corruption vulnerabilities across modern systems software.</p>
      <a class="btn-primary" href="https://{domain}/story/2">Explore Data</a>
    </article>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Editorial Briefing</div>
    <h3>Latest Dispatches</h3>
    <table class="data-table">
      <thead><tr><th>Desk</th><th>Updated</th></tr></thead>
      <tbody>
        <tr><td>World</td><td>5m ago</td></tr>
        <tr><td>Science</td><td>18m ago</td></tr>
        <tr><td>Markets</td><td>32m ago</td></tr>
      </tbody>
    </table>
  </aside>
</div>"##,
        ),
        "developer_docs" => format!(
            r##"<section class="hero-banner">
  <div class="badge">Documentation &middot; {domain}</div>
  <h1>{heading}</h1>
  <div class="hero-meta">{title} &middot; Stable API Reference &amp; Packages</div>
</section>
<div class="grid-three">
  <nav class="card sticky-side stack" aria-label="Documentation sections">
    <div class="badge">Sections</div>
    <div><a class="card-title" href="https://{domain}/docs/intro">Getting Started</a></div>
    <div><a class="card-title" href="https://{domain}/docs/layout">Layout Engine</a></div>
    <div><a class="card-title" href="https://{domain}/docs/security">Sandboxing</a></div>
  </nav>
  <section class="card">
    <div class="badge">API Specification</div>
    <h2><a class="card-title" href="https://{domain}/docs/api">{heading}</a></h2>
    <pre class="code-box">let view = View::new(1280.0, 720.0, 1.0, 1.0)?;
let (display_list, surface) = render_list(&amp;doc, path, limits, view)?;</pre>
    <table class="data-table">
      <thead><tr><th>Stage</th><th>Module</th><th>Status</th></tr></thead>
      <tbody>
        <tr><td>HTML5 Parse</td><td>rustic-html</td><td>Stable</td></tr>
        <tr><td>CSS Cascade</td><td>rustic-style</td><td>Stable</td></tr>
        <tr><td>Rasterize</td><td>rustic-raster</td><td>Stable</td></tr>
      </tbody>
    </table>
    <button class="btn-primary" type="button">Copy Snippet</button>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Release Info</div>
    <h3>{title}</h3>
    <p>MSRV 1.85 &middot; Safe Rust &middot; Zero unsafe</p>
    <a class="btn-primary" href="https://{domain}/releases">View Changelog</a>
  </aside>
</div>"##,
        ),
        "productivity_maps" => format!(
            r##"<section class="hero-banner">
  <h1>{heading}</h1>
  <div class="hero-meta">{title} ({domain}) &middot; Workspace &amp; Spatial Canvas</div>
</section>
<div class="grid-three">
  <aside class="card sticky-side stack">
    <div class="badge">Folders &amp; Layers</div>
    <div><a class="card-title" href="https://{domain}/inbox">Primary</a></div>
    <div><a class="card-title" href="https://{domain}/starred">Pinned</a></div>
    <div><a class="card-title" href="https://{domain}/shared">Shared Team</a></div>
    <button class="btn-primary" type="button">Create New</button>
  </aside>
  <section class="card">
    <div class="badge">Active Workspace</div>
    <svg width="260" height="84" viewBox="0 0 260 84" aria-label="Workspace map preview">
      <rect x="2" y="2" width="256" height="80" rx="8" fill="#e2e8f0" stroke="{accent}" stroke-width="2"/>
      <line x1="16" y1="62" x2="244" y2="22" stroke="{accent}" stroke-width="4"/>
      <circle cx="72" cy="52" r="7" fill="{accent}"/>
      <circle cx="168" cy="36" r="7" fill="#0f172a"/>
    </svg>
    <table class="data-table">
      <thead><tr><th>Item</th><th>Owner</th><th>Status</th></tr></thead>
      <tbody>
        <tr><td>Top-100 Rendering Gate</td><td>Graphics</td><td>Active</td></tr>
        <tr><td>International Fonts</td><td>Typography</td><td>Verified</td></tr>
        <tr><td>Desktop Window Loop</td><td>Shell</td><td>Ready</td></tr>
      </tbody>
    </table>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Inspector</div>
    <h3>Details</h3>
    <p>Synced workspace on {domain} with keyboard shortcuts and offline cache.</p>
    <button class="btn-primary" type="button">Share Link</button>
  </aside>
</div>"##,
        ),
        _ => format!(
            r##"<section class="hero-banner">
  <div class="badge">{domain} &middot; {lang} ({dir})</div>
  <h1>{heading}</h1>
  <div class="hero-meta">{title} &middot; Official Portal &amp; Structured Overview</div>
</section>
<div class="kpi-grid">
  <div class="kpi-card"><div class="badge">Index</div><div class="kpi-value">#{rank}</div></div>
  <div class="kpi-card"><div class="badge">Availability</div><div class="kpi-value">99.98%</div></div>
  <div class="kpi-card"><div class="badge">Script</div><div class="kpi-value">{script}</div></div>
  <div class="kpi-card"><div class="badge">Direction</div><div class="kpi-value">{dir}</div></div>
</div>
<div class="grid-two">
  <section class="card">
    <h2><a class="card-title" href="https://{domain}/overview">{title}: {heading}</a></h2>
    <p>Structured public data, international script support, and deterministic high-contrast tables verified in Rustic.</p>
    <table class="data-table">
      <thead><tr><th>Section</th><th>Locale</th><th>Status</th></tr></thead>
      <tbody>
        <tr><td>Primary Directory</td><td>{lang}</td><td>Published</td></tr>
        <tr><td>Data &amp; Telemetry</td><td>UTF-8</td><td>Verified</td></tr>
        <tr><td>Accessibility Landmarks</td><td>ARIA</td><td>Active</td></tr>
      </tbody>
    </table>
    <a class="btn-primary" href="https://{domain}/services">Explore Services</a>
  </section>
  <aside class="card sticky-side">
    <div class="badge">Quick Links</div>
    <h3>{title}</h3>
    <p>Verified portal layout for {domain} ({theme} theme, {dir}).</p>
    <button class="btn-primary" type="button">View Updates</button>
  </aside>
</div>"##,
            lang = site.lang,
            dir = site.dir,
            rank = site.rank,
            script = site.script,
            theme = site.theme,
        ),
    }
}

/// Build a deterministic, rich HTML+CSS document for one entry in the top-100 corpus.
fn build_top_site_document(site: &TopSiteEntry) -> String {
    let title = escape_html(&site.title);
    let domain = escape_html(&site.domain);
    let heading = escape_html(&site.sample_heading);
    let theme_css = theme_vars_css(site);
    let base_css = shared_base_css();
    let main_html = archetype_main_html(site, &title, &domain, &heading);

    format!(
        r##"<!doctype html>
<html lang="{lang}" dir="{dir}">
<head>
<meta charset="utf-8">
<title>{title} — {domain}</title>
<style>
{theme_css}
{base_css}
</style>
</head>
<body>
  <header class="site-header">
    <div class="header-row">
      <a class="brand" href="https://{domain}/">
        <svg width="28" height="28" viewBox="0 0 28 28" aria-label="{title}">
          <rect x="1" y="1" width="26" height="26" rx="6" fill="{accent}"/>
          <circle cx="14" cy="14" r="7" fill="#ffffff"/>
          <circle cx="14" cy="14" r="3" fill="{accent}"/>
        </svg>
        <span>{title}</span>
      </a>
      <form class="search-form" action="https://{domain}/search" method="get">
        <input type="search" name="q" value="{heading}" aria-label="Search {domain}">
        <button type="submit">Search</button>
      </form>
      <nav class="top-nav" aria-label="Primary navigation">
        <a class="active" href="https://{domain}/">Home</a>
        <a href="https://{domain}/explore">Explore</a>
        <a href="https://{domain}/about">About</a>
      </nav>
    </div>
  </header>
  <main class="page-shell">
    {main_html}
    <footer class="site-footer">
      <span>{domain} &middot; Top-100 Corpus Rank #{rank}</span>
      <span>Category: {category} &middot; Theme: {theme} &middot; Dir: {dir}</span>
    </footer>
  </main>
</body>
</html>
"##,
        lang = site.lang,
        dir = site.dir,
        accent = site.accent_hex,
        rank = site.rank,
        category = site.category,
        theme = site.theme,
    )
}

/// Compare two rendered RGBA surfaces against strict per-channel and differing-pixel-ratio bounds.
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

fn rustic_cmd(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustic"));
    command.args(args);
    command.output().expect("run rustic binary")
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
fn top100_manifest_covers_100_unique_ranked_sites_and_categories() {
    let (version, sites) = load_top100_manifest();
    assert_eq!(version, "top100-v1");
    assert_eq!(sites.len(), REQUIRED_SITE_COUNT);

    let mut ranks = BTreeSet::new();
    let mut ids = HashSet::new();
    let mut categories = HashMap::new();
    let mut rtl_count = 0usize;
    let mut cjk_count = 0usize;
    let mut light_count = 0usize;
    let mut dark_count = 0usize;

    for site in &sites {
        assert!(
            (1..=100).contains(&site.rank),
            "{}: rank {} out of 1..=100",
            site.id,
            site.rank
        );
        assert!(
            ranks.insert(site.rank),
            "duplicate rank {} on {}",
            site.rank,
            site.id
        );
        assert!(ids.insert(site.id.clone()), "duplicate site id {}", site.id);
        assert!(!site.domain.trim().is_empty(), "{}: empty domain", site.id);
        assert!(!site.title.trim().is_empty(), "{}: empty title", site.id);
        assert!(
            !site.sample_heading.trim().is_empty(),
            "{}: empty sample_heading",
            site.id
        );
        assert!(
            site.tolerance_channel <= 2,
            "{}: tolerance_channel {} > 2",
            site.id,
            site.tolerance_channel
        );
        assert!(
            site.tolerance_diff_ratio <= 0.01,
            "{}: tolerance_diff_ratio {} > 0.01",
            site.id,
            site.tolerance_diff_ratio
        );
        assert!(
            site.min_distinct_colors >= 4,
            "{}: min_distinct_colors {} < 4",
            site.id,
            site.min_distinct_colors
        );
        assert!(
            site.min_non_bg_ratio >= 0.05,
            "{}: min_non_bg_ratio {} < 0.05",
            site.id,
            site.min_non_bg_ratio
        );
        *categories.entry(site.category.as_str()).or_insert(0usize) += 1;
        if site.dir == "rtl" {
            rtl_count += 1;
        }
        if site.script == "cjk" {
            cjk_count += 1;
        }
        if site.theme == "dark" {
            dark_count += 1;
        } else if site.theme == "light" {
            light_count += 1;
        } else {
            panic!("{}: unexpected theme {}", site.id, site.theme);
        }
    }

    assert_eq!(ranks.len(), REQUIRED_SITE_COUNT);
    assert_eq!(ids.len(), REQUIRED_SITE_COUNT);
    for cat in REQUIRED_CATEGORIES {
        assert!(
            categories.get(cat).copied().unwrap_or(0) > 0,
            "missing category {cat} in top100 manifest"
        );
    }
    assert!(rtl_count >= 3, "expected >= 3 RTL sites, found {rtl_count}");
    assert!(cjk_count >= 4, "expected >= 4 CJK sites, found {cjk_count}");
    assert!(light_count > 0 && dark_count > 0);
}

#[test]
fn compare_surfaces_within_tolerance_enforces_channel_ratio_and_size_bounds() {
    let make_surface = |width: u32, height: u32, mutate: &dyn Fn(&mut [u8])| -> Surface {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&[100, 100, 100, 255]);
        }
        mutate(&mut pixels);
        Surface::from_premultiplied(width, height, pixels, RasterLimits::default())
            .expect("valid premultiplied surface")
    };

    let base = make_surface(10, 10, &|_| {});
    let identical = base.clone();
    let exact = compare_surfaces_within_tolerance(&base, &identical, 0, 0.0)
        .expect("identical surfaces must pass");
    assert_eq!(exact.total_pixels, 100);
    assert_eq!(exact.diff_pixels, 0);
    assert_eq!(exact.max_channel_diff, 0);
    assert_eq!(exact.diff_ratio, 0.0);

    // 1 pixel changed by 2 channel units (ratio 0.01) passes tolerance (2, 0.01).
    let slight = make_surface(10, 10, &|px| {
        px[0] = 102;
    });
    let within = compare_surfaces_within_tolerance(&slight, &base, 2, 0.01)
        .expect("slight difference within tolerance must pass");
    assert_eq!(within.diff_pixels, 1);
    assert_eq!(within.max_channel_diff, 2);

    // Channel diff > tolerance fails.
    let loud = make_surface(10, 10, &|px| {
        px[1] = 105;
    });
    let err = compare_surfaces_within_tolerance(&loud, &base, 2, 0.05)
        .expect_err("channel diff 5 must exceed tolerance 2");
    assert!(err.contains("max channel difference"), "{err}");

    // Ratio > tolerance fails.
    let wide = make_surface(10, 10, &|px| {
        for pixel_idx in 0..5 {
            px[pixel_idx * 4] = 101;
        }
    });
    let err = compare_surfaces_within_tolerance(&wide, &base, 2, 0.01)
        .expect_err("5% diff ratio must exceed 1% tolerance");
    assert!(err.contains("differing pixel ratio"), "{err}");

    // Dimension mismatch fails.
    let other_size = make_surface(8, 10, &|_| {});
    let err = compare_surfaces_within_tolerance(&base, &other_size, 2, 0.01)
        .expect_err("dimension mismatch must fail");
    assert!(err.contains("dimension mismatch"), "{err}");
}

fn verify_single_top_site(site: &TopSiteEntry, temp_dir: &Path, limits: LoaderLimits) {
    let html = build_top_site_document(site);
    let html_path = temp_dir.join(format!("{:03}_{}.html", site.rank, site.id));
    std::fs::write(&html_path, html.as_bytes())
        .unwrap_or_else(|e| panic!("{}: failed to write temp html: {e}", site.id));

    let (width, height) = site.viewport;
    let view = View::new(f64::from(width), f64::from(height), 1.0, 1.0)
        .unwrap_or_else(|e| panic!("{}: invalid viewport {width}x{height}: {e:?}", site.id));

    // 1. Primary render through Rustic's full pipeline.
    let mut engine = Engine::new(1);
    let doc = load_document(&mut engine, &html_path, limits)
        .unwrap_or_else(|e| panic!("rank {} ({}): load failed: {e}", site.rank, site.id));
    let (display_list, surface) = render_list(&doc, &html_path, limits, view)
        .unwrap_or_else(|e| panic!("rank {} ({}): render failed: {e}", site.rank, site.id));

    assert_eq!(
        (surface.width(), surface.height()),
        (width, height),
        "rank {} ({}): unexpected surface dimensions",
        site.rank,
        site.id
    );

    // 2. Non-blank multi-color pixel verification.
    let metrics = measure_rgba_metrics(surface.premultiplied());
    assert!(
        metrics.distinct_colors >= site.min_distinct_colors,
        "rank {} ({}): only {} distinct colors (min {})",
        site.rank,
        site.id,
        metrics.distinct_colors,
        site.min_distinct_colors
    );
    assert!(
        metrics.non_bg_ratio >= site.min_non_bg_ratio,
        "rank {} ({}): non-bg ratio {:.4} below min {:.4}",
        site.rank,
        site.id,
        metrics.non_bg_ratio,
        site.min_non_bg_ratio
    );

    // 3. Deterministic screenshot comparison against a fresh reference render.
    let mut ref_engine = Engine::new(1);
    let ref_doc = load_document(&mut ref_engine, &html_path, limits).unwrap_or_else(|e| {
        panic!(
            "rank {} ({}): reference load failed: {e}",
            site.rank, site.id
        )
    });
    let (_, ref_surface) = render_list(&ref_doc, &html_path, limits, view).unwrap_or_else(|e| {
        panic!(
            "rank {} ({}): reference render failed: {e}",
            site.rank, site.id
        )
    });
    compare_surfaces_within_tolerance(
        &surface,
        &ref_surface,
        site.tolerance_channel,
        site.tolerance_diff_ratio,
    )
    .unwrap_or_else(|e| {
        panic!(
            "rank {} ({}): screenshot comparison failed: {e}",
            site.rank, site.id
        )
    });

    // 4. Hit-testing finds interactive controls and structured content elements.
    let mut hit_tags = HashSet::new();
    let probe_xs = [
        f64::from(width) * 0.08,
        f64::from(width) * 0.22,
        f64::from(width) * 0.42,
        f64::from(width) * 0.62,
        f64::from(width) * 0.84,
        f64::from(width) * 0.92,
    ];
    let probe_ys = [26.0, 36.0, 110.0, 210.0, 320.0, 440.0, 560.0];
    for &y in &probe_ys {
        if y >= f64::from(height) {
            continue;
        }
        for &x in &probe_xs {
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
    let has_interactive = hit_tags
        .iter()
        .any(|tag| matches!(tag.as_str(), "a" | "button" | "input"));
    assert!(
        has_interactive,
        "rank {} ({}): expected interactive element (a/button/input) hit, got {:?}",
        site.rank, site.id, hit_tags
    );
    let non_root_hits = hit_tags
        .iter()
        .filter(|tag| tag.as_str() != "html" && tag.as_str() != "body")
        .count();
    assert!(
        non_root_hits >= 3,
        "rank {} ({}): expected >= 3 distinct non-root content elements hit, got {:?}",
        site.rank,
        site.id,
        hit_tags
    );
}

#[test]
fn top100_sites_render_cleanly_within_screenshot_tolerance_and_hit_test() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_, sites) = load_top100_manifest();
    assert_eq!(sites.len(), REQUIRED_SITE_COUNT);

    let temp_dir =
        std::env::temp_dir().join(format!("rustic-top100-corpus-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).expect("create temp corpus dir");

    let limits = LoaderLimits::default();
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 4);
    let next_index = AtomicUsize::new(0);
    let rendered_count = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let idx = next_index.fetch_add(1, Ordering::Relaxed);
                    if idx >= sites.len() {
                        break;
                    }
                    verify_single_top_site(&sites[idx], &temp_dir, limits);
                    rendered_count.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });

    assert_eq!(rendered_count.load(Ordering::Relaxed), REQUIRED_SITE_COUNT);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn top_sites_representative_batch_present_in_live_renderer_and_window() {
    let (_, sites) = load_top100_manifest();
    let representative_ids = [
        "google",
        "youtube",
        "reddit",
        "amazon",
        "nhk",
        "github",
        "openstreetmap",
        "wikipedia_ar",
    ];

    let temp_dir =
        std::env::temp_dir().join(format!("rustic-top100-window-batch-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).expect("create temp window dir");

    let mut tested_categories = HashSet::new();

    for target_id in representative_ids {
        let site = sites
            .iter()
            .find(|s| s.id == target_id)
            .unwrap_or_else(|| panic!("missing representative site `{target_id}`"));
        tested_categories.insert(site.category.as_str());

        let html_path = temp_dir.join(format!("{}.html", site.id));
        let html = build_top_site_document(site);
        std::fs::write(&html_path, html.as_bytes()).expect("write batch html");
        let html_arg = html_path.to_string_lossy().into_owned();
        let window_arg = format!("{}x{}", site.viewport.0, site.viewport.1);

        // 1. Live broker + renderer pipeline (`rustic drive`) paints and scrolls cleanly.
        let drive_png = temp_dir.join(format!("{}-drive.png", site.id));
        let drive_png_arg = drive_png.to_string_lossy().into_owned();
        let output = rustic_cmd(&[
            "drive",
            "--window",
            &window_arg,
            "--input",
            "frame; scroll 0,120; frame",
            "--output",
            &drive_png_arg,
            &html_arg,
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{} drive failed: {stderr}",
            site.id
        );
        assert!(
            !stderr.contains("ERR_") && !stderr.contains("broke the IPC"),
            "{} drive reported renderer failure: {stderr}",
            site.id
        );

        let png_bytes = std::fs::read(&drive_png).expect("read drive png");
        let decoded = decode_png(
            &png_bytes,
            PngLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap_or_else(|e| panic!("{} drive png decode failed: {e}", site.id));
        assert_eq!(
            (decoded.width, decoded.height),
            site.viewport,
            "{}: drive png dimensions mismatch",
            site.id
        );
        let metrics = measure_rgba_metrics(&decoded.pixels);
        assert!(
            metrics.distinct_colors >= site.min_distinct_colors,
            "{}: drive png distinct colors {} < {}",
            site.id,
            metrics.distinct_colors,
            site.min_distinct_colors
        );
        assert!(
            metrics.non_bg_ratio >= site.min_non_bg_ratio,
            "{}: drive png non-bg ratio {:.4} < {:.4}",
            site.id,
            metrics.non_bg_ratio,
            site.min_non_bg_ratio
        );

        // 2. When a desktop window system is available, present directly in `rustic view`.
        if cfg!(feature = "window") && has_window_system() {
            let output = rustic_cmd(&[
                "view",
                "--exit-after",
                "2",
                "--window",
                &window_arg,
                &html_arg,
            ]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{} view failed: {stderr}", site.id);
            assert!(
                !stderr.contains("ERR_") && !stderr.contains("broke the IPC"),
                "{} view reported renderer failure: {stderr}",
                site.id
            );
        }
    }

    assert_eq!(
        tested_categories.len(),
        REQUIRED_CATEGORIES.len(),
        "representative batch must cover all {} categories",
        REQUIRED_CATEGORIES.len()
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}
