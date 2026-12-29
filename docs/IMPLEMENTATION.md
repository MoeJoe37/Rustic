# Implementation progress

This ledger describes completed code, not a promise of web compatibility. The
[roadmap](ROADMAP.md) remains the full plan. Each finished unit is committed and
pushed with focused tests and updated contracts.

## How to read this ledger

Sections are in the order the work landed, except that the newest milestone's
sections sit near the top. A later section can supersede an earlier one's
"remaining" notes, so read a subsystem's sections in order, or start from its
guide ([URL](URL.md), [HTML](HTML.md), [tree construction](HTML_TREE.md),
[DOM](DOM.md), [CSS](CSS.md), [layout](LAYOUT.md), [text](TEXT.md),
[paint](PAINT.md), [JavaScript](JS.md), [scripted documents](SCRIPTING.md)),
which describes the current state in one place. What is next is in the
[roadmap queue](ROADMAP.md#18-current-implementation-queue), and the measured
status is the [progress summary](progress/summary.md).

## Live startup and workspace controls

Live HTTP(S) images discovered after parsing can now arrive after first
paint. The renderer checks up to four queued URLs per frame and collects
one available response through normal broker policy and snapshot limits.
Stylesheets remain ordered. Snapshot commands retain their synchronous
delivery path. The live loop yields between JS turns after 4 ms and asks
for another frame when the queue still has eligible work. Finishing the
last task at the budget boundary leaves the next timer deadline intact,
even on slow emulated CPUs. Equal-size canvas replacements
refresh pixels without invalidating geometry. Navigation and lifecycle
events separate batches of coalesced frames.

The [workspace controls](HARNESS.md#live-workspace-controls) use tab IDs,
workspace-filtered rows and backwards-compatible session metadata.
Regression coverage includes 30 tabs across three workspaces, canvas
replacement, barrier ordering and desktop sidebar input.

### Reproducing the local search journey

Build both binaries and run on a desktop display at scale 1.

```sh
cargo build --locked --release -p rustic-cli -p rustic-renderer
python3 tools/live_startup.py target/release/rustic --case slow --out target/search-slow
```

Use a fresh output directory for each run. The server is bound to
loopback and explicitly granted to fixture.test. The script checks the CSS
cascade, a visible input-handler color change, the edited query, result
navigation, Back and opening and closing a tab. The slow case delays an
offscreen image by ten seconds. The article request must precede its
response. Other cases include fast, failed, style and busy. The negative
control missing-handler must fail the color check.

`RUSTIC_PHASE_TIMING=1` emits numeric frame, layout reuse, long task
and presentation observations. The first submitted buffer can be an
intermediate frame. The shell also timestamps settled buffers, using
the frame numbers in the PNG filenames. The fixture checks the colors
corresponding to the values a, ab and a after typing and Backspace. Only
trials with all checks passing contribute samples. The window log contains
synthetic input and addresses. Keep it local.

For paired measurements run
`python3 tools/live_startup.py target/release/rustic --pairs 34 --out target/search-pairs`.
This alternates which condition runs first, saves per-run traces and
retains failures in trials.jsonl. First action measures shell initialization
to the settled buffer for the first letter, including earlier screenshot
encoding. Edit latency measures input dispatch to presentation of its
settled buffer before PNG encoding. The script reports nearest-rank p95
only after 100 verified edits per condition. These are diagnostics on a
scripted desktop. The timestamps do not measure physical display scanout.

Remaining work includes cross-process trace alignment, event-driven image
wakeups, off-thread decode, full load-event ordering coverage, animation
and scrolling equivalence tests, public-site comparisons, split panes and
packaged platform validation. Run controlled benchmarks independently
before applying performance thresholds.

### Progressive First Contentful Paint & Non-Blocking Subresource Loading (Phase 2)

- **Generalized resource polling (`crates/rustic-ipc`, `crates/rustic-cli`):** Added `RendererMessage::PollResource` / `BrokerMessage::ResourcePending` and `Session::resource_pending(url, kind)` so live renderers can check prefetched scripts, stylesheets, images, and fonts without blocking on slow transfers (`crates/rustic-ipc/tests/channel.rs`).
- **Parser-blocking script priority & progressive live FCP (`crates/rustic-cli/src/loader.rs`):** `ScriptRequests::complete_next` now prioritizes `ClassicScriptMode::Blocking` scripts whenever the HTML parser is blocked so slow earlier `async`/`defer` scripts never stall HTML parsing. For live network pages, once HTML parsing finishes and `<head>` stylesheets load, in-flight `defer`/`async`/module scripts no longer block Frame 1: `live_page_loading` paints styled hero content and accepts viewport scrolling immediately while pumping completed scripts on subsequent frames (`crates/rustic-cli/tests/live.rs::progressive_fcp_paints_and_scrolls_before_slow_defer_script_finishes`).
- **Non-blocking `font-display: swap` in live mode (`crates/rustic-cli/src/web_fonts.rs`, `stylesheets.rs`, `loader.rs`):** In live network pages, remote `@font-face` rules with `font-display: swap` whose downloads are still in flight defer into `AppliedLocalFiles::defer_font` so initial paint renders with fallback glyphs and swaps in the web font once `take_ready_font` collects it on a follow-up frame.

### Shared Caches, TTL DNS Cache & Pre-Warmed Spare Renderer (Phase 3)

- **Cross-navigation partitioned HTTP & CORS-preflight cache (`crates/rustic-net/src/fetch.rs`, `crates/rustic-cli/src/network.rs`):** Added `rustic_net::SharedCaches` and `Fetcher::with_shared_caches`, backed by `Arc<Mutex<HttpCache>>` and `Arc<Mutex<PreflightCache>>` with immediate streaming-body commit on stream completion. Non-private `rustic-cli` navigations attach a process-wide 64 MiB / 1024-entry `SharedCaches` while preserving top-level-site partition isolation; private profiles (`--private`) never share or write into it (`crates/rustic-net/tests/http_cache.rs::shared_caches_reuse_responses_across_fetchers_within_same_partition_only`, `crates/rustic-cli/tests/view.rs::shared_http_cache_and_warm_renderer_reuse_assets_across_navigations`).
- **TTL-bounded DNS cache (`crates/rustic-net/src/policy.rs`, `transport.rs`):** Added `cached_system_resolver` (256-entry bounded cache, 60 s positive TTL, 5 s negative TTL, `clear_dns_cache()`) and switched `Transport::new` to use it by default while keeping `NetworkPolicy::address`'s public-IP (`is_public`) check on every resolution (`crates/rustic-net/src/policy.rs::tests::cached_system_resolver_caches_and_clears`).
- **Pre-warmed spare sandboxed renderer with preloaded fonts (`crates/rustic-ipc/src/protocol.rs`, `crates/rustic-cli/src/{broker.rs, renderer.rs, view.rs}`):** Added `BrokerMessage::PreloadFonts` and `RendererMessage::FontsReady` (`crates/rustic-ipc/tests/channel.rs`) and a bounded single-slot `SPARE_RENDERER` pool enabled during interactive `view` sessions. While idle on a background thread, the spare sandboxed renderer completes process spawn, IPC handshake, and `configure_granted` font loading so `LivePage::start` hands off a lightweight `BrokerMessage::Start` with empty `fonts`/`families` without copying multi-megabyte font buffers over the IPC pipe on every navigation, and cleanly terminates any unused spare on exit.

### Event-Driven UI Loop, Single-Turn Input+Paint & Debounced Persistence (Phase 4)

- **Instant `EventLoopProxy` wakeup & exact deadlines (`crates/rustic-shell/src/{lib.rs, window.rs}`, `crates/rustic-cli/src/view.rs`):** Added `rustic_shell::Waker`, `Content::{set_waker, waker_driven, next_wake}`, and `ShellEvent::{AccessKit, Wake}` so `page_thread` wakes `winit` immediately (`< 0.1 ms`) whenever an `Event` arrives, replacing the blind 15 ms `POLL` loop with `ControlFlow::Wait` when idle and `ControlFlow::WaitUntil(next_wake)` for scheduled animation/debounce deadlines.
- **Single-turn coalesced `InputAndFrame` (`crates/rustic-ipc/src/protocol.rs`, `crates/rustic-cli/src/{broker.rs, loader.rs, view.rs}`):** Added `PageInput::InputAndFrame` (depth-1 validated, round-tripped in `crates/rustic-ipc/tests/channel.rs`), `LivePage::input_and_frame`, and `Job::InputAndFrame` so clicks and key presses on an already-live page dispatch input, drain microtasks/tasks, and paint the updated frame in a single worker/IPC round-trip instead of two.
- **Debounced scroll persistence & zero-copy strip cache (`crates/rustic-cli/src/{view.rs, chrome.rs}`):** Debounced scroll-only session writes (`SESSION_DEBOUNCE = 500 ms`, flushed in `poll()` and `Drop for ViewPage`) off the synchronous input path, and added `StripCache::paint_arc` storing `Arc<Surface>` so repeated toolbar cache hits return by `Arc::clone` with zero pixel copies (`crates/rustic-cli/src/view.rs::tests::phase4_waker_driven_scroll_debounce_and_zero_copy_strip_cache`).

### Scene Mode Dirty-Tile Patches, Viewport Culling & O(1) Focused Bounds (Phase 5)

- **Viewport-culled display list construction (`crates/rustic-paint/src/display.rs`, `crates/rustic-cli/src/loader.rs`):** Added `DisplayList::build_with_resources_culled` with an optional CSS `cull_rect` (viewport expanded by 256 px overscan) so non-transformed off-screen text runs and blocks without box-shadows skip glyph shaping and paint-command emission while preserving full hit-test regions.
- **Eliminated redundant `scene_lists` display-list builds (`crates/rustic-raster`, `crates/rustic-cli/src/loader.rs`):** Added `rustic_raster::viewport_surface_size` (removing a full-document throwaway `DisplayList::build` per frame in `scene_lists`), reused the unscrolled `probe` display list directly as `page` when `page_positions == unscrolled`, culled the viewport-space overlay build, and preserved `hit_list` in `LiveFrameCache` for fixed-header/scrolled pages.
- **Dirty-tile `PaintedSurface::Patches` in scene mode & O(1) focused editable bounds (`crates/rustic-cli/src/loader.rs`):** Added `diff_surface_patches` so scene-mode frames emit `PaintedSurface::Unchanged` or compact 256×256 tile `PaintedSurface::Patches` instead of multi-megabyte `PaintedSurface::Full` frames when fewer than half the pixels change, and replaced per-frame `tree_of_laidout` accessibility tree construction for focused `<input>`/`<textarea>` bounds with direct `focused_node_bounds` lookup (`crates/rustic-cli/src/loader.rs::tests::phase5_scene_patches_culling_and_focused_bounds`).

### O(1) `getElementById`, Parallel Tile Rasterization & Vectorized Window Blit (Phase 6)

- **O(1) `Document::get_element_by_id` index (`crates/rustic-dom/src/document.rs`, `crates/rustic-bindings/src/page/selectors.rs`):** Added a lazy `mutation_revision`-keyed `IdIndex` (`Mutex<Option<IdIndex>>`, preserving `Document: Send + Sync`) on `Document` so repeated `document.getElementById(...)` calls resolve in O(1) time while automatically invalidating on any DOM or attribute mutation and keeping exact first-in-tree-order semantics (`crates/rustic-dom/src/document.rs::id_index_tests::get_element_by_id_caches_first_tree_order_match_and_invalidates_on_mutation`).
- **Multi-threaded deterministic tile rasterization (`crates/rustic-raster/src/raster.rs`):** Parallelized independent 256×256 tile rasterization in `paint_region` across bounded `std::thread::scope` workers (up to 8 threads when ≥ 4 tiles and default work budget), preserving bit-for-bit identical pixel output and exact total work-limit enforcement.
- **Auto-vectorizable row-slice window presentation (`crates/rustic-shell/src/lib.rs`):** Replaced per-pixel bounds-checked loops in `present_over_white` and `present_with_sidebar` with tight row-slice `blit_row_over_white` loops with an opaque-alpha fast path (`a == 255`) and `.fill(...)` margin clears.

## Real-World Web Compatibility — Live-Site Sandbox Fixes (YouTube & 12-Site Matrix)

- **JS runtime (`crates/rustic-js`):** Raised `DEFAULT_HEAP_BYTES` to 512 MiB; implemented `UnaryOp::Delete` on `ExpressionKind::OptionalChain` (`delete a?.b`); added bounded call-stack frame recording (`Agent::error_stacks`, max 64 entries / 16 frames) surfaced by `Error.prototype.stack`; updated `Function.prototype.toString()` to emit `class { [native code] }` / `class Name { [native code] }` for ES6 class constructors so Polymer/YouTube `class` detection (`/\bclass\b/.test(class{}.toString())`) uses `Reflect.construct` instead of `F.apply`.
- **HTML preload, network & script loading (`crates/rustic-html`, `crates/rustic-cli`, `crates/rustic-bindings`, `crates/rustic-engine`):** Preserved `nonce` on `PreloadKind::Preload` for `<link rel="preload" as="script">`; retried blocked speculative preloads using the real script element's CSP nonce/policy without skipping real CSP blocks; raised shared session `TransportLimits::max_body_bytes` to at least 32 MiB when using default or larger document limits; added `FetchHost::fetch_script` (overridden on `SessionFetch` via `ResourceKind::Script { parser_inserted: false, .. }`) to route dynamic `<script src>` and dynamic `import()` through `script-src` / `'strict-dynamic'` semantics; wired `CookieHost` (`SessionCookies`) and `Profile::ephemeral` on scripted documents; raised browser-grade script/turn budgets and live timeout limits; restored `animated = limits.frames > 1 || limits.live` so `file://` Window WPT `automate` runs still use full `settle()`; added `ScriptedDocument::has_pending_animation_frames()` (delegating to `TaskQueue::has_frames`); updated `settle_bounded()` for `http`/`https` DevTools sessions with frame-paced `requestAnimationFrame` pumping via `pump_animation_frame()` (`MAX_TASKS_PER_SETTLE_FRAME = 64`, `MAX_REMOTE_SETTLE_FRAMES = 120`, `MAX_REMOTE_SETTLE_TURNS = 4096`, `MAX_REMOTE_SETTLE_WALL = 45 s`, `5 s` virtual timer budget, bounded `has_pending_compilations` wait) and post-settle `pump_animation_frame()`; raised per-turn layout flush budget (`MAX_LAYOUT_FLUSHES_PER_TURN = 64` in `crates/rustic-engine/src/layout_reads.rs`); and added opt-in `RUSTIC_PHASE_TIMING=1` diagnostics.
- **CSS, style, layout & paint (`crates/rustic-css`, `crates/rustic-style`, `crates/rustic-layout`, `crates/rustic-cli`):** Added `-webkit-mask` → `mask` shorthand expansion to `MaskImage` and `MaskMode` (fixing UnoCSS/Iconify `mask:` icons on `crates.io`); added CSS `mask-image` and `border-image-source` URL loading in `images::load_applied`; added bounded thread-local `StyleSheet` parse caching (16 entries / 16 MiB) for large default-limit sheets; added `@media (scripting: enabled) { noscript { display: none !important } }`; added `<svg width/height>` presentational attribute hints; rendered live typed `<textarea>` values; plumbed `adoptedStyleSheets` into the cascade; added 2-pass rarest-key rightmost-compound selector bucketing (`crates/rustic-style/src/rule_index.rs::RuleIndex`, reusing `bloom.rs` ASCII-case-folded FNV-1a hashes so Polymer/ShadyCSS `.style-scope` rules do not collapse into one bucket) wired into `CascadeCore::candidates_for_with_bloom`, accelerating `yt_home` `resources` 4.5× (`95.8 s` → `21.3 s`) and `settle` 11.3× per turn (`10.07 s` → `0.89 s`/turn).
- **DOM & Window compatibility (`crates/rustic-bindings`, `crates/rustic-dom`):** Added Window-only `browser_compat` APIs (kept isolated from workers): `Document.prototype.{title, head, scrollingElement, URL, documentURI, referrer, domain, dir, cookie, scripts, forms, images, links, anchors, getElementsByName, elementFromPoint, elementsFromPoint, adoptedStyleSheets, createAttribute}`, `ShadowRoot.prototype.{styleSheets, adoptedStyleSheets, elementFromPoint, elementsFromPoint}`, constructible `CSSStyleSheet` and `<style>`/`<link>` `.sheet`, `Attr` & live iterable `NamedNodeMap` (`Element.prototype.{attributes, hasAttributes, toggleAttribute, getAttributeNode, getAttributeNodeNS, setAttributeNode, setAttributeNodeNS, removeAttributeNode}`), `HTMLHyperlinkElementUtils` (`origin`, `protocol`, `username`, `password`, `host`, `hostname`, `port`, `pathname`, `search`, `hash`, `toString`) on `HTMLAnchorElement` and `HTMLAreaElement` with `page_base_url` fallback, `WheelEvent` (native `MouseEvent` subclass with `DOM_DELTA_*`), `ClipboardEvent`, `StorageEvent`, `BeforeUnloadEvent`, `SecurityPolicyViolationEvent`, `FormDataEvent`, `MouseEvent`/`KeyboardEvent` compat getters (`pageX`/`Y`, `screenX`/`Y`, `offsetX`/`Y`, `movementX`/`Y`, `which`, `relatedTarget`, `keyCode`, `charCode`, `getModifierState`), 25 `SVG*Element` interfaces extending `SVGElement`, `Element` box/scroll metrics, `HTMLElement.{dataset, innerText, hidden, offset*}`, `window.{visualViewport, screen, trustedTypes, Image, Option, XMLSerializer, MediaMetadata}`, `performance.timing`, and `navigator` extensions. Eliminated three O(N²) walks in `custom_elements.rs` (`defined_names` filter, `existing_wrapper` checks before `upgraded()`, and tracked `form_associated` node list). Added `MediaSource` support to `URL.createObjectURL` / `URL.revokeObjectURL` (`BlobEntry::{Blob, MediaSource}` in `blob_url.rs`, `media::is_media_source`) while keeping `blob:` fetches limited to `Blob` entries. Added `Document::set_mutation_journal_character_data` in `rustic-dom` and gated `characterData` cloning in `mutation_observer.rs` on whether any observer requested `characterData`, eliminating quadratic `journal_old_data()` cloning when parsing large inline scripts.
- **Live sandbox & WPT verification:** Verified 12-site matrix (`google.com`, `en.wikipedia.org`, `developer.mozilla.org`, `react.dev`, `crates.io`, `duckduckgo.com`, `news.ycombinator.com`, `rust-lang.org`, `bing.com`, `archive.org`, `bbc.com`, `example.com`) with `--system-fonts` inside `bwrap` (all `rc=0`, real `document.title`, crisp font shaping including Arabic/Chinese/Cyrillic, UnoCSS icons on `crates.io` fixed, live Google `<textarea>` typing and Wikipedia scrolling verified). On `youtube.com` (`yt_home`), clean split-process `automate` completes in **82.8–90.3 s** with **0 console errors**, consumes `getInitialData()`, fires all startup signals through `eocs`/`eosps`, removes `#home-page-skeleton`, mounts `<ytd-browse>` + `<ytd-rich-grid-renderer>` + `<video>`, and visibly renders the real YouTube header (logo, hamburger menu, search bar, voice icon, Sign in button) and the signed-out `"Try searching to get started"` card. On `yt_watch` (`77.5 s`), `URL.createObjectURL(MediaSource)` cleared the `"createObjectURL needs a Blob"` / `"Your browser can't play this video"` failure (now **1 console error**: `Uncaught (in promise) TypeError: invalid URL`), `imgLoaded` reached `1`, `textLen` rose to `971` (channel metadata, `"Subscribe"`, `"Up next"`), and the player renders Pause (`||`), the red scrub bar, buffered progress, `0:00 / 3:33`, CC, settings, theater, and fullscreen controls; remaining blockers under investigation are `yt_watch`'s `TypeError: invalid URL` / `ytd-watch-flexy` bootstrap, `yt_search` exceeding 180 s, and duplicate Sign in button styling on `yt_home`. Updated the pinned Window WPT baseline (+14 newly passing subtests across `Document-getElementById`, `MutationObserver-attributes`, `Node-isSameNode`, and `Range-*`, zero regressions).

## Real-World Web Compatibility (`webcompat-v1`) — W4 & W5: Media/MSE, Canvas/WebGL/WebGPU, Workers/Wasm, Live Zen Window, M10 Wiring & Hard-Site Gate (`25/25 = 100.00%`)

- **Workers, `BroadcastChannel` & WebAssembly streaming (`js.workers_and_wasm`):** Verified Dedicated `Worker` messaging, `BroadcastChannel`, `WebAssembly.instantiateStreaming`, and `WebAssembly.Memory.prototype.grow` (`crates/rustic-cli/tests/w4_webcompat.rs::w4_workers_broadcast_channel_and_wasm_streaming_and_memory_growth`).
- **Live `<video>` & `<audio>` (`media.video_pipeline`):** Added `crates/rustic-bindings/src/page/media_element.rs` implementing WHATWG HTML §4.8.11 `HTMLMediaElement`, `HTMLVideoElement`, `HTMLAudioElement`, and the global `Audio(src?)` constructor (`canPlayType`, `play`, `pause`, `load`, `currentTime`, `duration`, `volume`, `muted`, `playbackRate`, `readyState`, `networkState`, `buffered`, `videoWidth`/`videoHeight`, and lifecycle events) (`crates/rustic-cli/tests/w4_webcompat.rs::w4_html_media_element_video_audio_playback_events_and_canplaytype`).
- **Media Source Extensions & codecs (`media.mse_and_codecs`):** Expanded `crates/rustic-bindings/src/page/media.rs` (`is_supported_video_codec`, `is_supported_audio_codec`) with H.264 (`avc1`/`avc3`), AAC (`mp4a`), MP3, and Vorbis alongside VP9/AV1/Opus/FLAC, and verified `MediaSource`/`SourceBuffer` `appendBuffer`/`remove`/`endOfStream`, `rustic-codecs` ISO BMFF & WebM sniffing, and `AvSyncClock` (`crates/rustic-cli/tests/w4_webcompat.rs::w4_mse_sourcebuffer_append_evict_and_codecs_demux_sync`).
- **Canvas 2D, `OffscreenCanvas`, WebGL & WebGPU (`media.canvas_and_webgl`):** Verified `<canvas>` 2D backing-store pixel export to the compositor, `OffscreenCanvas`, WebGL 1/2 contexts, and `navigator.gpu` (`crates/rustic-cli/tests/w4_webcompat.rs::w4_canvas_2d_composited_pixels_offscreen_webgl_and_webgpu`).
- **Live Zen OLED Black/Light Desktop Window (`chrome.zen_live_window`):** Extended `crates/rustic-shell/src/{lib.rs,window.rs}` with `Input::SidebarClick`, `Content::sidebar_width`, `Content::sidebar`, and `present_with_sidebar` (compositing top strip + left vertical sidebar + page viewport with strict isolation), and wired `crates/rustic-cli/src/zen_shell.rs` (`render_live_sidebar_html`, `hit_test_live_sidebar`) into `crates/rustic-cli/src/view.rs` (`ViewPage`) with collapsible `248px`/`62px` sidebar, 5 workspaces, essential pins, open vertical tabs, `+ New Tab`, and Bookmarks/History/Downloads/Settings controls (`crates/rustic-cli/tests/w4_webcompat.rs::w4_zen_live_window_sidebar_workspaces_tabs_collapse_and_compositing`).
- **M10 Privacy Wiring & W5 Hard-Site / Soak Gate (`verify.hard_site_harness`, `verify.crash_and_perf_gate`):** Wired M10 `Sec-GPC: 1` default privacy headers in `crates/rustic-net/src/fetch.rs`, `Alt-Svc` persistence snapshot load/save (`TD-262`) across `Pool` / `Fetcher` / `storage.rs` / `network.rs`, `BounceTracker` top-level navigation redirect tracking and due-cookie clearance across `Fetcher`, `Navigation`, and `NetworkSession::save_cookies`, tracking click-ID parameter stripping in both `navigate_with_policy` and `navigate_request` in `crates/rustic-cli/src/network.rs`, `rustic verify-update` CLI verification in `crates/rustic-cli/src/lib.rs`, and `ScriptedDocument::set_privacy_settings` / `ClassicScriptLoad::set_privacy_settings` (`PrivacySettings::standard_privacy`) in `crates/rustic-engine` and `crates/rustic-cli/src/loader.rs`; verified all 6 hard-site archetypes (Google Search, YouTube Shadow DOM + MSE video, GitHub, Wikipedia, React/Next.js SPA, OAuth/SSO), M10 live wiring, and the bounded-memory zero-crash soak gate (`crates/rustic-cli/tests/w5_webcompat.rs`).

## Real-World Web Compatibility (`webcompat-v1`) — W3: Web Components, Shadow DOM and real-world JS runtime (`7/7 = 100%`, overall `70.36%`)

- **Real-time streaming, SSE (`EventSource`) & `navigator.sendBeacon` (`net.realtime_and_streaming`):** `crates/rustic-bindings/src/page/webcompat.rs` (`install_event_source`, `navigator_send_beacon`) implements WHATWG HTML §9.2 `EventSource` (`CONNECTING`/`OPEN`/`CLOSED`, `url`, `withCredentials`, `readyState`, `onopen`/`onmessage`/`onerror`, `close()`, SSE wire parser, `EventTarget` registration, backed by `FetchHost`) and W3C Beacon `navigator.sendBeacon(url, data?)` alongside `ReadableStream` fetch bodies and HTTP 206 Range requests (`crates/rustic-cli/tests/w3_webcompat.rs::w3_realtime_sse_beacon_streams_and_range`).
- **Custom Elements v1 & Shadow DOM v1 (`dom.web_components`):** Verified `customElements.define` / `whenDefined`, lifecycle callbacks (`connectedCallback`, `attributeChangedCallback`), `attachShadow`, `<slot>`, and `adoptedStyleSheets` (`crates/rustic-cli/tests/w3_webcompat.rs::w3_custom_elements_and_shadow_dom_v1`).
- **Live DOM Observers & `Range`/`Selection` (`dom.observers_and_mutations`):** Verified `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `PerformanceObserver`, and `Range`/`Selection` (`crates/rustic-cli/tests/w3_webcompat.rs::w3_mutation_resize_intersection_performance_and_range`).
- **Nested `<iframe>`s, `postMessage` & History API SPA routing (`dom.iframes_and_navigation`):** Verified `<iframe srcdoc>`, `window.postMessage`, `history.pushState`/`replaceState`, and `location` mutations (`crates/rustic-cli/tests/w3_webcompat.rs::w3_history_spa_routing_postmessage_and_iframes`).
- **ES2024+ runtime & `navigator.userAgent` parity (`js.es_next_and_perf`):** `crates/rustic-bindings/src/page/webcompat.rs` (`install_navigator_compat`) installs `Navigator.prototype` identity getters (`userAgent` matching `rustic_net::fetch::default_user_agent()`, `appName`, `appVersion`, `product`, `vendor`, `platform`, `language`, `languages`, `onLine`, `cookieEnabled`), and `crates/rustic-bindings/src/page/workers.rs` aligns `WorkerNavigator.userAgent` with `default_user_agent()`, alongside ES2024 `async`/`await`, `Proxy`, `WeakRef`, `Intl`, Unicode/lookbehind `RegExp`, and `structuredClone` (`crates/rustic-cli/tests/w3_webcompat.rs::w3_es2024_async_proxy_weakref_intl_regex_and_navigator`).
- **HTML event loop, timers, `AbortController` & `MessageChannel` (`js.event_loop_and_timers`):** Verified `queueMicrotask`, `setTimeout`, `requestAnimationFrame`, `requestIdleCallback`, `AbortController`, and `MessageChannel` (`crates/rustic-cli/tests/w3_webcompat.rs::w3_event_loop_microtasks_timers_abort_and_message_channel`).
- **`fetch()`, `XMLHttpRequest`, `URLPattern`, `TextEncoder` & `SubtleCrypto` (`js.fetch_xhr_and_storage`):** `crates/rustic-bindings/src/page/webcompat.rs` (`install_url_pattern`, `install_subtle_crypto`) adds WHATWG `URLPattern` (`.test()`/`.exec()` with `:name` capture groups, `*` wildcards, and `baseURL`) and `SubtleCrypto` (`crypto.subtle.digest("SHA-256", data)` backed by `rustic_net::crypto::sha256`), verified alongside `fetch()`, `XMLHttpRequest`, `TextEncoder`/`TextDecoder`, and `crypto.randomUUID` (`crates/rustic-cli/tests/w3_webcompat.rs::w3_fetch_xhr_urlpattern_textencoder_and_webcrypto`).

## Real-World Web Compatibility (`webcompat-v1`) — W2: Modern CSS layout, SVG and live input/scrolling (`5/5 = 100%`, overall `44.09%`)

- **Modern CSS cascade, `@supports`, `@container` & selectors (`css.cascade_and_selectors`):** `crates/rustic-style/src/sheet.rs` (`eval_supports_condition`) adds full CSS Conditional Rules Level 3/4 `@supports` evaluation (declaration checks, `selector(...)`, `not`/`and`/`or`, parenthesized conditions) for both top-level and CSS-nested rules; `crates/rustic-cli/src/loader.rs` (`block_layout`, `resolve_styles`) measures laid-out `@container` query containers and passes `ContainerSize` into `style_tree_with_sizes` / `style_tree_animated` alongside `@layer`, CSS Nesting (`&`), `:has()`, custom properties, and `clamp()` (`crates/rustic-cli/tests/w2_webcompat.rs::w2_css_cascade_layers_nesting_has_container_vars_and_math`).
- **Flexbox, CSS Grid, Subgrid & visual effects (`css.flex_grid_and_subgrid`, `css.visual_effects`):** End-to-end rendered pixel verification covers Flexbox `gap`/`aspect-ratio`, CSS Grid + `grid-template-columns: subgrid`, absolute positioning inside subgrids, linear gradients, opacity compositing, transforms, border-radius, box-shadow, and `z-index` stacking contexts (`crates/rustic-cli/tests/w2_webcompat.rs::w2_flex_grid_subgrid_aspect_ratio_and_positioning`, `w2_visual_effects_transforms_opacity_gradients_shadows_and_clip`).
- **Inline & external SVG icons (`css.svg_and_icons`):** End-to-end rendered pixel verification covers inline `<svg>` (`viewBox`, `<defs>`, `<path>`, `<use>`, `currentColor`) and external `data:image/svg+xml` `<img>` rendering (`crates/rustic-cli/tests/w2_webcompat.rs::w2_inline_and_external_svg_icons_viewbox_use_defs_and_currentcolor`).
- **Live pointer input, link navigation, OS cursors & nested scrolling (`chrome.input_and_scrolling`):** `crates/rustic-shell/src/lib.rs` and `crates/rustic-shell/src/window.rs` add `CursorShape` (`Default`/`Pointer`/`Text`), native `window.set_cursor`, `Input::PageMiddleClick`, and `Input::PageHover`; `crates/rustic-cli/src/loader.rs` (`resolve_link_href`, `scroll_nested_container`) wires live `<a href>` click navigation, Ctrl/Meta/Middle-click/`target="_blank"` new-tab opening, and nested `overflow: auto`/`scroll` container scrolling; `crates/rustic-cli/src/view.rs` routes middle-click, hover, and `Content::cursor()` (`crates/rustic-cli/tests/w2_webcompat.rs::w2_live_link_resolution_nested_scroll_and_cursor_shapes`).

## Real-World Web Compatibility (`webcompat-v1`) — W1: Networking, fonts, images and interactive forms (`6/6 = 100%`, overall `24.24%`)

- **Browser compatibility headers (`net.bot_and_ua_compat`):** `crates/rustic-net/src/fetch.rs` (`default_user_agent`, `DEFAULT_SEC_CH_UA`, `default_sec_ch_ua_platform`, `Fetcher::prepare_network`) sends a platform-aware desktop `User-Agent`, destination-aware `Accept` (`text/html,...,image/avif,image/webp`, `text/css`, `image/avif,image/webp,...`), `Upgrade-Insecure-Requests: 1` on navigations, `Accept-Language`, `Accept-Encoding`, `Sec-Fetch-*`, and `Sec-CH-UA*` on trustworthy URLs (`crates/rustic-cli/tests/w1_webcompat.rs::w1_bot_and_ua_compat_headers`).
- **HTTP compression, chunked transfer, Early Hints & redirects (`net.compression_and_chunked`):** `crates/rustic-net/src/coding.rs`, `crates/rustic-net/src/response.rs`, `crates/rustic-net/src/redirect.rs`, and `crates/rustic-net/src/webtransport.rs` (`parse_early_hints`) transparently decode `gzip`/`deflate`/`br`, chunked transfer with trailers, `103 Early Hints`, and `301`/`302`/`303`/`307`/`308` redirect chains (`crates/rustic-cli/tests/w1_webcompat.rs::w1_compression_chunked_early_hints_and_redirects`).
- **Persistent cookies & OAuth/SSO flows (`net.cookies_and_auth`):** `crates/rustic-cli/src/network.rs` persists cookies immediately after navigation commits (including intermediate redirect `Set-Cookie` hops) and exposes `navigate_request` for full `NavigationRequest` loads alongside `CookieJar` `SameSite`/`Secure`/`HttpOnly`/`__Host-`/`__Secure-`/CHIPS persistence (`crates/rustic-cli/tests/w1_webcompat.rs::w1_cookies_persist_across_redirects_and_restarts`).
- **System fonts & web fonts (`fonts.system_and_webfonts`):** `crates/rustic-cli/src/fonts.rs` (`should_use_system_fonts`) fixes bare desktop launches (`rustic.exe` with 0 arguments) and flagged `view` invocations to load OS system fonts by default; `crates/rustic-cli/src/web_fonts.rs` and `crates/rustic-cli/src/loader.rs` add `data:` URL `@font-face` decoding alongside WOFF2/TTF/OTF (`crates/rustic-cli/tests/w1_webcompat.rs::w1_system_fonts_bare_launch_and_view_flags`).
- **Modern images, `data:` URLs, ICO & CSS `background-image` (`fonts.modern_images`):** `crates/rustic-codecs/src/image.rs` and `crates/rustic-codecs/src/store.rs` add `ImageFormat::Ico` (PNG-in-ICO and 24/32-bit DIB BMP-in-ICO); `crates/rustic-cli/src/images.rs` and `crates/rustic-cli/src/loader.rs` decode `data:` URL `<img>` sources and load/paint CSS `background-image: url(...)` assets via `PaintResources::with_background_images` (`crates/rustic-cli/tests/w1_webcompat.rs::w1_data_url_ico_and_css_background_images`).
- **Interactive `<form>` submission (`dom.forms_and_inputs`):** `crates/rustic-bindings/src/page/events/forms.rs` populates `FormSubmission::enctype` and honors submitter `formmethod`/`formaction`/`formenctype` overrides; `crates/rustic-net/src/navigation.rs` (`NavigationRequest::form_submission_with_enctype`) encodes `application/x-www-form-urlencoded`, `multipart/form-data`, and `text/plain`; `crates/rustic-ipc/src/protocol.rs`, `crates/rustic-cli/src/loader.rs`, `crates/rustic-cli/src/broker.rs`, and `crates/rustic-cli/src/view.rs` wire validated form submissions directly into live tab navigation (`crates/rustic-cli/tests/w1_webcompat.rs::w1_interactive_form_submission_get_post_and_multipart`).

## Browser UI/UX (harness, `ui-v1`) — U4: Motion, reduced motion & design validation gate (`2/2 = 100%`, UI/UX `25/25 = 100%`)

- **Restrained motion & consistent interactive states (`polish.animations_and_states`):** `crates/rustic-harness/src/ui_quality.rs` implements `UiMotionSpec` enforcing §16 duration bounds (hover `100–150 ms`, menus `120–180 ms`, sidebar `180–240 ms`, workspaces `150–220 ms`), banning bounce/scaling/neon/flashing effects, collapsing every transition to `0 ms` / `"none"` under `prefers-reduced-motion`, and resolving consistent visual feedback via `resolve_interactive_state` across `Normal`, `Hover`, `Active`, `Focus`, `Selected`, `Disabled`, and `Loading` (`crates/rustic-harness/tests/u4_motion_and_validation_gate.rs`).
- **Automated Design Validation Checklist gate (`polish.restraint_audit`):** `crates/rustic-harness/src/ui_quality.rs` (`run_design_validation_gate`, `audit_html_restraint`) audits OLED `#000000` fidelity, `FollowSystem` default & live OS light/dark transitions, cross-surface palette contrast across all 11 `BrowserSurface`s, dominant desktop viewport proportions, restrained motion, keyboard accessibility, and strict visual restraint (zero gradients, glassmorphism, neon glows, or card clutter) across all 24 rendered Zen UI surfaces in `crates/rustic-cli/tests/u4_zen_design_validation_gate.rs`.

## Browser UI/UX (harness, `ui-v1`) — U3: Split view, context menus, previews, settings & responsive (`6/6 = 100%`)

- **Split View & responsive reorganization (`modes.split_view`, `modes.responsive`):** `crates/rustic-harness/src/ui_workspace_views.rs` implements `SplitViewState` (`SideBySide`, `Stacked`, `MultiPanel` up to 4 panes, `1 px` subtle dividers, clamped `200..=800` permille resizing, active pane highlight, minimal `SplitViewControl` actions, zero decorative webpage frames) and `ResponsiveLayoutPlan` (`LargeDesktop`, `Laptop` narrower sidebar + compact toolbar, `NarrowWindow` auto-collapsed sidebar + overflow controls keeping the address bar usable).
- **Unified context menus, lightweight tab preview & two-column Settings (`overlays.context_menus`, `overlays.tab_preview`, `settings.two_column_layout`, `settings.appearance_controls`):** `crates/rustic-harness/src/ui_workspace_views.rs` implements `build_zen_context_menu` across all 6 `UiMenuKind` surfaces (consistent `16 px` icons, subtle separators, right-aligned shortcuts), `TabPreviewPanel` (clamped compact floating preview with favicon, title, thumbnail, optional open/close controls, no heavy shadow), `SettingsViewState` (11 categories in left navigation + right content, no card clutter), and `AppearanceSettingsState` (dropdowns, accent selector, sliders, toggles and live `AppearancePreviewSnapshot`), rendered by `crates/rustic-cli/src/zen_shell.rs` (`crates/rustic-harness/tests/u3_split_menus_settings_responsive.rs`, `crates/rustic-cli/tests/u3_zen_overlays_and_settings.rs`).

## Browser UI/UX (harness, `ui-v1`) — U2: Vertical tabs, omnibox, compact mode & new tab (`7/7 = 100%`)

- **Essential tabs, vertical open tabs & compact bottom sidebar navigation (`sidebar.essential_tabs`, `sidebar.open_tabs`, `sidebar.bottom_controls`):** `crates/rustic-harness/src/ui_tabs_and_modes.rs` implements `EssentialTabsBar` (pinned frequent sites with favicon, optional title and notification badge), `VerticalTabList` (`VERTICAL_TAB_HEIGHT_PX = 40`, smart title truncation, hover/active close button, `Normal`/`Hovered`/`Active`/`Muted`/`Loading`/`Unresponsive` visual states, per-workspace filtering without per-tab border clutter), and `SidebarBottomControl` (`Bookmarks`, `History`, `Downloads`, `Extensions`, `Settings` with consistent line icons).
- **Cohesive grouped omnibox suggestions, Zen Compact Mode & minimalist new tab (`toolbar.suggestions`, `modes.compact_mode`, `newtab.composition`, `newtab.shortcuts_and_widgets`):** `crates/rustic-harness/src/ui_tabs_and_modes.rs` implements `AddressSuggestionDropdown` (single cohesive panel grouped by Search, History, Bookmarks, Open Tabs and Actions with keyboard navigation), `CompactModeState` (100% viewport with edge-approach floating sidebar/toolbar overlays), and `NewTabConfig` (`500–600 px` search width, 6–8 restrained shortcuts, optional widgets off by default); `crates/rustic-cli/src/zen_shell.rs` renders the full U2 Zen shell (`render_zen_shell_u2_html`) and minimalist OLED/Light new tab page (`render_new_tab_html`) with strict restraint (`crates/rustic-harness/tests/u2_tabs_omnibox_compact_newtab.rs`, `crates/rustic-cli/tests/u2_zen_views.rs`).

## Browser UI/UX (harness, `ui-v1`) — U1: Core shell, OLED theme & proportions (`10/10 = 100%`)

- **System-aware appearance & OLED/Light palettes (`tokens.*`):** `crates/rustic-harness/src/ui_theme.rs` implements `AppearanceMode` (`FollowSystem` default, `OledBlack`, `Dark`, `Light`), live `ThemeController` (switching OS dark -> true `#000000` OLED Black and OS light -> off-white `#FAFAFA` Light without restart or layout shift), `OLED_BLACK_PALETTE` / `LIGHT_PALETTE`, 11-surface `BrowserSurface` consistency checks, `AccentUsage` restraint policy, `UiTypography` (`Inter`/`Geist`/`SF Pro`/`Segoe UI Variable`), `UiIconSpec` (`16–20 px`), `spacing::SCALE` (`4/8/12/16/24/32 px`), and `UiRadii`.
- **Desktop proportions, collapsible vertical sidebar, workspaces, toolbar & address bar (`modes.desktop_proportions`, `sidebar.layout_and_collapse`, `sidebar.workspaces`, `toolbar.nav_controls`, `toolbar.address_bar`):** `crates/rustic-harness/src/ui_shell.rs` implements `DesktopLayoutMetrics`, `SidebarState` (`240–260 px` expanded, `58–68 px` collapsed with hover tooltips & independent tab scroll), `WorkspaceManager` (`Personal`, `Work`, `Development`, `Research`, `Entertainment`), `ToolbarState`, and `AddressBarState` (`40 px` height, `12 px` radius, security indicator, inline clear button while editing, bookmark toggle), rendered with strict restraint by `crates/rustic-cli/src/zen_shell.rs` (`crates/rustic-harness/tests/u1_core_shell_and_oled.rs`, `crates/rustic-cli/tests/u1_zen_shell_render.rs`).

## P3 Polish and release quality — Wave 4: Screen readers, crash reports, debt triage & soak stability (`access.screen_readers`, `stability.crash_reports`, `stability.debt`, `stability.soak` — P3 18/18 = 100%, Polish 61/61 = 100%)

- **Cross-platform screen-reader verification (`access.screen_readers`):** `crates/rustic-shell/src/screen_reader.rs` (`ScreenReaderTarget`, `ScreenReaderAuditReport`, `audit_window_tree`) audits the AccessKit `TreeUpdate` for NVDA/Narrator (Windows UIA), VoiceOver (macOS NSAccessibility), and Orca (Linux AT-SPI2), verifying strip-before-page reading order, labeled focusable strip controls, page landmarks, headings, live regions, and valid focus (`crates/rustic-shell/tests/p3_screen_readers.rs`).
- **User-reviewable crash reports (`stability.crash_reports`):** `crates/rustic-harness/src/crash_reports.rs` (`CrashReportStore`, `redact_crash_url`, `sanitize_backtrace`) captures bounded, PII-scrubbed crash reports in `PendingReview` with explicit opt-in send/dismiss/delete and text persistence; `crates/rustic-cli/src/crash_page.rs` (`render_crashes_page_html`) renders the accessible `rustic://crashes` review page.
- **Desktop 1.0 technical-debt triage (`stability.debt`):** Paid items `TD-302` and `TD-307` (alongside `TD-301`, `TD-305`, `TD-306`) are marked Paid in `docs/TECH_DEBT.md`, zero bad-debt rows remain open, and remaining deliberate M13 rows are triaged for post-1.0 releases (`tools/tests/test_debt_triage.py`).
- **Multi-pass site-corpus soak gate (`stability.soak`):** `crates/rustic-cli/tests/p3_stability_and_soak.rs` runs 30 full multi-era document sessions across all 10 `tests/corpus/eras/` pages (parse, CSS cascade, layout, paint, raster, a11y, scripted JS + DevTools) verifying zero panics, zero hangs, clean teardown, and bounded RSS growth.

## P3 Polish and release quality — Wave 3: Install & signed auto-update (`ship.linux`, `ship.windows`, `ship.macos`, `ship.auto_update`)

- **Linux packages (`ship.linux`):** `packaging/linux/org.rusticbrowser.Rustic.yml` (Flatpak), `org.rusticbrowser.Rustic.metainfo.xml` (AppStream 1.0), `build-deb.sh` (`.deb`), and `rustic.spec` (`.rpm`) bundle `rustic` with `assets/desktop/rustic.desktop` and `assets/icons/rustic.ico`.
- **Windows installer (`ship.windows`):** `packaging/windows/rustic.wxs` (WiX v4 MSI) and `packaging/windows/rustic.nsi` (NSIS) install `rustic.exe`, create Start Menu shortcuts, register `http`/`https` capabilities, and provide clean uninstall.
- **macOS signed & notarized app bundle (`ship.macos`):** `packaging/macos/Info.plist`, `entitlements.plist` (Hardened Runtime), and `bundle.sh` assemble `Rustic.app`, sign with `codesign --options runtime --timestamp`, notarize via `xcrun notarytool submit`, and staple (`tools/tests/test_packaging.py`).
- **Signed self-updater (`ship.auto_update`):** `crates/rustic-cli/src/updates.rs` adds `AutoUpdater`, `AutoUpdateConfig`, `AutoUpdateOutcome`, and `UpdateTransport` orchestrating scheduled HTTPS manifest checks, Ed25519 signature + expiry + anti-rollback verification, artifact download + SHA-256 verification, atomic binary replacement, and automatic rollback on smoke-check failure (`crates/rustic-cli/tests/p3_auto_update.rs`).

## P3 Polish and release quality — Wave 2: Speed & memory (`speed.strip`, `speed.page_load`, `speed.scroll`, `speed.memory`, TD-306 paid)

- **Strip 4 ms redraw budget (`speed.strip`, TD-306 paid):** `crates/rustic-cli/src/svg_image.rs` adds a bounded thread-local `SVG_ICON_CACHE` for small SVG icons and `crates/rustic-cli/src/chrome.rs` enhances `StripCache` with bounded 4-slot recent-frame reuse alongside damaged-tile repainting; release `harness_bench --runs 11 --check` meets every HAR-13 budget (`strip` 0.227 ms vs 4 ms, `address` 10.3 us vs 50 us, `suggest` 1.36 ms vs 2 ms, `start` 37.1 ms vs 150 ms, `memory` 2.80 MiB vs 8 MiB).
- **Corpus page load & 60 fps scroll budgets (`speed.page_load`, `speed.scroll`):** `crates/rustic-cli/tests/p3_performance_and_memory.rs` verifies full-pipeline page loads across `tests/corpus/eras/` fixtures and tile-cached `rustic_raster::Scene` scrolling under strict 16.67 ms (60 fps) release budgets.
- **Per-tab memory budget & hibernation (`speed.memory`):** `crates/rustic-harness/src/memory_budget.rs` (`TabMemoryTracker`, `MemoryBudgetPolicy`, `TabMemorySample`) tracks per-tab RSS/JS/image budgets and computes LRU background-tab discard plans while protecting active, pinned, audible, and unsaved-form tabs.

## P3 Polish and release quality — Wave 1: Interface polish (`ui.os_theme`, `ui.translations`, `ui.scrolling`, `ui.tabs`, `ui.first_run`, TD-305 paid)

- **OS light/dark/high-contrast & accent colours (`ui.os_theme`):** `crates/rustic-harness/src/os_theme.rs` (`resolve_theme`, `parse_freedesktop_portal`, `parse_macos_defaults`, `parse_windows_registry`, `detect_from_env`) and `Theme::with_accent` in `crates/rustic-harness/src/tokens.rs` follow OS appearance and accent preferences while enforcing WCAG 2.2 contrast invariants.
- **Complete interface translations (`ui.translations`, TD-305 paid):** `crates/rustic-harness/src/i18n.rs` adds `PageId`/`page_label`, `Tooltip`/`tooltip`, and `setting_label` covering every built-in page, strip tooltip, and all 33 `settings::SCHEMA` keys across English, German, Arabic (RTL) and Hebrew (RTL).
- **Smooth/kinetic scrolling, touchpad gestures & overscroll (`ui.scrolling`):** `crates/rustic-harness/src/scrolling.rs` implements `SmoothScrollAnimator` (ease-out cubic + reduced-motion snap), `KineticScroller`, `TouchpadGestureRecognizer` (2-finger pan, pinch-to-zoom, swipe back/forward), and `OverscrollSpring` honoring `OverscrollBehavior`.
- **Tab drag reordering, overflow scrolling & hover cards (`ui.tabs`):** `crates/rustic-harness/src/tab_strip.rs` implements `TabDragState` (pinned-prefix preservation + vertical detach threshold), `TabOverflowController`, and viewport-clamped `TabHoverCard` with memory & audio/group badges.
- **First-run onboarding & browser importers (`ui.first_run`):** `crates/rustic-harness/src/first_run.rs` (`FirstRunWizard`, `parse_chromium_bookmarks_json`, `import_from_browser`) and `crates/rustic-cli/src/first_run_page.rs` (`render_first_run_html`) guide bookmark/password import from Chrome/Firefox/Edge/Brave/Safari, search engine selection, and theme configuration (`crates/rustic-harness/tests/p3_interface_polish.rs`).

## P2 Complete everyday browser — Wave 4: Built-in PDF viewer & in-window Developer Tools (`features.pdf`, `features.devtools` — P2 26/26 = 100%)

- **Built-in safe-Rust PDF viewer (`features.pdf`):** `crates/rustic-codecs/src/pdf.rs` implements a bounded, safe-Rust PDF 1.0–2.0 parser (`PdfDocument`, `PdfLimits`, `PdfError`) supporting `startxref`/`xref` chains + fallback indirect-object scanning, explicit `/Encrypt` rejection, cycle/depth/page/stream bounds, `FlateDecode` (via `rustic_codecs::zlib_decompress`), `ASCIIHexDecode` and `ASCII85Decode`, `/Info` metadata (UTF-16BE + WinAnsi), `/Outlines` bookmark resolution, content-stream text & vector primitives (`PdfTextRun`, `PdfRectOp`, `PdfLineOp`), and case-insensitive `PdfDocument::search` (`crates/rustic-codecs/tests/pdf.rs`). `crates/rustic-cli/src/pdf_viewer.rs` (`PdfViewerState`, `PdfViewerAction`, `render_pdf_viewer_html`) renders multi-page PDFs with page navigation, zoom (`25%`–`400%`), clockwise rotation, outlines navigation, find-in-PDF match highlighting, and accessible toolbar landmarks.
- **In-window Developer Tools (`features.devtools`):** `crates/rustic-devtools/src/panel.rs` (`DevToolsPanelState`, `DockSide`, `DevToolsTab`) implements the pure-`std` panel state model across **Elements** (DOM snapshot, selection, expansion, computed styles, box metrics), **Console** (bounded logs, level/text filters, REPL history), **Network** (bounded waterfall with automatic `redact::url` and `redact::header_value` credential redaction, resource filtering, preserve log), and **Sources** (loaded files, line breakpoints, pause location, cross-file search). `crates/rustic-cli/src/devtools_panel.rs` (`inspect_scripted_document`, `evaluate_in_scripted_document`, `render_devtools_panel_html`) bridges live `ScriptedDocument` DOM/styles/JS evaluation into the themed, keyboard-accessible multi-tab panel (`crates/rustic-cli/tests/p2_pdf_and_devtools.rs`).

## P2 Complete everyday browser — Wave 3: Window UX, OS integration & accessible pages (`features.context_menus`, `features.file_dialogs`, `features.media`, `features.windows`, `features.notifications`, `access.pages`)

- **Context menus (`features.context_menus`):** `crates/rustic-harness/src/context_menu.rs` (`build_context_menu`) adapts menu items across links, images, selections, editable fields (with inline spellcheck suggestions & dictionary add), media elements, and page navigation.
- **OS file dialogs (`features.file_dialogs`):** `crates/rustic-harness/src/file_dialogs.rs` parses HTML `<input accept>` filters, validates upload selections against filters and limits, sanitizes Save As names, and builds native OS commands for Linux (`zenity`), macOS (`osascript`), and Windows (`System.Windows.Forms`).
- **Media controls, PiP & autoplay (`features.media`):** `crates/rustic-harness/src/media.rs` implements `AutoplayEvaluator` (per-origin `Allow`/`AllowMuted`/`BlockAll`), `MediaControlsState` with clamped commands, and single-session `PipController`.
- **Multi-window & tab groups (`features.windows`):** `crates/rustic-harness/src/windows.rs` (`WindowManager`) manages multiple normal/private windows per process, cross-window tab moves & detaches with privacy isolation, and tab group commands (`create_tab_group`, `update_tab_group`, `toggle_group_collapsed`, `ungroup`, `close_tab_group`).
- **OS web notifications & extension popups (`features.notifications`):** `crates/rustic-harness/src/notifications.rs` implements `NotificationManager` (permission checks, Do Not Disturb, `(origin, tag)` replacement, click-to-focus, native OS command builders) and `ExtensionPopupController` (scheme validation, size clamping, toolbar toggle; `crates/rustic-harness/tests/p2_window_ux.rs`).
- **Accessible browser pages (`access.pages`):** `crates/rustic-cli/src/{settings_page,history_page,bookmarks_page,downloads_page,tool_pages,reader}.rs` expose named `<main>` landmarks, headings, and keyboard-focusable ARIA controls (`role="button"`, `role="searchbox"`, `role="textbox"`, `role="link"`, `tabindex="0"`) verified against `rustic_a11y::build` in `crates/rustic-cli/tests/accessible_pages.rs`.

## P2 Complete everyday browser — Wave 2: Everyday data & tools (`features.downloads`, `features.passwords`, `features.autofill`, `features.profiles`, `features.spellcheck`, `ui.app_icon`, TD-301 paid)

- **Downloads (`features.downloads`, TD-301 paid):** `crates/rustic-harness/src/downloads.rs` adds `DownloadManager`, `DownloadFolderConfig`, `ActiveDownload`, `DownloadState`, and `DownloadResumeHeaders` (`Range` / `If-Range`), supporting live progress, pause/resume, configurable download folder, filename sanitization, and quarantine holding of dangerous files until explicit `confirm_keep` or `discard`.
- **Password manager (`features.passwords`):** `crates/rustic-harness/src/passwords.rs` implements `PasswordVault` with PBKDF2-HMAC-SHA256 + SHA-256-CTR + Encrypt-then-MAC HMAC-SHA256 (`RUSTIC-VAULT-1`), lock/unlock key zeroing, exact-origin autofill (refusing HTTP downgrade and cross-origin leaks), save/update prompt detection, never-save list, strong password generator, and CSV import/export.
- **Form autofill (`features.autofill`):** `crates/rustic-harness/src/autofill.rs` implements `AutofillStore`, `AddressProfile`, `PaymentCard` (Luhn checksum validation, network detection, masked display, CVV never stored), HTML §4.10.18.7 `AutocompleteToken` matching, and HTTPS-only payment card fill previews.
- **Multiple user profiles (`features.profiles`):** `crates/rustic-harness/src/profiles.rs` implements `ProfileRegistry` with isolated per-profile paths, safe directory slugs, create/rename/switch/delete (preventing deletion of the last profile), and text persistence.
- **Spell checker (`features.spellcheck`):** `crates/rustic-harness/src/spellcheck.rs` implements `SpellChecker` with an embedded English dictionary, inflection handling, custom user dictionary, URL/email skipping, Damerau-Levenshtein suggestions, and HTML `spellcheck` attribute resolution.
- **App icon & desktop entry (`ui.app_icon`):** `assets/icons/rustic.ico`, `assets/desktop/rustic.desktop`, and `crates/rustic-harness/src/app_icon.rs` provide the app icon, deterministic multi-resolution RGBA rasterizer, X11 `_NET_WM_ICON` encoder, and Windows `.ico` encoder (`crates/rustic-harness/tests/p2_everyday_data.rs`).

## P2 Complete everyday browser — Wave 1: Getting online (`web.pq_tls`, `web.auth`, `web.proxy`, `web.login`, ADR 0123)

- **Post-quantum TLS 1.3 (`web.pq_tls`, ADR 0123):** `crates/rustic-net/src/pq_tls.rs` implements NIST FIPS 202 (SHA3-256/512, SHAKE-128/256) and FIPS 203 ML-KEM-768 (`KeyGen`, `Encaps`, `Decaps` with modulus checks and constant-time implicit rejection) in safe Rust, exposed as `rustls::crypto::SupportedKxGroup` for `NamedGroup::X25519MLKEM768` (`0x11EC`, `draft-ietf-tls-ecdhe-mlkem`) with `hybrid_component()` zero-HRR `X25519` fallback. `crates/rustic-net/src/tls.rs` enables PQ hybrid negotiation by default in `TlsConfig` with `TlsHandshakeInfo` telemetry and classical fallback toggle (`crates/rustic-net/tests/pq_tls.rs`).
- **HTTP auth & mTLS prompts (`web.auth`):** `crates/rustic-net/src/auth.rs` implements RFC 7617 Basic and RFC 7616 Digest (SHA-256 / SHA-256-sess / MD5 / MD5-sess / stale nonce) challenge parsing and formatting, bounded per-realm `AuthCredentialCache`, `AuthPromptHost`, and `PromptingClientCertResolver` (`rustls::client::ResolvesClientCert` wired into `TlsConfig::with_roots_pem_and_client_cert`).
- **System proxy & PAC (`web.proxy`):** `crates/rustic-net/src/proxy.rs` implements `ProxyConfig` (environment `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY`, Windows `ProxyServer`/`ProxyOverride`, CIDR/wildcard/`<local>` bypass rules, `PacScriptRunner`, `PacHelpers`, `parse_pac_result`), HTTP `CONNECT` tunnel codec, and RFC 1928/1929 SOCKS5 client codecs (`crates/rustic-net/tests/auth_proxy_login.rs`).
- **Sign-in flows & Storage Access API (`web.login`):** `crates/rustic-net/src/login.rs` implements `ThirdPartyCookiePolicy`, bounded `StorageAccessGrantStore`, and `OAuthPopupTracker` (requiring user activation and origin-checked `postMessage` completion). `crates/rustic-bindings/src/page/modern_web.rs` exposes `document.hasStorageAccess()`, `document.requestStorageAccess()`, and `document.requestStorageAccessFor()` (`crates/rustic-bindings/tests/modern_web.rs`).

## P1 Runs any website (old and new) (`progress/polish.json`)

- **Resilience, default web reachability & error pages (`resilience.layout_fallback`, `resilience.errors_named`, `web.network_default`, `web.errors`, `web.search`):**
  - `rustic-layout` treats unknown/unrecognized display modes and legacy elements gracefully without failing layout.
  - `crates/rustic-cli/src/network.rs` (`DefaultWebAccessPolicy`, `for_browser_window`) enables public web navigation out of the box while blocking private/loopback SSRF and omitting RFC 9218 `Priority` headers on CORS requests to avoid spurious preflights.
  - `crates/rustic-cli/src/error_pages.rs` (`NetworkErrorPageKind`, `render_network_error_page`) renders actionable, distinct pages for DNS, TLS, offline, timeout, and connection failures with retry (`crates/rustic-cli/tests/web_errors_and_network.rs`, `crates/rustic-cli/tests/search_results.rs`).
- **Fonts, decorations, backgrounds, gradients, effects & images (`render.system_fonts`, `render.web_fonts`, `render.decorations`, `render.background_images`, `render.gradients`, `render.effects`, `render.images`):**
  - `crates/rustic-text/src/{discovery,database,fallback,shape}.rs` provides cross-platform system font discovery and per-cluster fallback across scripts; `crates/rustic-cli/src/web_fonts.rs` handles CORS `@font-face` loading and `font-display` (`crates/rustic-cli/tests/web_fonts_network.rs`).
  - `crates/rustic-paint/src/{decorations,background,gradient,svg_refs}.rs` and `crates/rustic-codecs/src/image.rs` implement wavy/dotted/dashed/double/offset text decorations, `background-image` sizing/repeat/clip/origin/attachment, CSS linear/radial/conic/repeating gradients, `text-shadow`, `evenodd` `clip-path`, SVG `<clipPath>`/`<filter>`, `mask-image`/`mask-mode`, `object-fit`/`object-position`, `image-rendering` nearest/bilinear sampling, and unified animated GIF/WebP/APNG playback (`crates/rustic-raster/tests/p1_decorations_and_backgrounds.rs`, `crates/rustic-raster/tests/p1_gradients_effects_images.rs`).
- **Legacy & old-web compatibility (`render.legacy_web`):**
  - `crates/rustic-style/src/hints.rs` (`presentational_hints`) and `crates/rustic-style/src/html.rs` (`HTML_USER_AGENT_STYLESHEET`, `is_quirks_mode`) map HTML 3.2/4.01 presentational attributes (`bgcolor`, `background`, `align`, `valign`, `cellpadding`/`cellspacing`/`border`/`bordercolor`, body margins, `<font>`, `<center>`, `<nobr>`, `<strike>`, `<u>`, `<br clear>`, `<marquee>`, `<frameset>`/`<frame>`).
  - `crates/rustic-css/src/{properties,background,color}.rs` (`resolve_prefixed_property_name`, `parse_declaration_quirks`) supports legacy `-webkit-`/`-moz-`/`-ms-`/`-o-` property aliases, prefixed `display` values (`-webkit-flex`, `-webkit-box`, `-ms-flexbox`), prefixed gradients (`-webkit-linear-gradient`, `-moz-linear-gradient`, `-webkit-radial-gradient`), and CSS Quirks Mode §3.1/§3.2 hashless hex colors and unitless lengths strictly gated on full quirks mode (`crates/rustic-style/tests/legacy_web.rs`).
- **Modern web apps & SPAs (`render.modern_web`):**
  - `crates/rustic-bindings/src/page/modern_web.rs` (`ModernWebState`) adds `IntersectionObserver`/`IntersectionObserverEntry`, `XMLHttpRequest` backed by `FetchHost`, `window.history` (`pushState`/`replaceState`/`back`/`forward`/`PopStateEvent` with same-origin enforcement) & `window.location`, `CSS.supports`/`CSS.escape`, `requestIdleCallback`/`cancelIdleCallback`, and `crypto.randomUUID`/`crypto.getRandomValues` with bounded quotas (`crates/rustic-bindings/tests/modern_web.rs`).
  - `crates/rustic-engine/src/{scripting,inline_scripts,local_modules,classic_scripts}.rs` (`ImportMap`, `parse_import_map`, `resolve_module_specifier`) adds bounded `<script type="importmap">` resolution (bare, prefix, and scoped specifiers) and non-fatal script/importmap error isolation (`crates/rustic-engine/tests/modern_web_scripts.rs`).
- **Universal website compatibility gate (`render.any_website`):**
  - `tests/corpus/eras/manifest.json` (`eras-v1`) and `tools/any_website_gate.py` (`validate_manifest`, `verify_target`, `tools/tests/test_any_website.py`) validate era-spanning 1996–2026 archived websites across quirks/frameset/standards modes, dark/light themes, LTR/RTL directions, and 9 writing scripts.
  - `crates/rustic-cli/tests/any_website.rs` verifies end-to-end rendering within strict pixel tolerances, interactive hit-testing, HTTP redirects/cookies/gzip/charset sniffing/404 subresource resilience, and live `rustic drive`/`rustic view` presentation (alongside `crates/rustic-cli/tests/top_sites.rs` and `tools/top_sites_gate.py` retained as additional regression coverage).

## M12 loading pipeline (`perf.loading`, PERF-09, ADR 0118)

- **Preload scanner (real navigation path).** `rustic_html::PreloadScanner`
  (`crates/rustic-html/src/preload.rs`) tokenizes the network document's
  bytes ahead of a parser blocked on a script, in the sniffed encoding, with
  the tree builder's raw-text modes, `<template>`/foreign-content skipping,
  first-`<base href>` tracking and a stop at `<meta>` CSP or referrer
  policies. `crates/rustic-cli/src/speculation.rs` turns candidates into the
  parser's exact requests (scripts with nonce and module flag, stylesheets,
  `<img>`/`<picture>`/`srcset` choice through `srcset::speculative_source`,
  `rel=preload` style/script/image/font, `modulepreload`) and hands them to
  `Session::prefetch`; the broker's `NetworkSession` checks each with the
  document's CSP, mixed-content rules, Rustic Block and extension hooks
  before sending, and the parser's request takes the preload's response
  (no double fetch; a nonce mismatch is checked again). While the parser
  waits, the loader polls body pieces that already arrived
  (`RendererMessage::DocumentChunk { wait: false }`). Gaps: TD-288.
- **Request priorities.** `rustic_net::loading` maps request roles and
  `fetchpriority` to RFC 9218 urgencies sent as the `Priority` header (HTTP/1.1,
  HTTP/2 and HTTP/3 alike) and orders each session's `LoadScheduler`
  (delayable requests held while blocking ones are in flight). Prefetch IPC
  carries the priority byte, range-checked on decode.
- **Baseline switch.** `--no-speculative-loading` turns the scanner,
  priorities and scheduler off; `--loading-stats` reports per-session
  preload counts (`started=`, `used=`, `refused=`) on stderr.
- **Back/forward cache (`rustic view`).** Leaving a live page sends it
  `PageInput::Hide`; unless it was served `Cache-Control: no-store` or has an
  `unload` listener, a live WebSocket or an open IndexedDB connection, it
  fires `pagehide` (`persisted` true, new `PageTransitionEvent`) and stays
  frozen (no frames, so its clock and timers stop). Back/forward to the same
  tab entry sends `PageInput::Show` (`pageshow` persisted) with no reload. At
  most three cached pages, keyed by tab and entry; `--no-bfcache` disables it.
  Speculation rules are not implemented (TD-289).
- **Tests.** `crates/rustic-cli/tests/loading.rs` (HTTP fixture server,
  single-process and split runs), unit tests in `preload.rs`, `loading.rs`,
  `speculation.rs`, `srcset.rs`, `view.rs`, the IPC round trip in
  `crates/rustic-ipc/tests/channel.rs`, `crates/rustic-engine/tests/page_transitions.rs`
  and the window tests `back_restores_the_frozen_page_from_the_back_forward_cache`
  and `unload_listeners_and_no_store_keep_pages_out_of_the_cache` in
  `crates/rustic-cli/tests/view.rs`.

## M11 Web platform parity — Performance/OPFS/WebTransport, Graphics, Media/WebRTC, Device/App APIs and Parity Gates

- **Performance Timeline, Reporting & OPFS / Storage Buckets (`web.performance`, `storage.filesystem`):**
  - `crates/rustic-bindings/src/page/performance.rs` exposes `window.performance` (`timeOrigin`, `now`, `mark`, `measure`, `clearMarks`, `clearMeasures`, `getEntries*`, `setResourceTimingBufferSize`, `clearResourceTimings`, `toJSON`), `PerformanceEntry`, `PerformanceMark`, `PerformanceMeasure`, seeded `PerformanceNavigationTiming`, `PerformanceResourceTiming`, `PerformanceObserver`, and `ReportingObserver` with explicit entry/observer/report caps.
  - `crates/rustic-storage/src/opfs.rs` and `crates/rustic-bindings/src/page/filesystem.rs` implement bounded, safe-Rust Origin-Private File System (`OpfsStore`, path-traversal rejection, atomic staging `FileSystemWritableFileStream`, exclusive-locked `FileSystemSyncAccessHandle`), Storage Buckets (`navigator.storageBuckets`), and activation-gated `showOpenFilePicker`/`showSaveFilePicker`/`showDirectoryPicker` (`crates/rustic-bindings/tests/m11_web_storage.rs`, 6 integration tests + 6 `rustic-storage` unit tests).
- **WebTransport, Fetch Priorities & `103 Early Hints` (`network.webtransport`):**
  - `crates/rustic-net/src/webtransport.rs` implements HTTP/3 WebTransport framing (`SETTINGS_ENABLE_WEBTRANSPORT`, `SETTINGS_H3_DATAGRAM`, bidi `0x41` / uni `0x54` streams, Quarter-Stream-ID datagrams, `CLOSE_WEBTRANSPORT_SESSION` `0x2843` capsule, SHA-256 cert pinning with 14-day validity policy, HTTPS/origin/CSP checks, loopback `WebTransportPair`), RFC 9218 `Priority` header formatting/parsing (`FetchPriority`, `ResourceDestination`), and RFC 8297 `103 Early Hints` Link parsing (`crates/rustic-net/tests/webtransport.rs`, 10 tests).
- **Color Management / HDR, APNG / AVIF & Reviewed Codec Policy (`graphics.color`, `graphics.images`, ADR 0113):**
  - `crates/rustic-paint/src/color_management.rs` implements `ColorSpace` (`Srgb`, `LinearSrgb`, `DisplayP3`, `Rec2020`, `Rec2020Pq`, `Rec2020Hlg`), exact EOTF/OETF transfer functions (sRGB, SMPTE ST 2084 PQ, BT.2100 HLG), 3x3 D65 matrices, `clip`/`soft_clip` gamut mapping, HDR tone mapping (`Reinhard`, `AcesFilmic`, `Hable`), and bounded ICC v2/v4 profile parsing (`crates/rustic-paint/tests/color_management.rs`, 7 tests).
  - `crates/rustic-codecs/src/apng.rs` decodes multi-frame APNG (`acTL`/`fcTL`/`fdAT`, monotonic sequence checks, dispose/blend ops, bounded canvas) and `crates/rustic-codecs/src/avif.rs` parses bounded ISO-BMFF boxes + AV1 OBU headers and implements `evaluate_image_format` declining HEIF/HEIC and JPEG XL per [ADR 0113](adr/0113-image-codecs-avif-apng-heif-jxl.md) (`crates/rustic-codecs/tests/m11_images.rs`, 5 tests).
- **WebGL 1/2, WebGPU/WGSL & Graphics Conformance (`graphics.webgl`, `graphics.webgpu`, `graphics.conformance`, ADR 0114):**
  - `crates/rustic-raster/src/webgl.rs` and `crates/rustic-bindings/src/page/webgl.rs` provide bounded WebGL 1.0 & 2.0 contexts, GLSL ES 1.00/3.00 validation and deterministic WGSL translation (`validate_and_translate_glsl`), VAO/FBO/texture/buffer tables, origin tainting, context loss, and a deterministic reference rasterizer (`crates/rustic-bindings/tests/m11_webgl.rs`, 4 JS tests + 5 unit tests).
  - `crates/rustic-gpu/src/webgpu.rs` and `crates/rustic-bindings/src/page/webgpu.rs` implement `navigator.gpu` / `GPUAdapter` / `GPUDevice` / `GPUBuffer` / `GPUTexture` / `GPUShaderModule` / compute & render pipelines / command encoders / error scopes across the sandboxed GPU process boundary ([ADR 0114](adr/0114-webgl-webgpu-gpu-process-isolation.md)), verified by `crates/rustic-gpu/tests/m11_graphics_conformance.rs` (14 WebGPU/Canvas/Compositor tests) and `crates/rustic-bindings/tests/m11_webgpu.rs` (2 JS tests).
- **Media Pipeline, Codecs, MSE, Clear Key EME, Web Audio, WebCodecs, Capture & WebRTC (`media.*`, ADR 0112):**
  - `crates/rustic-codecs/src/media.rs` implements bounded WAV/FLAC/Ogg-Opus/IVF/WebM/fMP4 demuxers, `TimeRanges` & `AvSyncClock`, safe-Rust WAV/FLAC/VP8 decoders + platform hardware decode traits (`H.264`/`HEVC`/`AAC` routing matrix), MSE `SourceBuffer` with atomic `QuotaExceeded` rollback & `AdaptiveStreamSelector`, and Clear Key EME (JWK base64url + FIPS 197 AES-128-CTR CENC subsample decryption) with vendor-gated proprietary CDM policy ([ADR 0112](adr/0112-eme-clearkey-and-cdm-decision.md); `crates/rustic-codecs/tests/m11_media.rs`, 14 tests).
  - `crates/rustic-bindings/src/page/media.rs` exposes Web Audio (`AudioContext`, `OfflineAudioContext` 128-sample DSP engine with `OscillatorNode`, `GainNode`, RBJ `BiquadFilterNode`, `AnalyserNode`, `AudioBufferSourceNode`, `AudioWorklet`/`AudioWorkletNode`), WebCodecs (`VideoFrame`, `AudioData`, `Encoded*Chunk`, `Video/Audio{Decoder,Encoder}`, `navigator.mediaCapabilities`), `MediaSource`, and Clear Key `requestMediaKeySystemAccess` (`crates/rustic-bindings/tests/m11_media_audio.rs`, 7 tests).
  - `crates/rustic-net/src/webrtc.rs` implements trusted-prompt `MediaCaptureManager` (secure-context, display-capture activation, instant origin revocation) and `RtcPeerConnection` (JSEP SDP offer/answer, ICE + `IcePolicy::Relay` anti-IP-leak filtering, DTLS SHA-256 fingerprint MITM rejection, `ring` HKDF + AES-128-GCM SRTP with 64-packet replay protection, SCTP `RTCDataChannel`, loopback `RtcPeerPair`; `crates/rustic-net/tests/m11_webrtc_conformance.rs`, 7 tests).
- **Device & App APIs & Hardware Privacy Policy (`devices.*`, ADR 0115):**
  - `crates/rustic-net/src/webauthn.rs` implements bounded CBOR/COSE WebAuthn Level 3 with `ring` ES256 and Ed25519 signing/verification, RP ID origin validation, `signCount` clone detection, Payment Request currency/amount/method validation, and Push/VAPID/Badge validation (`crates/rustic-net/tests/m11_webauthn.rs`, 8 tests).
  - `crates/rustic-engine/src/web_apps.rs` implements bounded W3C Web App Manifest parsing with same-origin `start_url`/`scope`/action containment, installability checks, `HardwareDevicePolicy` (default-off WebUSB/WebBluetooth/WebHID/WebSerial/WebNFC per [ADR 0115](adr/0115-hardware-device-apis-privacy.md) with explicit opt-in secure-context + activation + chooser boundary), and `audit_device_api_posture` (`crates/rustic-engine/tests/m11_devices_conformance.rs`, 13 tests).
  - `crates/rustic-bindings/src/page/devices.rs` exposes JS bindings for `navigator.credentials`, `PaymentRequest`, `Notification`/`PushManager`/Badging, `navigator.geolocation` & Generic Sensor API (60 Hz privacy clamp), Gamepad/Pointer/Keyboard/Wake Lock, Async Clipboard/Web Share/`launchQueue`, Web Speech, `windowControlsOverlay`/`BeforeInstallPromptEvent`, and default-unexposed hardware APIs (`crates/rustic-bindings/tests/m11_devices.rs`, 6 tests).
- **Parity Inventory & WPT Cross-Engine Gate (`release.inventory`, `release.interop`):**
  - `tools/parity_inventory.py` validates `tests/parity/bcd_snapshot.json` (116 mapped Blink/Gecko/WebKit features: 106 implemented, 0 planned, 10 declined with ADRs 0110/0113/0115, 0 catalog drift) and `tools/wpt_parity.py` validates `tests/parity/wpt_reference.json` against `crates/rustic-cli/tests/fixtures/wpt-web/expectations.json` (11/11 required directories >= best engine; 98.60% overall = 8,116/8,231 subtests; `tools/tests/test_parity.py`, 12 tests).

## M10 Reference desktop beta — privacy defenses, embedding contract, authenticated updates and reproducible artifacts

- **Default privacy defenses, fingerprinting mitigations, `Alt-Svc` persistence & `[SecureContext]` (`security.privacy`, TD-262 & TD-263 paid):**
  - `crates/rustic-net/src/privacy.rs` adds `PrivacyPolicy` (default-on tracking-parameter stripping across 20 known cross-site trackers, `BounceTracker` redirect-chain stateful bounce clearance with user-interaction exemption, `Sec-GPC: 1`, and `strict-origin-when-cross-origin` referrer trimming with HTTPS→HTTP downgrade stripping; `crates/rustic-net/tests/privacy.rs`).
  - `crates/rustic-net/src/h3/alt_svc.rs` adds versioned (`RALTSVC1` v1), CRC32-verified `encode_snapshot` / `decode_snapshot` persistence preserving expiry and broken marks with bounded entry counts (`TD-262`).
  - `crates/rustic-bindings/src/page/privacy.rs` adds deterministic per-session-per-site Canvas 2D pixel farbling (`farble_rgba`), `navigator.globalPrivacyControl`, bucketed `hardwareConcurrency`/`deviceMemory`, empty `plugins`/`mimeTypes`, and `window.isSecureContext` / `self.isSecureContext` with `[SecureContext]` gating for `navigator.serviceWorker`, `navigator.storage`, and `window.caches`; `crates/rustic-storage/src/sw.rs` now uses `rustic-url` for URL/loopback parsing (`TD-263`; `crates/rustic-bindings/tests/privacy.rs`).
- **Versioned host embedding contract, parse diagnostics & stale profile lock recovery (`release.embedding`, TD-15 & TD-166 paid):**
  - `crates/rustic-engine/src/embedding.rs` defines `EMBEDDING_API_VERSION = 1`, `EmbeddingContractVersion`, `EmbeddingCapabilities`, `EmbedderConfig`, `EmbedderError`, `!Send`/`!Sync` `Embedder` & `EmbeddedDocument` with `Send + Sync` `CancellationToken`, deterministic `Parse -> MicrotaskCheckpoint -> Timers -> AnimationFrame -> Render` ordering, and idempotent `shutdown()`, exercised by `rustic-cli` and standalone Host #2 `crates/rustic-engine/examples/embed_host.rs` (`crates/rustic-engine/tests/embedding_contract.rs`, `docs/EMBEDDING.md`).
  - `crates/rustic-html` and `crates/rustic-url` route parse warnings and errors into `rustic-base::Diagnostic` / `DiagnosticLog` with zero happy-path allocations (`TD-15`).
  - `crates/rustic-storage/src/profile.rs` writes `rustic-lock-v1\npid=<pid>`, checks owner liveness in safe Rust, refuses live owners, and atomically reclaims stale/malformed locks (`TD-166`; `crates/rustic-storage/tests/profile.rs`).
- **Authenticated updates, reproducible signed desktop artifacts & conformance gate (`security.updates`, `release.artifacts`):**
  - `crates/rustic-cli/src/updates.rs` implements Ed25519-signed `UpdateManifest` verification (key rotation, revocation, anti-rollback sequence numbers, expiry, channel/target/HTTPS/size/SHA-256 checks) and atomic `stage_and_apply_update` with automatic rollback on failed smoke checks (`crates/rustic-cli/tests/updates.rs`, `SECURITY.md`).
  - `tools/release_bundle.py` packages bit-for-bit reproducible `.tar.gz` archives (`SOURCE_DATE_EPOCH`, sorted normalized entries), CycloneDX 1.5 SBOMs from `Cargo.lock`, `THIRD_PARTY_NOTICES.txt`, `SHA256SUMS`, and canonical update manifests (`tools/tests/test_release_bundle.py`, `docs/RELEASING.md`).
  - `tools/conformance_gate.py` aggregates and verifies all 7 pinned conformance suites (`tools/tests/test_conformance_gate.py`).
- **Site compatibility corpus & beta performance/reliability budgets (`release.compatibility`, `release.performance`):**
  - Expanded `tests/corpus/` (`sites-v1`) from 12 to 15 representative pages (`article_reader.html`, `ecommerce_form.html`, `spa_dashboard.html` covering Grid, Canvas 2D, Navigation API, Streams, Custom Elements, `<dialog>`, Popover API, ARIA landmarks; 12/12 headless passing in `tools/site_corpus.py`, 7/7 suites passing `tools/conformance_gate.py --check`, `docs/reviews/2026-12-01-m10-conformance-report.md`).
  - `crates/rustic-cli/tests/beta_budgets.rs` gates end-to-end scripted page pipeline time and Linux `VmRSS` growth, a 24-iteration lifecycle soak & single-agent GC plateau (0-byte post-GC growth), and `rustic-js`/`rustic-wasm` throughput budgets (`docs/reviews/2026-12-01-m10-performance-report.md`, `docs/PERFORMANCE.md#m10-beta-budgets`).
- **Brave security comparison, security matrix gate & ADRs 0110/0111 (`security.brave` step 1):**
  - Added `crates/rustic-cli/tests/security_matrix.rs` (4 integration tests), `docs/reviews/2026-12-01-brave-security-comparison.md`, refreshed `docs/reviews/2026-12-01-m10-external-review-packet.md`, `docs/adr/0110-default-privacy-and-antifingerprinting.md`, and `docs/adr/0111-embedding-api-contract.md` (indexed in `docs/adr/README.md`).

## M9 Storage, Workers, Service Workers, IPC v4 and Canvas page compositing

- **IndexedDB 3.0, Cache API, Web Workers, Service Workers & StorageManager (`storage.indexeddb`, `storage.workers`, `storage.offline`, `storage.conformance`):** Implemented in `crates/rustic-bindings/src/page/{indexeddb,cache_api,workers,service_worker}.rs` and wired in `crates/rustic-bindings/src/page.rs` (IndexedDB 3.0 §4–§5, HTML §10, W3C Service Workers §4–§5, WHATWG Storage Standard §4):
  - `window.indexedDB` / `self.indexedDB` (`IDBFactory`, `IDBRequest`, `IDBOpenDBRequest`, `IDBDatabase`, `IDBTransaction`, `IDBObjectStore`, `IDBIndex`, `IDBCursor`/`IDBCursorWithValue`, `IDBKeyRange`, `IDBVersionChangeEvent`) backed by `rustic_storage::idb::IdbEngine` with RSCL v1 structured-clone serialization and `Agent::enqueue_microtask`.
  - `window.caches` / `self.caches` (`CacheStorage`, `Cache`) backed by `rustic_storage::cache::CacheEngine` with `Vary` matching, query options, and `put` validation.
  - `Worker`, `SharedWorker`, `WorkerGlobalScope`, `DedicatedWorkerGlobalScope`, `SharedWorkerGlobalScope`, `WorkerLocation`, `WorkerNavigator`, and `importScripts()` in isolated, budget-bounded `rustic_js::Agent` instances (`WorkerLimits`, `page::pump_workers`) supporting classic & ES module workers, `blob:` URLs, structured clone + transfer (`ArrayBuffer`, `MessagePort`, `ImageBitmap`, streams), `fetch`/`indexedDB`/`caches`/`WebAssembly`/`setTimeout` (ADR 0108; partly pays TD-255 and TD-260).
  - `navigator.serviceWorker` (`ServiceWorkerContainer`, `ServiceWorkerRegistration`, `ServiceWorker`, `ServiceWorkerGlobalScope`, `ExtendableEvent.waitUntil`, `FetchEvent.respondWith`, `skipWaiting`, `clients.{claim,matchAll}`), `page::intercept_service_worker_fetch`, and `navigator.storage` (`estimate`, `persist`, `persisted`) with cross-origin/third-party partition isolation and `Clear-Site-Data` eviction (ADR 0109).
  - Broker IPC protocol bumped to v4 in `crates/rustic-ipc/src/{protocol,storage_rpc}.rs` for IndexedDB, Cache API, Service Worker, and Quota RPCs.
  - Verified by `crates/rustic-bindings/tests/storage_workers_sw.rs` (7 integration/conformance tests) and `crates/rustic-ipc/tests/channel.rs` (7 tests).
- **Partitioned `NetworkSession::storage_host()` & Canvas 2D page compositing (`rustic-engine`, `rustic-cli`):** Updated `crates/rustic-cli/src/storage.rs` (`host_for_partition`) and `crates/rustic-cli/src/network.rs` (`storage_host_partitions_cross_site_iframes`) so third-party iframes partition storage by `(top_level_site, origin)`. Added `ScriptedDocument::canvas_images` in `crates/rustic-engine/src/scripting.rs` and merged `<canvas>` backing stores into display-list `PaintResources::images` across all paint paths in `crates/rustic-cli/src/loader.rs`.

## M9 Extensions & Content Filtering — destinations, desktop shell panels, picker hit-testing and acceptance

- **Broker filtering destinations (`filtering.broker`, TD-236 paid):** Added `Destination::{Audio, Video, Track, Worker, SharedWorker, ServiceWorker, Ping}` (`Sec-Fetch-Dest: empty` per Fetch §2.2.5) to `rustic_net::fetch::Destination` (re-exported in `rustic_net`), updated ORB `nosniff` checks in `crates/rustic-net/src/isolation.rs`, mapped them in `BlockEngine::kind_of` (`$media` + `no-large-media`, `$ping`, `$script`), `web_request::ResourceType::from_destination`, and `NetworkSession::fetch_destination` (`worker_service_worker_media_and_ping_requests_pass_the_blocker`, `destination_mapping_covers_worker_media_and_ping`).
- **Desktop shell extensions, Rustic Block panels & picker (`extensions.platforms`, `filtering.port`, TD-241 paid):** Added `ToolbarActionInfo`, `PopupView`, `ContentScriptBundle`, popup lifecycle/messaging (`click_action_or_open_popup`, `close_popup`, `content_scripts_for_document`, `apply_content_scripts`) in `crates/rustic-extensions/src/host.rs` and `broker.rs`; wired `document_start`/`document_end`/`document_idle` content scripts, `BlockEngine::allow_popup`, and `live_page` isolated-world lifetimes in `crates/rustic-cli/src/loader.rs`; and added `ExtensionToolbar`, `BlockerPanel` (`Popup`/`Dashboard`/`Logger`/`Picker`/`Zapper`), `pick_element_at` (layout `DisplayList::hit_test` → DOM path → `picker_candidates`), `apply_picked_filter`, `zap_element_at`, and trusted HTML panel renderers in `crates/rustic-cli/src/chrome.rs`.
- **Pinned real-list budget gate & desktop acceptance (`filtering.optimize`, `filtering.acceptance`):** Added `pinned_real_list_profile_meets_ubo_reference_budgets` in `crates/rustic-block/tests/budgets.rs` (~95,235 filters matching EasyList+EasyPrivacy+uBlock Filters syntax; 121.6–129.9 MiB RSS growth, ~1.6 s build, 57–60 µs p50 / 389–431 µs p95 / 439 µs p99; hardware energy telemetry remains deferred from headless VMs, TD-259) and the desktop acceptance suite in `crates/rustic-cli/tests/filtering_acceptance.rs`.

## M9 Web Platform, Canvas 2D bindings, transferable streams and WebAssembly JS/WebAPI 3.0

- **Transferable streams & `Response.clone()` (`web.streams`, TD-244 paid):** `ReadableStream`, `WritableStream`, and `TransformStream` implement WHATWG Streams §8 transfer and transfer-receiving steps in `crates/rustic-bindings/src/page/streams/transfer.rs` via entangled `MessagePort` pairs and cross-realm transform streams (`structuredClone` and `MessagePort.postMessage`, throwing `DataCloneError` on locked or untransferred streams). `Response.clone()` tees streaming bodies with `cloneForBranch2 = true` (`tee_stream_clone`), delivering structured-cloned chunks with independent backing buffers (`crates/rustic-bindings/tests/streams_transfer.rs`).
- **Pointer/Touch, Drag & Drop, Fullscreen and Navigation APIs (`web.platform`):** Added Pointer Events Level 3 (`PointerEvent`, `Element.{set,release,has}PointerCapture`, `gotpointercapture`/`lostpointercapture`) and W3C Touch Events (`Touch`, `TouchList`, `TouchEvent`) in `page/pointer_touch.rs`; Drag & Drop (`DragEvent`, `DataTransfer`, `DataTransferItem`, `DataTransferItemList`, `HTMLElement.draggable`) in `page/drag_drop.rs`; Fullscreen API (`Element.requestFullscreen()`, `Document.exitFullscreen()`, `fullscreenEnabled`, `fullscreenElement`, `fullscreenchange`/`fullscreenerror`, activation gating, `:fullscreen` host hook) in `page/fullscreen.rs`; and Navigation API (`window.navigation`, `NavigationHistoryEntry`, `NavigationDestination`, `NavigateEvent`, `NavigationTransition`, `NavigationCurrentEntryChangeEvent`, `navigate`/`reload`/`traverseTo`/`back`/`forward`/`updateCurrentEntry`/`intercept`/`scroll`) in `page/navigation.rs` (`crates/rustic-bindings/tests/web_platform.rs`).
- **Canvas 2D, `OffscreenCanvas` and `ImageBitmap` bindings (`graphics.canvas`):** Added `HTMLCanvasElement`, `CanvasRenderingContext2D`, `OffscreenCanvas`, `OffscreenCanvasRenderingContext2D`, `Path2D`, `CanvasGradient`, `CanvasPattern`, `ImageData`, transferable `ImageBitmap`, `TextMetrics`, and `createImageBitmap()` in `crates/rustic-bindings/src/page/canvas/` backed by `rustic_raster::canvas::Canvas2d`, with `page::canvas_paint_image` / `page::collect_canvas_images` exporting `Arc<rustic_paint::Image>` for display-list compositing (`crates/rustic-bindings/tests/canvas_2d.rs`).
- **WebAssembly JS API 3.0, Web API and differential fuzzing (`js.wasm`, `wasm.conformance`, TD-254 paid):** WebAssembly 3.0 GC references (`anyref`, `eqref`, `i31ref`, `structref`, `arrayref`, `nullref`) and `exnref`/`nullexnref` cross the JS/Wasm boundary per WebAssembly JS API 3.0 (signed 31-bit `i31` conversion, null-prototype non-extensible opaque handles with per-page `WeakRef` identity caching, extended `Global`/`Table`/`Tag`/`Exception` value types). Covered by WPT `wasm/jsapi` and `wasm/webapi` conformance tests in `crates/rustic-bindings/tests/wasm_js_webapi.rs` and WebAssembly 3.0 seeds + `ExecutionTier::Accelerated` vs `ExecutionTier::Reference` differential fuzzing in `crates/rustic-fuzz/src/wasm.rs`.

## M9 JavaScript — Test262 conformance gate (42,853/43,310), `$262` host and structured wire codec

- **Test262 execution gates (`js.conformance`, pinned to `48221d7c1f7745dc13e420a2e850a248c0b2afb4`):**
  - `test/language`: **22,330** pass, 97 fail (**99.57%**; 99.72% excluding 34 TCO tests; +391 over prior baseline).
  - `test/language` (`--modules`): **696** pass, 0 fail (**100.00%**).
  - `test/built-ins` (58 gated directories): **18,587** pass, 274 fail (**98.55%**; 99.97% excluding 269 Stage 3 proposal tests; +848; `RegExp` 1,879/1,879, ES2025 `Atomics` 380/380, `FinalizationRegistry` 47/47, `WeakRef` 29/29).
  - `test/intl402` (20 gated directories): **1,240** pass, 86 fail (**93.51%**; 98.65% excluding 71 Temporal tests).
  - **Combined gated total:** **42,853** pass, 457 justified exceptions (**98.94%** overall; **99.81%** excluding Stage 3 proposals and TCO). Every remaining failure is justified in `crates/rustic-js/tests/fixtures/test262_exceptions.txt` and verified offline (`test262_exceptions_manifest_is_valid_and_disjoint_from_passing_lists`) and online. Pays TD-105, TD-110, TD-139, TD-140.
- **`$262` host object (`crates/rustic-js/src/test262.rs`, `crates/rustic-js/tests/conformance.rs`):** Full `INTERPRETING.md` host (`global`, `evalScript`, `createRealm`, `detachArrayBuffer`, `gc` with `call_from_host` timer turns, `IsHTMLDDA`, and multi-threaded `$262.agent` with `Atomics.wait`/`waitAsync`/`notify` and timer/cleanup turn draining).
- **Structured-clone binary wire codec (`crates/rustic-js/src/runtime/builtins/structured_wire.rs`, re-exported from `rustic_js::runtime`):** Canonical little-endian `RSCL` v1 codec (`Serialized::{encode_binary, encode_binary_with, decode_binary, decode_binary_with}`, `WireError`, `WireHostCodec`) bounded by `MAX_CLONE_DEPTH` and caller byte budgets for IndexedDB and Workers.

## M9 Text & fonts — CSS Text 3/4, CSS Fonts 4/5 conformance and platform parity

- **WPT `css-text` / `css-fonts` reftest gate (`text.conformance`):** Raised
  `crates/rustic-cli/tests/wpt_text.rs` from **734 / 1,573** to
  **1,079 / 1,573** passing reftests (+345 net, 68.6%), with the remaining 494
  reasoned in `crates/rustic-cli/tests/fixtures/wpt-text/expected_failures.txt`
  (TD-258): `white-space` 100→277/399, `css-fonts` 147→196/283, `line-break`
  17→53/56, `text-align` 48→82/88, `overflow-wrap` 27→42/49, `word-break`
  22→36/71, `tab-size` 1→12/15.
- **CSS Text 3/4 & CSS Content 3 (`rustic-style`, `rustic-layout`, `rustic-css`):**
  Added `crates/rustic-style/src/text_extras.rs` and layout support for
  `white-space-collapse`, `text-wrap-mode`, `white-space: break-spaces`,
  `tab-size` (0.5ch threshold from block-start), surviving DOM `U+000D` as
  space (CSS Text 3 §4.1), RTL hanging trailing spaces (CSS Text 3 §4.1.2),
  `line-break: anywhere`, refined `word-break`/`overflow-wrap` tailoring,
  `hyphenate-character`, `text-align-last`, `text-justify` (`inter-word`,
  `inter-character` with optional ligature suppression), `text-indent`
  `hanging`/`each-line`, trailing `letter-spacing` trimming, single-cluster
  `word-spacing`, and `content` (`normal`, `none`, string/`attr()`) for
  `::before`/`::after`.
- **CSS Fonts 4/5 & platform parity (`rustic-text`, `rustic-style`, `rustic-cli`):**
  Implemented first-available-font `U+0020` coverage filtering
  (`Face::covers_unicode`), `@font-face` `size-adjust`, metric overrides
  (`ascent`/`descent`/`line-gap-override`), `font-feature-settings`,
  `font-variation-settings`, `auto` weight/stretch ranges, element-level
  `font-kerning`, `font-variant-*`, `font-size-adjust`, `font-language-override`,
  `font-synthesis-*`, BCP-47 shaping language propagation
  (`shape_with_context_and_language`), and wired loaded document fonts into
  `ComputeContext` in `crates/rustic-cli/src/loader.rs`. Added cross-script
  platform parity tests in `crates/rustic-text/tests/platform_parity.rs`.

## M9 WebAssembly — core spec conformance (61,406/61,406) and safe-Rust acceleration tier

- **WebAssembly 3.0 core conformance (`wasm.decode`, `wasm.validate`,
  `wasm.execute`, `wasm.instances`, `wasm.conformance` step 1):** Vendored and
  pre-compiled the official `WebAssembly/spec` core testsuite (commit
  `fad6ff682c3dddf4dc35d9df6997ce91ebe15435`, Apache-2.0) via
  `tools/import_wasm_core_tests.py` into
  `crates/rustic-wasm/tests/fixtures/spec_core_cases.bin` with SHA-256
  manifest verification in `tools/check_repository.py`. `tests/spec_core.rs`
  passes **61,406 / 61,406** assertions across all **254 / 254**
  binary/validation/execution `.wast` files (0 failures, 0 expected failures)
  covering MVP, multi-value, bulk memory, reference types, typed function
  references, tail calls, extended-const, multi-memory, memory64, table64,
  SIMD, relaxed SIMD, exceptions (`try_table`, `throw`, `throw_ref`, `exnref`),
  and GC/iso-recursive subtyping (`CanonicalTypeId::is_subtype_of`, canonical
  `ExceptionTag` identity, generational GC heap handles with mark/sweep
  collection under budget).
- **Safe-Rust execution acceleration tier (`wasm.accelerate`):** Added
  `ExecutionTier::Accelerated` (default) alongside the selectable
  `ExecutionTier::Reference` interpreter on `Instance` and `NumericInstance`
  (`crates/rustic-wasm/src/execute/accelerate.rs`, `#![forbid(unsafe_code)]`,
  MSRV 1.85). Functions lazily compile into a flat bytecode stream with
  pre-resolved branch targets, compile-time stack/control-depth headroom
  analysis, cached memory-0 fast paths, in-place tail-call frame reuse, and
  branch-target-guarded peephole superinstructions, achieving a measured
  **6.02x** geometric mean speedup (up to 9.54x on tail recursion,
  `examples/wasm_bench.rs`) with bit-exact differential parity verified across
  5,000+ spec assertions and edge cases in `crates/rustic-wasm/tests/accelerate.rs`.

## M9 storage engine — IndexedDB 3.0 WAL, Cache API, Service Worker store and unified quota

[ADR 0107](adr/0107-indexeddb-wal-cache-and-sw-storage.md). `rustic-storage`
extends partitioned profile storage (zero external dependencies, safe Rust)
with:

- **IndexedDB 3.0 (`src/idb/`, `storage.indexeddb` step 1):** partitioned per
  `StorageKey` under `<profile>/idb/<hash>/`, full spec key total ordering
  (`Number < Date < String (UTF-16) < Binary < Array`, `MAX_KEY_DEPTH = 64`),
  order-preserving binary codec, `IdbKeyRange`, `KeyPath` validation/evaluation/
  injection, `multiEntry` indexes, `keyGenerator` (`1..=2^53`), versioned
  open/upgrade/delete with `VersionChange`/`Blocked`/`Unblocked` lifecycle
  events, full CRUD, 4-direction cursors (`advance`, `continue`,
  `continuePrimaryKey`, `update`, `delete`), `ReadOnly`/`ReadWrite`/
  `VersionChange` scope locking with FIFO scheduling, atomic abort rollback, and
  CRC-32 framed `RUSTICWL` v1 WAL + `RUSTICPF` v1 snapshots with compaction,
  torn-tail truncation, mid-file quarantine, and zero-disk private mode.
- **Cache API and Service Worker registration store (`src/{cache,sw}.rs`,
  `storage.offline` step 1):** partitioned `CacheStorage`/`Cache` with
  `CacheQueryOptions` (`ignoreSearch`, `ignoreMethod`, `ignoreVary`,
  `cacheName`), RFC `Vary` matching, `put` validation (`http(s)`, `GET`,
  non-206, no `Vary: *`), and partitioned `(StorageKey, scope)` Service Worker
  registrations with URL normalization, `Service-Worker-Allowed`, longest-prefix
  matching, 6-state worker lifecycle, byte-for-byte `update()`, and
  `unregister()`.
- **Unified quota manager (`src/{quota,profile}.rs`, `storage.conformance`
  step 1):** `Profile::estimate()` across `localStorage`, IndexedDB, Cache API
  and Service Workers, `persist()`/`persisted()` (refused in private mode),
  deterministic best-effort LRU eviction under pressure (protecting persistent
  keys and active IDB transactions), and `Clear-Site-Data` per storage key or
  origin.

Evidence: `crates/rustic-storage/tests/idb.rs` (9 tests including randomized
equivalence against an in-memory reference model and WAL crash/torn-write
recovery) and `crates/rustic-storage/tests/cache_and_sw.rs` (6 tests).

## M9 network — WPT cookie/HTTP-cache fixtures and cross-version protocol gate (`network.protocols`)

`tools/import_wpt_protocol_fixtures.py` vendors 32 upstream `web-platform-tests/wpt`
files (revision `cb97c571c3b1947e08b8615eeb4028a2794b23a4`) covering cookies
(`cookies/` attributes, expires, max-age, path/domain, name/value and CTL rules,
ordering, size limits, `__Secure-`/`__Host-` prefixes, multi-attribute `SameSite`,
and CHIPS `Partitioned`) and HTTP caching (`fetch/http-cache/` freshness, `Vary`,
304 header updates, request `Cache-Control` directives, heuristic freshness,
unsafe-method invalidation, and status codes) into deterministic Rust tables under
`crates/rustic-net/tests/fixtures/` with SHA-256 manifests (`protocol_manifest.json`),
verified by `tools/check_repository.py`. `rustic-net` fixed RFC 6265bis cookie
edge cases (`Domain=` clearing, `Domain=.`, ancestor-path secure shadowing,
explicit `Path=/` for `__Host-`) and RFC 9111 HTTP cache semantics (quoted
`Cache-Control` parsing, multi-variant `Vary` matching with OWS normalization,
`min-fresh`/`max-stale`/`only-if-cached`/`Pragma`, heuristic status codes, `304`
header updates, and `Location`/`Content-Location` invalidation). `WebSocket::close`
also aborts a stalled upgrade handshake promptly.

Evidence: `crates/rustic-net/tests/wpt_cookies.rs` (929/930 passed; 1 documented
upstream WPT bug where `attributes-ctl.sub.html` tests `Secure\t;` over HTTP),
`crates/rustic-net/tests/wpt_http_cache.rs` (106/106 passed),
`crates/rustic-net/tests/protocol_gate.rs` (mid-flight head/body cancellation,
cross-origin redirect `Authorization`/`Cookie`/`Origin` stripping and tainting,
CORS preflight and response checks across HTTP/1.1, HTTP/2 and HTTP/3, and
WebSocket cross-origin cookie isolation, handshake cancellation and close codes),
and `tools/tests/test_import_wpt_protocol_fixtures.py` (8 unit tests).

## M9 Canvas 2D engine (`rustic-raster`, `graphics.canvas` step 1)

`rustic_raster::canvas` provides the safe-Rust CPU HTML Canvas 2D software
renderer (`Canvas2d`, `CanvasPath`, `ImageData`, `ImageBitmapData`,
`LinearGradient`, `RadialGradient`, `ConicGradient`, `CanvasPattern`,
`TextMetrics`, `Affine2D` and `CompositeOp`) under explicit surface, work,
path-point, dash-segment and state-stack budgets (`CanvasLimits`). It implements
budgeted premultiplied RGBA8 surfaces (including zero-sized canvases and atomic
resizing), CTM-aware current-path and `Path2D` construction (including SVG `d`
parsing and `roundRect`), exact-area antialiased `nonzero`/`evenodd` fills,
dashed/capped/joined stroke expansion, intersected antialiased clip masks saved
via `Arc` snapshots, CSS color/font/letter-spacing parsing via `rustic-css`,
linear/radial/conic gradients, transformed image patterns, all 26 Porter-Duff
and CSS blend modes, separable Gaussian shadows, 3/5/9-argument `drawImage` and
`ImageBitmapData` transforms, `getImageData`/`putImageData` straight-RGBA
round-trips, analytic `isPointInPath`/`isPointInStroke`, and `rustic-text`
shaped `measureText`/`fillText`/`strokeText`. Covered by 15 golden, integration
and negative tests in `crates/rustic-raster/tests/canvas.rs`.

## M9 URL and encoding conformance (`url.conformance`)

`tools/import_url_tests.py` now imports and verifies two additional pinned WPT
resources at revision `cb97c571c3b1947e08b8615eeb4028a2794b23a4` alongside the
899-record `urltestdata.json` suite (now 0 exclusions including `blob:` URLs,
paying TD-11): `url/resources/percent-encoding.json` (16/16 cases pass in
`pinned_wpt_percent_encoding_cases_pass`) and `url/resources/setters_tests.json`
(278/278 cases pass in `pinned_wpt_url_setters_have_no_unexpected_failures`).
`tools/check_repository.py` checks both new manifests and digests against their
generated fixtures. Document-encoding query serialization per HTML §2.5.1 now
applies to `<script src>`, `<img src>`, and `<base href>` in addition to linked
stylesheets (`script_and_image_queries_use_document_encoding`).

In `rustic-encoding` and `rustic-bindings`, `Decoder::decode` in fatal mode now
resets only when `last` is true (or via `Decoder::reset`), preserving decoder
state and pushed-back bytes across streaming fatal errors
(`fatal_streaming_preserves_state_and_restored_queue_until_final_chunk`), and
`TextDecoder.decode(input, {stream: true})` retains that state per Encoding
Standard §7.1.2, bringing the pinned WPT `encoding/` suite in `wpt-web` to
328/328 passing subtests across 22 files.

## M9 extensions — Rustic MV2 platform and Rustic Block (EXT-01–10, BLK-01–07)

[ADR 0102](adr/0102-extensions-and-content-filtering.md). `rustic-extensions`
implements the Rustic MV2 platform: manifests with the `rustic` section and a
tighten-only CSP, signed `RPKG` packages with key-derived IDs and hostile
archive checks, grants (host withholding, `activeTab`, private mode),
attributed bounded messaging and ports, quota-bounded atomic storage
(ephemeral in private profiles), the background lifecycle (idle suspension,
event queue, bounded restarts), blocking `webRequest` with deterministic
multi-extension precedence and protected headers, a bounded response filter,
signed updates with revocation, trusted permission prompts, actions and
redacted diagnostics. Content scripts run in isolated worlds
(`ScriptedDocument::create_isolated_world`): another agent over the same
tree with per-agent GC roots. The fetcher consults a `RequestInterceptor` on
every hop and response head (`rustic_net::intercept`); `InterceptorChain`
lets every member observe each hop and makes any cancel win.

`rustic-block` is an original implementation of the uBlock Origin filter
model pinned to 1.77.4 (`matrix.rs` lists every capability as ported,
partial or not ported with its debt entry): the full static network syntax
and options, a reference matcher and a token-indexed matcher with tested
parity, redirect resources, `removeparam`, `csp`, `header=`, document
options, cosmetic and procedural filters evaluated in an isolated world,
thirteen packaged scriptlets run in the page world with JSON arguments,
dynamic host/URL rules, switches and trusted sites, authenticated
transactional lists with rollback, a bounded redacted logger, and models for
the popup, dashboard, backup/restore and the element picker. `BlockEngine`
is the broker interceptor. Evidence: `rustic-extensions/tests/{platform,host}.rs`
and `rustic-block/tests/{network,content,lists,broker}.rs`.

On the command line and desktop, `--filter-list FILE` and `--filter-rules
FILE` build the engine that every fetch of the run passes (the broker's
fetcher in a split run); the broker hands the top-level document's cosmetic
plan to its renderer (`--block-cosmetics`), which applies the scriptlets and
the isolated-world evaluator after the parse (`rustic-cli/tests/block.rs`).
`--extension FILE.rpkg` installs a signed
package for the run on its own extension-host thread; its blocking
`webRequest` listeners follow the blocker in the fetcher's interceptor chain.
HTTP cache hits and WebSocket handshakes (`Destination::WebSocket`) pass the
interceptor too. The supported-API corpus (EXT-10) checks the installed
`rustic.*` surface in background and content worlds against
`api_surface::SUPPORTED`, the absence of everything in `NOT_PROVIDED`, and
reference cases for each member's MV2 behavior
(`rustic-extensions/tests/api_corpus.rs`). The index puts each filter under
its rarest candidate token across the list; on a generated 100,500-filter
EasyList-sized list resident memory grows about 140 MiB and a decision takes
4 µs at the median and 17 µs at p99 in release (`rustic-block/tests/budgets.rs`,
TD-259). Open: installed extensions in the
shell (EXT-09), worker, media and ping requests, native panels, measured
budgets and the debt in TD-236–241, TD-245–248, TD-250, TD-256 and TD-259.

## M9 network — HTTP/3 (`network.protocols`, step 3)

HTTP/3 runs over the reviewed `quinn-proto` QUIC state machine
([ADR 0106](adr/0106-http3-over-quinn-proto.md)); framing, QPACK and
discovery are Rustic code in `rustic-net` `h3/`. `Alt-Svc` on any `https`
response (`h3::alt_svc`) records an `h3` alternative per origin and
connection partition in the transport's `Pool`; `Transport::start` then
sends later requests to the same IP on the advertised UDP port, where
`h3::driver` owns one thread per QUIC connection (blocking UDP socket,
quinn-proto timers) registered in the pool like an HTTP/2 connection.
QPACK (`h3::qpack`) uses the static table only, with
`SETTINGS_QPACK_MAX_TABLE_CAPACITY = 0`, so sections never block. A
handshake that fails or times out marks the alternative broken and runs the
jobs over TCP; `H3_REQUEST_REJECTED` and GOAWAY retry unprocessed requests
over TCP. The network process filter gains `bind` for UDP.
`FixtureServer::start_h3` adds a loopback QUIC server answering from the
same routes. Evidence: unit tests in `h3/frame.rs`, `h3/qpack.rs` (RFC 9204
Appendix B.1) and `h3/alt_svc.rs`, and `tests/h3.rs` (discovery and one
pooled connection, bodies and codings, partitions, backpressure and
cancellation, rejected requests and GOAWAY, blackholed and refused ports,
`clear`, timeouts). Limits: TD-261 and TD-262.

## M9 network — the WebSocket interface (`network.protocols`, step 2 part 2)

`WebSocket` (WebSockets Standard §3), `MessageEvent` and `CloseEvent` are
in Window (`rustic-bindings` `page/websocket.rs`, `page/events/message.rs`).
Connections belong to the embedder through `WebSocketHost` /
`ScriptWebSocket`; their events reach script through a generic host task
source: `WindowScheduler::queue_task(agent, NativeTask, datum)` queues a
native task with a rooted datum that the engine pump runs as its own task
with a microtask checkpoint (`Task::Native`). `ScriptedDocument::
poll_host_sources` takes at most one event per socket and queues its task,
so a page that does not run its tasks stops reading (backpressure), and
`has_live_host_sources` tells the host to keep waiting. In the CLI the
document session applies CSP `connect-src`, mixed content, `Origin` and
cookies (`Fetcher::open_websocket`, `store_websocket_cookies`); in a split
run the renderer asks the broker over IPC (`RendererMessage::WebSocket`) and
the broker's transport hands the connection to the network process
(`NetworkCommand::WsOpen`, message credit like body credit), so frames from
servers are parsed only there. Evidence: `rustic-engine/tests/websockets.rs`
(interfaces, events, failures, no host), `rustic-cli/tests/network.rs`
`page_websockets_echo_through_the_session` (a page echoing text and binary
messages through renderer, broker and network process), and the IPC round
trips. Limits: TD-235 and TD-253.

## M9 network — WebSocket protocol (`network.protocols`, step 2 part 1)

`rustic_net::websocket` implements the RFC 6455 client over the transport's
policy, resolver and TLS adapter ([ADR 0100](adr/0100-websockets.md)):
`Transport::open_websocket` checks the policy for the `http`/`https`
equivalent before any socket opens, and a thread runs the handshake over
HTTP/1.1 and the connection (masking, fragment reassembly, pings, close
codes, the closing handshake, `max_body_bytes` per message, `buffer_window`
backpressure). `FixtureServer::start_websocket` is a scripted echo server.
Evidence: `websocket/frame.rs` tests and `tests/websocket.rs`. The
WebSocket interface for scripts is the second part of this step. Limits:
TD-235 (no compression, RFC 8441 or proxies).

## M9 network — HTTP/2 (`network.protocols`, step 1)

`rustic_net::h2` implements HTTP/2 (RFC 9113) and HPACK (RFC 7541) without
an async runtime ([ADR 0098](adr/0098-http2.md)). TLS offers `h2` by ALPN;
when the server accepts, the exchange's thread becomes the connection thread
and later exchanges with the same origin, address, TLS configuration and
connection partition run as streams on it. `Fetcher` partitions connections
like the HTTP cache. Flow control is the backpressure: a stream's window
reopens only as its consumer reads, so a stalled consumer never stalls the
other streams. Cancellation and timeouts reset one stream; refused streams
and streams above a `GOAWAY` are retried once on a new connection. The
network process shares one pool across exchanges. `FixtureServer::start_h2`
answers the same scripted routes over HTTP/2 and honours the client's
windows.

Evidence: `h2/hpack.rs` (RFC 7541 Appendix C), `h2/frame.rs`,
`h2/client/tests.rs` (input splits, flow control, malformed messages,
connection errors, GOAWAY), `tests/h2.rs` (multiplexing, partitions,
backpressure, cancellation, timeouts, retries, concurrency limits).
Limits: HTTP/1.1 keeps one connection per exchange (TD-156); the encoder
does not index and there are no priorities or coalescing (TD-224).

## M9 CSS/layout — Grid layout (`layout.grid`)

Grid containers (`display: grid` and `inline-grid`) lay out in the block
walk as flex containers do: `flow/grid.rs` places items (explicit and
implicit grids, line names and areas, sparse and dense auto-placement in
row or column flow), sizes columns and then rows with the CSS Grid 2 track
sizing algorithm, applies content and self alignment with gaps, RTL and
`auto-fit` collapse, and lays items out again when their height depends on
the row. `rustic-css` parses the grid template, placement and auto-flow
properties and shorthands and the remaining box alignment values
(`justify-items`, `justify-self`, `place-*`). Abspos boxes pass their
min/max heights to flex and grid containers. Evidence: exact-geometry tests
in `rustic-layout/tests/grid.rs`, unit tests of the sizing and placement
algorithms, the pinned css-grid `checkLayout` comparison (79 of 168 pages, 103 since `text.writing`,
the rest reviewed, TD-210) and 1055 new in-scope WPT parsing cases. Baseline
self-alignment, grid container baselines and grid areas as containing blocks
for positioned descendants followed on 2026-11-26, and subgrid on
2026-11-27: column and row subgrids adopt the parent's tracks, their items
size the parent's tracks through nested subgrids, and gaps, line names,
edges and opposite directions follow §9; the 60 pinned subgrid parsing
cases pass. The capability's five steps are complete; vertical writing
modes, masonry and subgrid baselines stay with TD-209. Guide:
[layout](LAYOUT.md#grid-layoutgrid-m9).

The extra computed-style longhands raise script allocation enough that the
pinned Window WPT run collects detached documents earlier, so one more
`Node-replaceChild` subtest stays under the 16-document cap and passes. The
full Window selection now has 1,290 passes and 78 expected failures.

## M9 CSS/layout — Writing modes, vertical text and web fonts (`text.writing`)

`writing-mode`, `text-orientation`, `text-combine-upright` and the
flow-relative properties compute and cascade with their physical
counterparts. Vertical runs lay out by transposition into the
`horizontal-tb` engine (orthogonal flows included); text in vertical modes
is set upright per `VerticalOrientation.txt` with vertical shaping, aligns
on the central baseline, and combines with `text-combine-upright: all`.
Flex, grid and inline-block baselines follow the central baseline, and
scroll-container baselines clamp to the border box. `@font-face` rules load
their `url()` or `local()` sources before layout and serve their family by
weight and width range and `unicode-range`; `FontFace` and `document.fonts`
are scriptable. Evidence: `rustic-layout/tests/writing.rs`,
`rustic-raster/tests/paint.rs`, `rustic-style/tests/font_face.rs`, the
web-face test in `rustic-text/tests/fonts.rs`, the `@font-face` CLI test and
the `FontFace` page test. Limits: TD-212 (vertical layout) and TD-213 (web
fonts). Guides: [layout](LAYOUT.md#writing-modes-textwriting-m9),
[text](TEXT.md#web-fonts).

## M9 DOM — Shadow parsing, slot distribution and custom elements

Document parsing attaches open and closed declarative shadow roots, including
nested roots and roots with clonable, delegates-focus and serializable metadata.
Named and manual assignments drive flat-tree inheritance and box construction.
The slot APIs preserve light-tree links and share the mutation observer
notification checkpoint. Focused fixtures exercise every input split, fallback
and reassignment, closed-root visibility, style scope and rendered text.

The global Window registry upgrades autonomous elements and customized built-ins.
Both deliver lifecycle callbacks through the DOM mutation boundary. Scoped
registries isolate definitions and follow explicit assignment through cloning
and import. The journal preserves the attribute value and connectivity at each
edit for lifecycle callbacks. Form-associated custom elements use
`ElementInternals` to submit string values, validate constraints, find labels
and receive form callbacks. Shadow events retarget through slots and hosts,
and delegated focus is reported through tree-scoped `activeElement` getters.
The pinned Window WPT selection covers custom-element construction and
internals. The HTML div interface also enables two previously failing
`getElementById` subtests. Remaining integration work is recorded in [TD-222](TECH_DEBT.md#td-222--shadow-dom-and-custom-element-integration).
See [DOM](DOM.md#shadow-roots-and-slots) and
[scripted documents](SCRIPTING.md#shadow-dom-and-custom-elements).

## M9 DOM — Ranges, traversal and inline style (`dom.ranges`)

`NodeIterator`, `TreeWalker` and `NodeFilter`, and `AbstractRange`,
`StaticRange` and live `Range` (boundary points, comparisons, `toString`,
and delete/extract/clone/insert/surround) follow DOM §5–6. Documents keep
live ranges and iterators and update them inside their mutation primitives,
including no-op moves, `splitText`, `normalize` and adoption of detached
subtrees. The `ParentNode`/`ChildNode` mixins, `isEqualNode` and
`element.style` (declarations in the `style` attribute) came with them, as
the WPT helpers need them; `createDocument(ns, null)` now treats the null
name as empty, and documents ask for a collection once several are alive,
so pages that build documents in loops stay under the document cap.
Evidence: `rustic-dom/tests/live.rs`, the range, inline style and mixin page
tests, and 36 pinned WPT files under `dom/traversal` and `dom/ranges` (3,626
subtests pass; the other 1,431 are mostly the missing Selection API). Limits:
TD-214, TD-215.

## M9 HTML — Interactive elements and responsive images (`html.elements`, steps 1–4)

`details`/`summary` (open, exclusive name groups, summary activation,
`toggle`), `dialog` (`show`, `showModal`, `close`, `requestClose`,
`returnValue`, `beforetoggle`/`toggle`/`cancel`/`close`) and the popover API
(attribute states, show/hide/toggle, `popovertarget` invokers) are scriptable
and styled through `:open`, `:modal` and `:popover-open` over a document top
layer. `img` sources follow `srcset`, `sizes` and `picture`'s `source`
elements, and the chosen density scales the natural size. Evidence: the
details/dialog/popover page test, the UA style test in
`rustic-style/tests/computed.rs`, `srcset` unit tests and the CLI layout
test. Limits: TD-216, TD-217. Steps 5 (iframes and lazy loading) and 6
(remaining form controls) are open.

**HTML debt pass (2026-11-28).** After `html.elements` completed, the
HTML-area debt it left was paid down: dialog and popover focusing steps,
inertness (modal blocking and `inert`), Escape close requests, light
dismiss, coalesced `toggle` events and the `open`/`popover` attribute
change steps (TD-216); an image's current request (`currentSrc`,
`naturalWidth`, `complete`, `decode()`, rendered `width`/`height`) through
`PageTree::image_state`, CORS settings attributes and `HTMLAnchorElement`/
`HTMLAreaElement`/`HTMLLinkElement` with `relList` (TD-217, TD-218);
painted live control values and checkedness via
`BoxTree::build_with_controls` (TD-219); event handler content attributes
compiled under CSP `script-src-attr` with body-to-Window forwarding
(TD-153); and the remaining common presentational hints with HTML's
legacy color parser (TD-179). Evidence:
`modal_dialogs_trap_focus_and_close_on_escape_and_backdrop_clicks` and
`event_handler_content_attributes_compile_and_run_in_listener_order`
(`rustic-engine/tests/input.rs`), `image_elements_expose_their_current_request_to_scripts`
and `controls_render_the_values_and_checkedness_scripts_set`
(`rustic-cli/tests/cli.rs`), and
`legacy_presentational_hints_cover_body_font_hr_lists_and_embedded_content`
(`rustic-style/tests/computed.rs`). The catalog's HTML subsystem was
already 100%; these entries narrow its open debt.

## CSS-09 — Animations and modern CSS

`rustic_style::AnimationController` holds a document's animations and
follows the Web Animations timing model. The animated restyle walk
(`style_tree_animated`) starts CSS transitions and animations from style
changes and `@keyframes` rules and samples every effect into the cascade's
animation and transition origins. Values interpolate by type, transforms
through matrix decomposition. The engine ticks the controller at each
rendering opportunity and dispatches `TransitionEvent`, `AnimationEvent` and
`AnimationPlaybackEvent`. Script has the Web Animations API with
`CSSAnimation` and `CSSTransition` objects.

Scroll-driven animations add `scroll()`, `view()` and named timelines and
`animation-range`. The engine measures each timeline from layout and scroll
positions before animations update, and `ScrollTimeline` and `ViewTimeline`
drive script animations. Anchor positioning resolves `anchor()`,
`anchor-size()` and `position-area` for absolutely positioned boxes in block
layout. `document.startViewTransition()` runs the capture, update callback
and promise sequence without painting snapshots. `@scope` gains implicit,
nested and imported scopes and scoped declarations, and
`document.styleSheets` exposes a read-only CSSOM. Tests are in
`rustic-css`, `rustic-style`, `rustic-layout`, `rustic-engine` and
`rustic-cli` (rendered frames). Limits are TD-201 to TD-207. See
[CSS.md](CSS.md#transitions-and-animations).

## M9 language — Array.fromAsync

The built-in consumes async iterables, adapts sync iterables through Rustic's
existing async-from-sync iterator and awaits indexed values for array-like
inputs. It preserves custom constructors, mapper receivers, observable getter
order and the distinction between an async iterator's result and its yielded
value. Mapper and destination-write errors close iterators asynchronously and
preserve the original rejection.

The runtime traces one continuation and meters each advance. Native-only
promise chains can collect between jobs at the normal heap threshold. Tests
cover waiting across collection, closure rejection precedence and 30,000
native awaits on a 2 MiB heap. All 95 pinned `Array.fromAsync` cases pass.
See [JS.md](JS.md#arrayfromasync-m9) and [ADR 0070](adr/0070-native-promise-continuations.md).

## M9 language — Uint8Array and JSON data interchange

The six `Uint8Array` base64 and hex methods share the typed-array buffer paths.
Decoding into existing views honors byte offsets, available length, and
option-getter changes to resizable buffers. The decoder meters input work and
preserves completed groups when malformed input follows them.

`JSON.parse` supplies a fresh reviver context with the original UTF-16 token
for unchanged primitive values. `JSON.rawJSON` validates a single primitive
token and preserves its text through `JSON.stringify`. Raw JSON wrappers carry
an internal brand and a frozen own property. The focused tests cover replaced
subtrees, duplicate keys, numeric precision, immutable byte-module views and
the decoder's cancellation boundary.

The pinned Test262 baselines gain 68 `Uint8Array` passes and 21 JSON passes.
Two `Uint8Array` cases still need the draft immutable-buffer creation API.
See [JS.md](JS.md#uint8array-and-json-data-interchange-m9) for the selection
and implementation contracts.

## M9 language — Math.sumPrecise

The JavaScript runtime sums any synchronous iterable of Numbers with one final
binary64 rounding. It preserves signed zero, handles infinities and NaN, and
closes the iterator when an item fails the Number check or the ECMAScript
term limit is exceeded. Each item spends a step from the agent budget. The
accumulator uses fixed storage independent of iterable length.

The pinned Test262 selection checks the built-in and its property descriptors.
The `sum_precise` tests in `rustic-js/tests/interp.rs` also cover ties, overflow,
subnormal cancellation, iterator error ordering and the exact step boundary.
See [JS.md](JS.md#mathsumprecise-m9) for the contract and reproduction command.

<details>
<summary>Foundation, URL, HTML and DOM (M1): 18 sections</summary>

- [DOC-01 — Shared document-core primitives](#doc-01--shared-document-core-primitives)
- [DOC-01c — Structured diagnostics and redaction](#doc-01c--structured-diagnostics-and-redaction)
- [DOC-03 and DOC-04a — Document-owned tree core](#doc-03-and-doc-04a--document-owned-tree-core)
- [DOC-04b — Checked character-data storage edits](#doc-04b--checked-character-data-storage-edits)
- [DOC-04c — Full node kinds, cloning, adoption and lifecycle](#doc-04c--full-node-kinds-cloning-adoption-and-lifecycle)
- [DOC-04a — Deterministic inspection](#doc-04a--deterministic-inspection)
- [DOC-02a — URL records, parsing and origins](#doc-02a--url-records-parsing-and-origins)
- [DOC-02b — File URLs and URL validation diagnostics](#doc-02b--file-urls-and-url-validation-diagnostics)
- [DOC-05a — Incremental HTML input, tag and declaration states](#doc-05a--incremental-html-input-tag-and-declaration-states)
- [DOC-05b (partial) — Character references](#doc-05b-partial--character-references)
- [DOC-05b — Text modes and token-at-a-time drive](#doc-05b--text-modes-and-token-at-a-time-drive)
- [DOC-06a — Initial document construction subset](#doc-06a--initial-document-construction-subset)
- [DOC-06b — Complete document tree construction](#doc-06b--complete-document-tree-construction)
- [DOC-06c — HTML fragment parsing algorithm](#doc-06c--html-fragment-parsing-algorithm)
- [DOC-06d — `selectedcontent` mirroring](#doc-06d--selectedcontent-mirroring)
- [DOC-07 — Bounded local loader and `dump-dom`](#doc-07--bounded-local-loader-and-dump-dom)
- [DOC-08 — Parser fuzz targets and CI smoke job](#doc-08--parser-fuzz-targets-and-ci-smoke-job)
- [DOC-09 — DOM/host tracing prototype and DOM conformance gate](#doc-09--domhost-tracing-prototype-and-dom-conformance-gate)

</details>

<details>
<summary>CSS and style (M2): 14 sections</summary>

- [CSS-01 — CSS syntax tokenizer and parser](#css-01--css-syntax-tokenizer-and-parser)
- [CSS-02 — Selectors, specificity and matching](#css-02--selectors-specificity-and-matching)
- [CSS-03 — Typed property values](#css-03--typed-property-values)
- [CSS-03b — Math functions](#css-03b--math-functions)
- [CSS-03c — Property catalog](#css-03c--property-catalog)
- [CSS-04 — Cascade and inheritance](#css-04--cascade-and-inheritance)
- [CSS-07b — Cascade layers, shadow-tree contexts and animation origins](#css-07b--cascade-layers-shadow-tree-contexts-and-animation-origins)
- [CSS-08 — Declared CSS conformance gate](#css-08--declared-css-conformance-gate)
- [CSS-05 — Computed values, stylesheet attachment and style dump](#css-05--computed-values-stylesheet-attachment-and-style-dump)
- [CSS-06 — Media queries, invalidation, custom properties and container queries](#css-06--media-queries-invalidation-custom-properties-and-container-queries)
- [External stylesheets — `<link rel=stylesheet>` and `@import`](#external-stylesheets--link-relstylesheet-and-import)
- [M2 review — structural invalidation](#m2-review--structural-invalidation)
- [CSS-09 — Animation and transition easing](#css-09--animation-and-transition-easing)
- [CSS-09a — Explicit stylesheet scopes](#css-09a--explicit-stylesheet-scopes)

</details>

<details>
<summary>Layout, text, paint and codecs (M3): 24 sections</summary>

- [REN-01a — Checked geometry, principal boxes and block widths](#ren-01a--checked-geometry-principal-boxes-and-block-widths)
- [REN-01b — Initial block-only used geometry (partial)](#ren-01b--initial-block-only-used-geometry-partial)
- [REN-02a — Static block margin collapse](#ren-02a--static-block-margin-collapse)
- [REN-01c — Anonymous flow boxes and inline continuations](#ren-01c--anonymous-flow-boxes-and-inline-continuations)
- [REN-04a/REN-05a — First display list, CPU raster and PNG output](#ren-04aren-05a--first-display-list-cpu-raster-and-png-output)
- [REN-03a — Font adapter and font-relative units](#ren-03a--font-adapter-and-font-relative-units)
- [REN-02b — Floats, positioning and overflow](#ren-02b--floats-positioning-and-overflow)
- [REN-03b (part 1) — Unicode segmentation and bidi](#ren-03b-part-1--unicode-segmentation-and-bidi)
- [REN-03b (part 2) — Shaping, line boxes and text fragments](#ren-03b-part-2--shaping-line-boxes-and-text-fragments)
- [REN-04b — Paint order, stacking contexts, overflow clips and opacity](#ren-04b--paint-order-stacking-contexts-overflow-clips-and-opacity)
- [REN-05b — Bounded inflate and PNG decoding](#ren-05b--bounded-inflate-and-png-decoding)
- [REN-05d — JPEG, GIF and WebP decoding and the image store](#ren-05d--jpeg-gif-and-webp-decoding-and-the-image-store)
- [REN-07a — Reftest harness](#ren-07a--reftest-harness)
- [REN-06a — Hit testing](#ren-06a--hit-testing)
- [REN-04c — Text painting](#ren-04c--text-painting)
- [REN-05c — Image painting](#ren-05c--image-painting)
- [REN-04d — Text decorations](#ren-04d--text-decorations)
- [REN-04e — Outlines](#ren-04e--outlines)
- [REN-04f — Rounded corners](#ren-04f--rounded-corners)
- [REN-04g — Clip paths](#ren-04g--clip-paths)
- [REN-04h — Transforms](#ren-04h--transforms)
- [REN-04i — Shadows, blending and filters](#ren-04i--shadows-blending-and-filters)
- [REN-04j — Tiled raster, damage, resize and zoom](#ren-04j--tiled-raster-damage-resize-and-zoom)
- [REN-03 completion: font formats, shaping and text policies](#ren-03-completion-font-formats-shaping-and-text-policies)

</details>

<details>
<summary>JavaScript (M4): 39 sections</summary>

- [JS-01 — ECMAScript lexer and parser](#js-01--ecmascript-lexer-and-parser)
- [JS-02 — Runtime data model](#js-02--runtime-data-model)
- [JS-03 — Garbage collector (first part)](#js-03--garbage-collector-first-part)
- [JS-03 — Weak references and DOM collection (second part)](#js-03--weak-references-and-dom-collection-second-part)
- [JS-04 — Bytecode compiler and interpreter (first part)](#js-04--bytecode-compiler-and-interpreter-first-part)
- [JS-07 — Test262 runner (first part)](#js-07--test262-runner-first-part)
- [JS-05 — Core built-ins (part 1)](#js-05--core-built-ins-part-1)
- [JS-08 part 1: generators](#js-08-part-1-generators)
- [JS-06 part 1: promises, jobs and async functions](#js-06-part-1-promises-jobs-and-async-functions)
- [JS-08 part 2: async generators and `for await`](#js-08-part-2-async-generators-and-for-await)
- [JS-08 part 3: regular expressions](#js-08-part-3-regular-expressions)
- [JS-08 part 4: BigInt](#js-08-part-4-bigint)
- [JS-08 part 5: Proxy and mapped arguments objects](#js-08-part-5-proxy-and-mapped-arguments-objects)
- [JS-08 part 6: ArrayBuffer, DataView and typed arrays](#js-08-part-6-arraybuffer-dataview-and-typed-arrays)
- [JS-08 part 7: SharedArrayBuffer and Atomics](#js-08-part-7-sharedarraybuffer-and-atomics)
- [JS-06 part 2: promise rejection tracking](#js-06-part-2-promise-rejection-tracking)
- [JS-09: limits and performance gate](#js-09-limits-and-performance-gate)
- [JS-06 — Static module records and graph resolution](#js-06--static-module-records-and-graph-resolution)
- [JS-06 — Synchronous module evaluation](#js-06--synchronous-module-evaluation)
- [JS-07 — Static module Test262 baseline](#js-07--static-module-test262-baseline)
- [JS-08 — Unicode string normalization](#js-08--unicode-string-normalization)
- [JS-07 — Test262 script evaluation in the current global environment](#js-07--test262-script-evaluation-in-the-current-global-environment)
- [JS-06 — Host-provided module metadata](#js-06--host-provided-module-metadata)
- [JS-06 — Top-level await in static graphs](#js-06--top-level-await-in-static-graphs)
- [JS-06 — Synthetic JSON and text modules](#js-06--synthetic-json-and-text-modules)
- [JS-06 — Host-driven dynamic imports](#js-06--host-driven-dynamic-imports)
- [JS-06 — Byte modules](#js-06--byte-modules)
- [JS-06 — Realms](#js-06--realms)
- [JS-08 — Locale identifiers and language-sensitive case conversion](#js-08--locale-identifiers-and-language-sensitive-case-conversion)
- [JS-08 — Intl.Locale and locale preferences](#js-08--intllocale-and-locale-preferences)
- [JS-08 — Intl.ListFormat and locale lookup](#js-08--intllistformat-and-locale-lookup)
- [JS-08 — Intl.Collator and String locale comparison](#js-08--intlcollator-and-string-locale-comparison)
- [JS-08 — Intl.PluralRules](#js-08--intlpluralrules)
- [JS-08 — Intl.NumberFormat and number `toLocaleString`](#js-08--intlnumberformat-and-number-tolocalestring)
- [JS-08 — Intl.RelativeTimeFormat](#js-08--intlrelativetimeformat)
- [JS-08 — Intl.DisplayNames](#js-08--intldisplaynames)
- [JS-08 — Intl.DurationFormat](#js-08--intldurationformat)
- [JS-08 — Intl.Segmenter](#js-08--intlsegmenter)
- [JS-08 — Intl.DateTimeFormat and supported-value enumeration](#js-08--intldatetimeformat-and-supported-value-enumeration)

</details>

<details>
<summary>Scripted documents (M5): 9 sections</summary>

- [Engine lifecycle — Bounded document ownership and shutdown](#engine-lifecycle--bounded-document-ownership-and-shutdown)
- [WEB-01 — Document script turns and microtask checkpoints](#web-01--document-script-turns-and-microtask-checkpoints)
- [WEB-02 — Web IDL conversion and DOM wrapper foundation](#web-02--web-idl-conversion-and-dom-wrapper-foundation)
- [WEB-03 — Live document wrappers and script collection](#web-03--live-document-wrappers-and-script-collection)
- [WEB-04 — DOM dispatch and host input](#web-04--dom-dispatch-and-host-input)
- [WEB-05 — Parser suspension at script boundaries](#web-05--parser-suspension-at-script-boundaries)
- [WEB-05 — Parser-inserted inline classics](#web-05--parser-inserted-inline-classics)
- [WEB-05 — Local external classics](#web-05--local-external-classics)
- [WEB-05 — Local static JavaScript modules](#web-05--local-static-javascript-modules)
- [WEB-05 — Document readiness and scripted CLI](#web-05--document-readiness-and-scripted-cli)
- [WEB-05 — Processing-instruction nodes](#web-05--processing-instruction-nodes)
- [WEB-06 — Frame validity across script turns](#web-06--frame-validity-across-script-turns)
- [WEB-06 — Live computed-style read methods (partial)](#web-06--live-computed-style-read-methods-partial)
- [WEB-09 — Initial Window conformance baseline](#web-09--initial-window-conformance-baseline)

</details>

<details>
<summary>Desktop engine 1.0 (M13): 1 section</summary>

- [HAR-01 — Browser harness crate](#har-01--browser-harness-crate)

</details>

<details>
<summary>Desktop alpha (M8): 5 sections</summary>

- [UI-05 — Hardware compositor (wgpu)](#ui-05--hardware-compositor-wgpu)
- [TD-182 — Long-lived renderer per page](#td-182--long-lived-renderer-per-page)
- [UI-05 — GPU process](#ui-05--gpu-process)
- [UI-02 — Desktop window](#ui-02--desktop-window)
- [UI-05 — Scroll positions](#ui-05--scroll-positions)

</details>

<details>
<summary>Isolation and security (M7): 6 sections</summary>

- [Remote origins and the Windows network container](#remote-origins-and-the-windows-network-container)
- [ISO-05 — Trusted address and permission strip](#iso-05--trusted-address-and-permission-strip)
- [ISO-01 — Out-of-process frames and popups](#iso-01--out-of-process-frames-and-popups)
- [ISO-07 — Network process](#iso-07--network-process)
- [ISO-03/ISO-04 — Renderer sandboxes on by default (Linux, Windows, macOS)](#iso-03iso-04--renderer-sandboxes-on-by-default-linux-windows-macos)
- [ISO-02 — Split renderer process and brokered authority](#iso-02--split-renderer-process-and-brokered-authority)

</details>

<details>
<summary>Networking and resources (M6): 13 sections</summary>

- [NET-03 — fetch(), Headers, Request and Response](#net-03--fetch-headers-request-and-response)
- [NET-04 — Partitioned HTTP cache](#net-04--partitioned-http-cache)
- [NET-06 — Profiles, storage keys and Web Storage](#net-06--profiles-storage-keys-and-web-storage)
- [url.restart — Encoding confidence and change the encoding](#urlrestart--encoding-confidence-and-change-the-encoding)
- [NET-02 — Documents and subresources over HTTP in the CLI](#net-02--documents-and-subresources-over-http-in-the-cli)
- [NET-07 (partial) — Session history](#net-07-partial--session-history)
- [NET-05 (partial) — CSP, mixed content and secure contexts](#net-05-partial--csp-mixed-content-and-secure-contexts)
- [NET-02 (partial) — Navigation, referrer policy and data: URLs](#net-02-partial--navigation-referrer-policy-and-data-urls)
- [NET-04 (partial) — Cookie jar and sites](#net-04-partial--cookie-jar-and-sites)
- [NET-03 (partial) — Fetch modes, CORS and filtered responses](#net-03-partial--fetch-modes-cors-and-filtered-responses)
- [NET-02 (partial) — Redirects and response MIME types](#net-02-partial--redirects-and-response-mime-types)
- [NET-01 — HTTP/1.1 transport without TLS](#net-01--http11-transport-without-tls)
- [M6 entry — Encoding Standard decoders and encoders](#m6-entry--encoding-standard-decoders-and-encoders)

</details>

## DOC-01 — Shared document-core primitives

Implemented in `rustic-base`, with no external dependencies and no unsafe code:

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| `DocumentId` | Process-local monotonic allocation; exhaustion never wraps or reuses an ID | Concurrent allocation and exhaustion tests |
| `NodeId` | Typed document/slot/generation identity; ownership and generation are checked by storage | Foreign/stale/vacant/out-of-range checks in the DOM arena |
| `Budget` | Explicit charge/release; failures preserve usage; arithmetic never wraps | Exact-limit, overflow, zero-capacity and release-underflow cases |
| `CancellationToken` | Shared one-way cooperative cancellation, including across threads | Clone sharing, repeat cancellation and independent-token cases |
| `SourceSpan` | Half-open byte offsets; checked bounds and UTF-8 slicing | Reversed ranges, extreme offsets and split multibyte characters |
| `Clock` | Monotonic elapsed time; real and agent-local manual implementations | Deterministic advancement and overflow preserving time |

IDs are labels, not permissions or strong references. A `NodeId` constructor
cannot create or authorize a node. Lookup must reject the wrong document,
generation, vacant slot and out-of-range slot. Cross-process identity and IPC
authorization remain future work.

Budget units belong to the consumer: node count, input bytes or another explicit
resource. This primitive is not a total memory limit and does not automatically
free resources. Cancellation is checked cooperatively; it does not preempt blocked
code. Source spans refer to the caller's matching buffer; they are byte offsets,
not JS UTF-16 indices. `SourceLocation` (DOC-01c below) ties a span to a source
revision.

## DOC-01c — Structured diagnostics and redaction

`rustic-base` now provides the shared diagnostic contract (`base.diagnostics`):

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| `SourceId` / `SourceRevision` | Never-reused source identity plus a non-wrapping revision counter; every text change takes a new revision | Uniqueness, ordering and `u64::MAX` exhaustion |
| `SourceLocation` | A `SourceSpan` tied to the revision it was measured in; resolving against another source or revision fails instead of slicing different text | Stale, foreign, out-of-bounds and split-UTF-8 cases |
| `Diagnostic` | Severity, validated stable code (`html.eof-in-tag` style), fixed `&'static str` summary, optional location and ordered named fields | Name validation, field order, `Debug` redaction |
| `DiagnosticValue` / `RedactionPolicy` | Every field value is `Public` or `Private`; rendering redacts private values to `<redacted>` (no length) unless a caller explicitly chooses `Reveal` | Default policy, both policies, `Debug` never printing private text |
| `EscapedText` | Quoted single-line output that escapes quotes, backslashes, C0/C1 controls, DEL, line/paragraph separators, bidi controls and zero-width characters | Log-forging, ANSI and Trojan-Source style inputs; non-Latin text kept |
| `DiagnosticLog` | Ordered log with entry-count and byte budgets (code, summary, keys and raw values); a rejected push changes nothing | Exact entry/byte boundaries, zero capacity, atomic rejection |
| `render` | Deterministic one-line format within a caller byte cap; exceeding it returns no partial output | Exact-cap and cap−1 cases for single entries and whole logs |

Because summaries and names are fixed engine strings, content-derived data can
only enter a diagnostic through a field with declared sensitivity. Privacy is
the default: the policy must be changed deliberately to reveal anything.

`rustic dump-dom` uses `EscapedText` for the user-supplied path and unknown
options in its error messages, so a file name containing a newline, ANSI escape
or bidi override prints as one inert line (CLI test
`dump_dom_escapes_hostile_paths_and_options_in_errors`).

Known limits, recorded as deliberate follow-up work: the HTML tokenizer and tree
builder keep their own compact `Copy` diagnostics, whose positions are
normalized code-point offsets and token indexes rather than original-byte spans.
Converting them needs original-byte offset mapping, which is separate HTML work;
until then they are not routed through `DiagnosticLog` ([TD-15](TECH_DEBT.md)). Line/column display,
UTF-16 positions, structured (JSON) export and a process-wide logging sink are
not implemented. Redaction classifies values at the point they are recorded; it
does not detect secrets inside text that a caller wrongly marks `Public`.

## Engine lifecycle — Bounded document ownership and shutdown

`rustic-engine` admits incremental HTML loads up to a host-selected document
limit. A pending parse and the resulting document use one slot and one
cancellation scope. Parser initialization failure, a fatal parse or dropping
the owner releases the slot. Cloned cancellation tokens can outlive the owner
without retaining the DOM or consuming a slot. Shutdown closes admission and
signals all pending and live documents, including when the engine is dropped.

The CLI uses the coordinator for dumps, rendering, hit testing and reftests.
It carries the document token through HTML and CSS parsing, local stylesheet
and image reads, layout, display-list construction and rasterization. The host
keeps file access policy and owns finished render outputs. Tests cover exact
admission limits, cleanup after failure, worker-visible cancellation and the
CLI's load and render behavior after shutdown. [ADR 0020](adr/0020-document-lifecycle.md)
documents the document lifetime contract used by the M5 scheduler.

## WEB-01 — Document script turns and microtask checkpoints

`EngineDocument::into_scripted` creates one agent for a completed document.
The host passes immutable `rustic_js::Source` values to
`ScriptedDocument::queue_script` and advances the FIFO with `run_next`.
Each script turn drains its promise jobs before the next script. Ordinary
errors still reach the checkpoint. Queue count and UTF-16 source limits
bound pending work. Each turn shares VM safe points between the script and
its jobs, with a separate job-count bound for the checkpoint.

The host can also schedule one-shot script turns and cancel them by
document-scoped timer ID. `run_next` selects between immediate scripts and
ready timers, alternating when both sources have work. Timers become
eligible using the selected monotonic clock and run by deadline, with
equal deadlines resolved by admission order. Hosts can query the delay
until the next timer and inject a manual clock for tests. The existing
queue limits cover both sources.

Hosts offer rendering opportunities and pass a rendering function to
`run_next_with_render`. Offers coalesce to the latest clock timestamp.
The pump alternates rendering and ready script work, completing a script's
checkpoint before the next turn. The host can validate each output once
against its document and the latest started frame before presentation.

The document token cancels script, timer and rendering work. Cancellation
and fatal budget failures clear pending work, drop the agent and invalidate
frame tickets at a safe point. The headless CPU rendering integration test
compares the scheduled PNG with the directly rendered reference.
Parser-scheduled scripts and layout invalidation remain open.
[ADR 0021](adr/0021-document-script-turns.md),
[ADR 0022](adr/0022-document-task-sources-and-timers.md),
[ADR 0023](adr/0023-document-rendering-turns.md)

## WEB-02 — Web IDL conversion and DOM wrapper foundation

`rustic-bindings::webidl` implements `DOMString` round trips, nullable
and legacy null policies, `ByteString`, `USVString`, and signed and
unsigned 32-bit IDL integers. Numeric modes cover wrapping, `[Clamp]`
and `[EnforceRange]`. Conversions reuse `ToString` and `ToNumber`,
keep the input object alive across coercion, preserve user exceptions
and return a TypeError for invalid IDL input.

Tests exercise conversion boundaries, user getters and garbage collection
through host and native JavaScript calls. The pinned generator emits typed
metadata for `CharacterData`, `Text`, `CDATASection` and `Comment`. The
metadata drives argument conversion, including optional constructor defaults
and legacy null handling on the data setter. A Rust test uses those
conversions to edit a DOM text node.

Run `python3 tools/generate_dom_idl.py --check` to verify the committed
output offline. Pass `--upstream-source /path/to/dom.bs` to verify the full
pinned source and selected declarations as well.

`DomHeap` caches a wrapper per node and realm with that realm's
`Object.prototype`. Its explicit collector traces across every registered
document and the agent's JavaScript heap. A detached tree reachable through
any wrapper keeps all its wrappers and node-held values alive. Adoption
retargets wrappers and moves edges for the adopted nodes, including owned
shadow trees and template contents. Tests cover cross-document tracing,
identity and expandos across adoption, unrelated host objects and failure
atomicity. Scripted documents route interpreter safe points through the
joint collector (WEB-03, TD-123 paid).

Document script realms install the base `DOMException` constructor.
Its private string slots preserve UTF-16, and its prototype exposes
branded getters, the legacy constants and the usual Error behavior.
The binding converts document failures to named exceptions, including
`IndexSizeError` for an invalid character-data offset. Allocation and
identity exhaustion remain fatal. Tests exercise construction, reentrant
coercion, storage across collection, cross-realm fallback, and a real DOM
failure caught by JavaScript. Native stack information, the derived
`QuotaExceededError` interface and structured cloning remain open (TD-124).
[ADR 0024](adr/0024-web-idl-conversions.md),
[ADR 0025](adr/0025-pinned-dom-idl-metadata.md),
[ADR 0026](adr/0026-realm-dom-wrappers.md),
[ADR 0027](adr/0027-host-exception-bindings.md)

## WEB-03 — Live document wrappers and script collection

Document realms expose `document` with `Document`, `Node`, and `Element`
prototypes. Script can traverse the live tree through `documentElement`,
`firstChild`, `nextSibling`, `parentNode`, and `ownerDocument`, and read
`nodeType` and `localName`. `appendChild`, `insertBefore`, and `removeChild` validate
node receivers and arguments, preserve wrapper identity, and use the
DOM's checked mutations. Render turns read the same parsed tree. Tests
exercise live mutations, error atomicity, and collection of detached
cycles during ordinary script and promise-job safe points.

Document factories create elements, text, comments, fragments, and processing
instructions. Text and Comment constructors use the pinned IDL defaults.
CharacterData methods operate on UTF-16 code units, including lone surrogates.
`splitText` creates the sibling and prepares its wrapper before changing the
original text. Element content attribute methods preserve namespaces on existing
qualified names and apply ASCII case folding on HTML elements. Argument
coercions run before tree writes, including when coercion calls the DOM again.

Document, Element, and DocumentFragment expose `querySelector` and
`querySelectorAll`. Element has `matches` and `closest`. Document and
DocumentFragment have case-sensitive `getElementById`. CSS queries share
the style matcher, honor parser quirks mode and scoped roots, return results
in tree order, and charge native traversal to the script turn. Invalid
selectors throw a DOMException named SyntaxError.

`querySelectorAll` returns a static NodeList. `childNodes` returns a live
NodeList with stable identity. Both provide read-only indexed properties,
`item`, `length`, iteration and `forEach`. The joint collector preserves
either a snapshot's nodes or a live list's source while the list is reachable.

Document, Element, and DocumentFragment expose a stable live `children`
HTMLCollection. Document and Element have live descendant collections
by qualified tag name, namespace and local name, or class tokens. These
collections provide `length`, indexed reads, iteration, `item`, and `namedItem`.
Named properties use IDs and HTML name attributes in tree order. They are
non-enumerable and respect own and inherited properties. A document child-link
revision invalidates the shared direct-child index. Descendant and name
lookups still walk their live source under the native work budget (TD-129).

Each scripted agent exposes one top-level Window. The ordinary Window
stores global properties, and the realm exposes a distinct WindowProxy as
global `this`. `window`, `self`, and `document.defaultView` initially share
that identity. Scripts, eval, and sloppy callbacks use it even if script
overwrites `globalThis`. `window.document` exposes the same live tree used
by the renderer. The proxy forwards ordinary properties and reserves array
indices for child contexts. Window named properties, nested and navigable
contexts, and cross-origin WindowProxy operations are TD-130.

`new Document()` and `DOMImplementation` create detached XML and HTML
documents in the page's agent. The format controls name case, content type,
and CDATA creation. `createElementNS` and the namespace-aware attribute
methods validate qualified names and preserve UTF-16 values. Detached
documents have a null `defaultView`. The agent supports up to 16 live detached
documents in addition to its active tree and collects them when their last
reachable wrapper or DOMImplementation disappears.

`cloneNode` and `importNode` create independent nodes, and `adoptNode` and
cross-document insertion preserve the original wrappers, expandos, and
live collections. Data and tree validation complete before the source
is detached. Inserting a foreign fragment moves its children and keeps
the fragment in its original document. Native subtree copying is metered.
TD-126 tracks additional interfaces. TD-127 covers UTF-8 name storage.
[ADR 0028](adr/0028-scripted-document-collection.md),
[ADR 0029](adr/0029-scripted-node-creation.md),
[ADR 0030](adr/0030-dom-selectors-and-node-lists.md),
[ADR 0031](adr/0031-live-html-collections.md),
[ADR 0032](adr/0032-top-level-window-realm.md),
[ADR 0033](adr/0033-detached-documents-and-adoption.md)

## WEB-04 — DOM dispatch and host input

`EventTarget` is constructible and is the base of Node and Window.
`Event` and `CustomEvent` use private state, including a monotonic timestamp,
dispatch phase, and the current target. Script dispatch follows a frozen
light-DOM ancestor path and includes the Window of a connected document.
The document's `load` event ends at the document. A listener may synchronously
mutate or adopt nodes, register or remove listeners, or dispatch another event.

Dispatch supports capture, target, and bubble phases, cancellation, both stop
methods, function and `handleEvent` callbacks, and the `capture`, `once`,
and `passive` options. Each phase observes a snapshot of listeners on its
current target. Removed records are skipped, and once listeners are removed
before invocation. Listener exceptions let the dispatch continue and increment
a report count the host can consume. The joint collector keeps reachable
listeners and event state alive and reclaims unreachable target-listener cycles.

`ScriptedDocument::queue_input` takes a host-selected node for a primary
mouse click or key press/release. It shares the immediate FIFO, queue limits,
and microtask checkpoint with script work. Delivery skips targets that have
left the active tree. Host clicks are trusted PointerEvents. Key input
produces trusted KeyboardEvents. Script dispatch clears trust even when it
reuses an event received from the host.

Enter on an enabled button and a completed Space press on an enabled button
or checkbox can dispatch a trusted click. Cancellation suppresses those
keyboard defaults. Checkbox listeners observe toggled checkedness and cleared
indeterminateness during click. Cancellation restores both. A completed
activation of a connected checkbox emits input and change before the turn's
microtask checkpoint. HTMLInputElement exposes checked, defaultChecked, and
indeterminate. Script-created MouseEvents can exercise checkbox activation.

Window exposes `setTimeout`, `setInterval` and their shared cancellation
methods. A timer can invoke a function with retained arguments or evaluate
UTF-16 source in the page realm. Window and host timers share admission
limits, deadline ordering, cancellation scope and turn checkpoints.
Window delays start when their registering turn completes. Nested timers
apply the four-millisecond clamp after six levels.

Window also exposes `requestAnimationFrame` and `cancelAnimationFrame`.
The renderer-aware pump invokes eligible callbacks with the offered
timestamp in milliseconds. A callback completes its microtask checkpoint
before the next callback or the renderer. Callbacks can cancel other
callbacks in that frame, and new registrations wait for a later offer.
The host can read and clear the count of uncaught animation callback errors.

Form actions, focus, editing and additional input types are tracked under
WEB-07. TD-131 tracks extended event delivery. TD-132 tracks remaining
timer and frame integration.
[ADR 0034](adr/0034-dom-event-dispatch.md),
[ADR 0035](adr/0035-trusted-input-and-activation.md),
[ADR 0036](adr/0036-window-timers-and-animation-callbacks.md)

## WEB-05 — Parser suspension at script boundaries

`HtmlDocumentParser::new_with_scripting` enables raw-text parsing for
`noscript` in the head and body. The fragment parser applies the same setting
to `noscript` contents and contexts while keeping scripts inert.

The document parser's pull interface queues input with `write` and stops at
each closed HTML script eligible for preparation. `advance_to_script` returns
the element and a read-only view after the script was popped and before the
next token. The host can resume on the same parser. Closing input preserves
that order. Cancelling while suspended discards the partial tree. Template
contents, SVG scripts and an EOF in script text do not cause suspension.
Default engine and CLI loads still use the inert parser.

The html5lib tree runner at this stage passed all eight scripting-on records and 1,784
records total at every split. Eight legacy processing-instruction cases stay
open under TD-10. Live DOM edits across suspension, source loading, evaluation
order and readiness events remain WEB-05 work.
[ADR 0037](adr/0037-parser-script-boundary.md)

## WEB-05 — Parser-inserted inline classics

`Engine::begin_inline_scripted_document` admits an opt-in streaming load.
Eligible inline classics run in the same realm against the partially built
DOM. The engine filters type, language, connectivity and legacy attributes
before taking bounded UTF-16 source. It exposes `document.currentScript`
during evaluation and clears it before the promise checkpoint. Recoverable
errors increment the host counter. Job, step, heap and source limits stop
the load and release its slot. `document.write` and `document.writeln` throw
`NotSupportedError` on HTML documents.

Joint collection keeps detached parser anchors and the executing element
alive during construction. Same-document edits and cross-document adoption use
the normal DOM operations. Moving a subtree that contains a retained parser or
script identity throws before either document changes. EOF retires construction
roots and transfers the same DOM, wrappers, realm and
queued work to the normal turn pump. The default HTML load and CLI remain
inert. External and module preparation, readiness, and CLI opt-in are
tracked in the [roadmap](ROADMAP.md#8-m5--scripted-document-integration).

The [engine integration tests](../crates/rustic-engine/tests/inline_scripts.rs)
cover parsing across every input split, promise and timer order, recovery,
detachment through collection, adoption and resource-limit failures.
[ADR 0038](adr/0038-parser-inserted-inline-classics.md)

## WEB-05 — Local external classics

`Engine::begin_local_scripted_document` accepts a document file URL and
limits for requests and responses. The engine resolves `src` against the
active base in the partial DOM, confines the result to the document's local
directory, and emits a typed request. Hosts return bytes or a fetch failure
under its identity. File opening and canonical path checks belong to the
host. Source handling accepts UTF-8 with a BOM and replacement decoding.

A blocking request suspends tree construction until its classic and promise
checkpoint finish. Async executes on arrival. Defer runs after EOF in parser
order, including when results arrive in reverse order. Async takes precedence
over defer. Pending elements remain collection roots through evaluation.
Recoverable load or evaluation errors release the queue position. Fatal VM
limits and cancellation drop the document and outstanding requests.

The [external classic tests](../crates/rustic-engine/tests/classic_scripts.rs)
cover all 24 response permutations for two async and two defer scripts, with
five placements of EOF, as well as parser blocking, path and response limits,
invalid completions and collection of detached nodes.
[ADR 0039](adr/0039-local-external-classics.md)

## WEB-05 — Local static JavaScript modules

The opt-in local loader accepts parser-inserted inline and external
`type="module"` scripts. Hosts deliver static dependency sources through
the same request and byte budgets as classics. A module URL shares its
parsed record and evaluated instance within the document. Import requests
resolve against the importing module's URL. Import metadata exposes that URL
through `import.meta.url`.

Async module graphs start on readiness. Other module elements start after
EOF in the same order as deferred classics. The host can pump tasks while
evaluation awaits a promise. Document publication waits for pending
evaluations, and `document.currentScript` remains null in module code.
Recoverable failures release the affected queue position.

The [module loader tests](../crates/rustic-engine/tests/module_scripts.rs)
exercise mixed scheduling, shared dependencies, cycles, top-level await,
failed graphs and budget enforcement.
[ADR 0040](adr/0040-local-module-scripts.md)

## WEB-05 — Document readiness and scripted CLI

Scripted loads expose the live `document.readyState`. EOF makes the document
interactive before deferred scripts begin. Trusted `DOMContentLoaded` bubbles
once the deferred queue drains, and trusted Window `load` fires after the
document becomes complete and pending scripts settle. External script `load`
and acquisition `error` dispatch at the script element. The lifecycle tests
cover pending async scripts, ordered deferred classics and modules, fetch
failure and the checkpoint between lifecycle events.

`--run-scripts` selects this lifecycle for CLI document commands. A timer and
module reftest compares the scripted output pixels to a static reference and
checks that the result is independent of the HTML input chunk size.
[ADR 0041](adr/0041-scripted-document-readiness.md)

## WEB-05 — Processing-instruction nodes

Accepted processing-instruction tokens become inert DOM nodes using the
tree builder's insertion rules, including the explicit document locations
and template contents. Their checked creation uses the same node and data
budgets as other markup. The pinned html5lib runner passes all 1,792 records,
with four exact expectations updated for the current HTML tokenizer.
[HTML tree construction evidence](HTML_TREE.md#standards-and-reference-data)

## WEB-06 — Frame validity across script turns

The document tracks successful child-link, attribute and character-data
changes. A frame records that revision after animation callbacks and their
promise jobs. A script or checkpoint that changes the document then makes
the ticket ineligible for presentation, even if the host has yet to offer
another frame. The regression covers character data, attributes and
child removal, including an unchanged attribute and a promise-driven edit.
[ADR 0042](adr/0042-scripted-render-state.md)

Frame tickets also validate the host's applied viewport and resource
revision. `HTMLElement.offsetWidth` and `Element.getBoundingClientRect()`
share a document-local geometry snapshot keyed by those two revisions.
The CLI uses its style, image and layout pipeline for both reads. Client
rectangles project border fragments using the painter's transforms.
`DOMRect` and `DOMRectReadOnly` keep their coordinates in private state
traced by the JS heap. The regressions cover transform updates during
parsing, rectangle conversion under collection, and an eight-flush budget
shared with a turn's promise jobs.

`Node.textContent` concatenates descendant text without comments and preserves
UTF-16 code units. Its setter converts before borrowing the document, leaves
removed nodes reachable through their existing wrappers and preserves the old
tree if admitting a replacement fails. Scripted reftests exercise a changed
stylesheet and replacement node, a counter, a timer and capture/bubble order.
The fuzz smoke job covers the event/timer pump and compares scripted pixels to
a freshly parsed reference.

## WEB-06 — Live computed-style read methods (partial)

A held `CSSStyleDeclaration` obtained from `Window.getComputedStyle` is
associated with its element through a rooted weak map. Its `getPropertyValue`,
`getPropertyPriority`, `item` and `length` methods read from the declaration;
value, item, length, named getter and numeric index accesses ask the shared
`LayoutReads` snapshot for the latest successful DOM and applied-input
revisions. The CLI's `LocalLayout` attaches computed longhand and custom
property values from the same `style_tree` call used to construct its layout
boxes, so the style query and geometry do not run competing cascades.
All 110 supported longhands expose camel-cased (including `cssFloat`) and
canonical CSS-named getters on the prototype. The getter function table has
a compile-time size check against `PropertyId::ALL`; a pure unit test verifies
name uniqueness. Numeric indices use the runtime's `LiveIndexAccess` exotic
object with read-only descriptors and live `[[OwnPropertyKeys]]` enumeration.
The indexed object traces the source element; the existing private weak map
retains its declaration-to-wrapper association. Named property assignments,
the empty `cssText` getter and
explicit mutation methods throw `NoModificationAllowedError` for writes. Connected computed-style reads without a host
layout source throw `InvalidStateError`; a connected element absent from an
otherwise valid style snapshot also fails with `InvalidStateError`. Detached
nodes retain their empty values and geometry's no-source fallback is unchanged.

An explicit `ScriptedDocument::apply_resource_completion` host boundary now
commits an already-validated resource result before advancing the applied-input
revision and offering a rendering turn. A failed application leaves cached
values and pending frame tickets intact. This is a narrow host contract:
the scripted local CLI now shares a bounded per-document applied-byte snapshot
between CSS and image loading. A first fetch pins the source bytes or failure;
later dirty style/layout measurements reuse the pinned result instead of
silently rereading changed files. Resource count and aggregate byte budgets
limit the snapshot; each fetch also obeys its own offered byte budget. Static
commands keep their direct-file behavior. A local fetcher can now stage
replacement bytes with the same path containment and byte limits as normal
loads; the applied cache validates entry/aggregate budgets both at staging and
again at atomic commit. Per-URL version checks reject out-of-order commits;
an in-flight first fetch also cannot overwrite a newer published resource. The host can commit those bytes using
`ScriptedDocument::apply_resource_completion`, which invalidates the shared
snapshot and outstanding frame ticket only on success. Hosts can now also
submit staged, non-script-executing commits with `queue_resource_completion`.
They enter the existing `ScriptQueue` as bounded tasks, share the admission
limit with scripts/timers/input, and return `ScriptTurn::ResourceCompletion`.
The pump publishes them after preceding JavaScript checkpoints and before an
already-offered render when the completion is the next eligible task; failed
commits do not invalidate a frame. Shutdown discards pending completions. A CLI integration
fixture stages changed CSS and PNG files, queues them for separate document
turns, and compares actual styles and image geometry. The image-specific
stager uses the existing bounded decoder to reject malformed image replacements
and decoded-pixel budget failures before publication, retaining the old image
and frame revision on those errors. This is still
synchronous first-demand loading: queued *delivery of host-supplied
completions* now works, but there is **no asynchronous fetch/notification
source or automatic resource discovery during individual parser barriers**.
The local scripted CLI now scans the completed DOM for supported linked
stylesheets and image URLs, checks link type/disabled/alternate state and the
first base href, and stages each bounded, policy-approved resource through the
existing document queue one at a time. This avoids retaining an array of large
staged resources. Duplicate candidate URLs per kind are coalesced, parser
candidate counts obey stylesheet/image caps and the normal timer-turn ceiling
still covers timer work interleaved with resource delivery. This is limited to
synchronous **post-parse** resources; CSS imports continue through the
on-demand style loader.

Regression sources: `crates/rustic-engine/tests/frames.rs` (held declarations,
callback argument conversion, microtasks, shared eight-flush quota,
live numeric indices/own keys/descriptors, read-only mutation errors,
absent-renderer/detached semantics and successful/failed host resource
completion ordering for stylesheet/image fixture values) and
`crates/rustic-cli/src/loader.rs` (live local style/class/inline mutations,
custom names, inheritance, detached nodes and indexed enumeration after
stylesheet mutation, stylesheet/image file replacement and deletion without
accidental resource application, plus staged stylesheet/PNG replacement using
the host completion boundary and frame-ticket rejection, plus post-parse
stylesheet/image discovery, deduplication and pinned-resource delivery).
Cache limit,
atomic revalidation, missing-resource and
cancelled-load regressions are in `crates/rustic-cli/src/stylesheets.rs`.
The Linux x86-64 run on Rust 1.99.1 exercises the CLI resource fixtures and
engine frame tests. One fixture deletes a loaded image and replaces its
stylesheet before final PNG output. The scripted render retains its original
pixels. A separate timer test exhausts the script budget and verifies that
the next ready timer remains pending.

CSSOM indexed access, `item()` and JavaScript iteration enumerate supported
longhands in lexicographical order, followed by custom properties. The upstream
property-order test passes. Computed-style methods check receivers and required
arguments before invoking author-defined conversions. The optional pseudo
argument uses the element itself for strings without a leading colon.
The CLI resolves `width` and `height` from the layout fragment selected by
`box-sizing` and uses the computed values for elements without a size-bearing
box. A unitless `line-height` uses the element's computed font size. The CLI
regression covers fractional pixels, transforms, atomic inline boxes, hidden
elements, and a held declaration after its containing block resizes. The
staged-image fixture checks the CSSOM width before and after publication.
The pinned CSSOM `computed-style-001.html` passes all four subtests, including
the percentage-width assertion. The box-model snapshot also resolves the
physical padding and margins of blocks and atomic inlines. Non-auto margins
use the same containing width as the layout solver. This preserves authored
fixed and percentage margins when the placement equation absorbs leftover
space. Shorthand reads combine the four resolved sides for margin, padding
and the three border component shorthands. The pinned CSSOM
`computed-style-005.html` passes both auto-margin subtests and the absolute
inset subtest. Its relative-inset subtest tracks the unresolved `auto` values.
Pseudo-elements, remaining style serialization, real asynchronous
stylesheet/image completion delivery and broader validation remain WEB-06
work under
[ADR 0045](adr/0045-live-computed-style-reads.md). No new capability is
marked complete by this slice.

## WEB-07 — Mutation observers and microtasks

`Document::set_mutation_journal` makes the DOM tree record a
`MutationEntry` for every child-list, attribute and character-data change:
targets, added and removed nodes with their siblings, and previous values.
Entries follow the DOM's record order (a move logs removal then insertion, a
fragment logs its emptying, `splitText` logs the insertion first, "replace
all" logs one record) and are allocated before the edit, so a rejected edit
records nothing. Cross-document moves name nodes by their new IDs in the
destination's journal.

`MutationObserver` (`observe`, `disconnect`, `takeRecords`) and
`MutationRecord` (all nine attributes, static `NodeList`s) are exposed.
`observe` converts `MutationObserverInit` in Web IDL member order, including
an iterable `attributeFilter`, and applies the DOM validation steps;
observing a node again replaces its options and drops the transient
registrations it created. The bindings drain journals when the outermost
binding operation releases the page and before every microtask checkpoint,
find interested observers on the target's inclusive ancestors and queue one
notification microtask. Notification runs observers in creation order with
`(records, observer)` and `this` bound to the observer; an exception is
counted with listener errors. Removals give the removed nodes transient
registrations for their former ancestors' subtree observers until the next
notification. A registration is a private record held by its node through
the joint heap, so observers survive collection through observed nodes,
follow adoption and are collected with them. The scripted document performs
a microtask checkpoint before each parser-inserted classic.
`queueMicrotask(callback)` and `Agent::enqueue_microtask` share the job
queue. `Element.id`, `Element.className` and the `Node` type constants are
also exposed.

[ADR 0047](adr/0047-mutation-observers.md),
[DOM §4.3](https://dom.spec.whatwg.org/#mutation-observers).
Open debt: [TD-150](TECH_DEBT.md#td-150--dead-mutation-observer-registrations-are-dropped-lazily-paid),
[TD-151](TECH_DEBT.md#td-151--mutation-records-for-parser-and-host-edits-resolve-observers-when-drained).

## WEB-07 — Error reporting, event handlers and console

Uncaught exceptions from classic and host scripts, parse and compile
failures (reported as a `SyntaxError`), listeners, timers, animation and
mutation-observer callbacks, `queueMicrotask` callbacks and rejected module
evaluations fire a trusted, cancelable `ErrorEvent` at Window and, unless a
handler cancels it, add an error to the console sink. A report made while
reporting is only logged. `ErrorEvent` and `PromiseRejectionEvent` have
constructors that read their dictionaries in Web IDL order and branded
getters. After each microtask checkpoint the scripted document roots the
rejection tracker's promises and queues one task that fires
`unhandledrejection` (skipped if a handler was attached in time) and
`rejectionhandled` for promises reported earlier; a handler attached during
the event keeps the promise out of the outstanding set. The inline loader
runs those tasks before `DOMContentLoaded` and before readiness becomes
`complete`; a full task queue notifies at once.

Event handler IDL attributes for a subset of `GlobalEventHandlers` exist on
Window, Document and HTMLElement, plus `onunhandledrejection` and
`onrejectionhandled` on Window. Assigning an object appends one ordered
listener record; `null` or a non-object removes it. A `false` return
cancels; Window's `onerror` receives `(message, source, lineno, colno,
error)` and cancels with `true`. A non-callable object handler does
nothing.

`console.debug`, `log`, `info`, `warn`, `error` and `assert` append to a
1,024-message buffer with 8 KiB per message; overflow is counted and cut
messages are flagged. `ScriptedDocument::take_console_messages` drains it
and the scripted CLI prints it to standard error. `Agent::describe_value`
formats values without running page code. The CLI also runs tasks queued
without a deadline before advancing its manual clock.

`Node` gains `nodeName`, `nodeValue`, `parentElement`, `lastChild`,
`previousSibling`, `isConnected`, `hasChildNodes()`, `getRootNode()`,
`contains()`, `isSameNode()`, `compareDocumentPosition()` with its
constants, `replaceChild()` and `normalize()`. `Document::replace_child`
validates in the DOM's order and records the adoption removal and one
combined entry, including for `replaceChild(x, x)`.

[ADR 0048](adr/0048-error-reporting-and-event-handlers.md),
[HTML §8.1.4.7](https://html.spec.whatwg.org/multipage/webappapis.html#runtime-script-errors),
[HTML §8.1.5.7](https://html.spec.whatwg.org/multipage/webappapis.html#unhandled-promise-rejections).
Open debt: [TD-152](TECH_DEBT.md#td-152--error-reports-lack-source-locations-and-console-formatting),
[TD-153](TECH_DEBT.md#td-153--event-handler-content-attributes-and-remaining-handler-names).

## WEB-07 — Focus, text controls and forms

The main document has one focused area. `focus()`, `blur()`, `click()` and
`tabIndex` are on HTMLElement; `activeElement` and `hasFocus()` on
Document. Focusable areas are HTML elements with a valid `tabindex`,
`a`/`area` with `href`, `button`, `select`, `textarea`, `summary` and
non-hidden inputs, minus disabled controls. Focus changes fire `change` for
an edited text control, then `blur` and `focusout`, then `focus` and
`focusin`, with `relatedTarget`. Trusted clicks focus the nearest focusable
inclusive ancestor or the viewport before `click`; an uncanceled Tab or
Shift+Tab follows positive `tabindex` order, then tree order, and wraps.

`HTMLInputElement`, `HTMLTextAreaElement`, `HTMLButtonElement` and
`HTMLFormElement` are exposed. Values live in GC-traced records keyed by
the wrapper, with HTML value sanitization for text, search, tel, password,
url, email and number. Trusted keys edit a text control at the end of its
value between a cancelable `beforeinput` and `input` InputEvent, respect
`maxlength`, `readonly` and `disabled`, insert line breaks in a textarea,
and run implicit submission on Enter in a single-line input. Form owners
come from the `form` attribute, the nearest form, or the parser's form
element pointer, which `Document::associate_parser_form` records for
listed controls outside the form (TD-31 paid; style uses it too).

`ValidityState` computes `valueMissing` (with radio groups),
`typeMismatch` for email and url, `tooLong` and `tooShort` after user
edits, range underflow and overflow, and custom errors; `willValidate`,
`validationMessage`, `checkValidity`, `reportValidity` and
`setCustomValidity` follow HTML. `requestSubmit`, submit buttons and
implicit submission validate unless `novalidate` or `formnovalidate` is
set, fire `invalid` and a cancelable `SubmitEvent`, and record a
`FormSubmission` (form, submitter, method, action, entry list) that hosts
take with `ScriptedDocument::take_form_submissions`; at most 64 wait, and
more are counted as dropped. `submit()` skips validation and the event;
`reset()` fires `reset` and restores values and checkedness. `elements`
is a live HTMLCollection. `FocusEvent`, `InputEvent` and `SubmitEvent` have
constructors. The `form-validation` scripted reftest is the M5 demo.

[ADR 0049](adr/0049-focus-and-forms.md). Open debt:
[TD-154](TECH_DEBT.md#td-154--form-and-focus-gaps-outside-the-m5-scope).

## WEB-07 — ResizeObserver in rendering turns

`ResizeObserver`, `ResizeObserverEntry` (`target`, `contentRect`,
`borderBoxSize`, `contentBoxSize`, `devicePixelContentBoxSize` as frozen
arrays) and `ResizeObserverSize` are exposed. After a rendering turn's
animation frame callbacks, the scripted document gathers observations
whose observed box changed, broadcasts them per observer in creation order
with `(entries, observer)`, repeats for deeper targets, and reports
"ResizeObserver loop completed with undelivered notifications." when some
were skipped; a checkpoint follows before rendering. Sizes come from
`LayoutGeometry::box_sizes` (content box, border box, padding offset) in
the shared layout snapshot; the CLI fills it from block fragments.

[ADR 0050](adr/0050-resize-observer.md). Open debt:
[TD-155](TECH_DEBT.md#td-155--resizeobserver-lifetime-and-geometry-approximations).

## WEB-09 — Initial Window conformance baseline

The original M5 gate ran pinned upstream `testharness.js` against 59 Window
WPT files. At that checkpoint it recorded 342 subtests, including 272 passes
and 70 expected failures. The [current selection](SCRIPTING.md#pinned-window-web-platform-tests)
is maintained separately. The runner checks vendored files by digest and
fails if a subtest name, result or failure diagnosis changes.
Body replacement, legacy event creation and headless visibility resolved 11
failures from the first run, including nested dispatch and animation callbacks.
Native regressions cover body adoption, failure atomicity, event initialization
and visibility for detached documents.
Checked outward adoption of completed or detached subtrees resolves the two
detached-document event propagation cases without moving parser-held identities.
Five upstream CSSOM View files cover script layout reads. They add seven
passes and two expected failures for empty-inline coordinates.
[Pinned Window WPT results](SCRIPTING.md#pinned-window-web-platform-tests)

## DOC-03 and DOC-04a — Document-owned tree core

Implemented in `rustic-dom`, depending only on `rustic-base`:

- Protected document root, elements, text, comments and document type nodes.
- Parsed namespace/prefix/local-name storage; stable ordered attributes keyed by namespace/local name.
- UTF-16 text and values, including unpaired surrogates, with no implicit lossy conversion.
- Read-only node inspection; only the owning document edits links and payload accounting.
- Same-document insert-before, append, reorder and detach; validation precedes unlinking.
- Document root/doctype ordering, cycle prevention, child-kind rules and subtree depth checks.
- Per-document live-node and retained-string budgets, including detached nodes.
- Explicit iterative subtree destruction; slots reuse new generations and retire at generation exhaustion.
- Stack-free preorder traversal, restricted to the selected attached or detached subtree.

Validation covers invalid/foreign/stale handles, generation exhaustion, root
protection, no-op/self moves, invalid references, failure atomicity, exact budgets,
namespace attribute replacement, and a 1,500-edge tree. A seeded 1,500-operation
mutation test compares every parent/child/sibling link with an independent model
using ordered vectors instead of the implementation's sibling links.

The internal model follows the supported node hierarchy and tree concepts from
the [DOM Standard](https://dom.spec.whatwg.org/#concept-node-tree) and
[mutation algorithms](https://dom.spec.whatwg.org/#concept-node-ensure-pre-insertion-validity),
reviewed 2026-11-07 against the living document last updated 2026-11-04. This is
not a conformance claim: public DOM APIs, shadow trees, mutation
records/observers and script bindings remain unimplemented. General fragments,
processing instructions, CDATA sections, cloning and adoption are DOC-04c below. Internal parsed names do not perform the
validation or case normalization required by future public `createElement*` APIs.

Detachment retains node identity and data. Explicit destruction is a separate
engine operation that invalidates all handles in that subtree; it is not the
semantics of JS-visible DOM removal and will not replace future tracing GC.
String budgets account for UTF-8 names and UTF-16 payload length, not allocator
capacity/overhead, caller buffers, or total process memory. `Box<Node>` keeps live
node allocations stable even when the slot table grows. Resource limits are
checked before logical mutation; process-wide allocation failure is not a
recoverable guarantee.

## DOC-04b — Checked character-data storage edits

Text/comment values now support UTF-16 range replacement, raw-unit append and
direct UTF-8 append, with checked offsets, clamped counts and overflow handling.
The document preflights its shared payload budget and reserves capacity before
changing content/accounting. Private growable storage reuses capacity for parser
text coalescing; it preserves lone surrogates, cloned snapshots, node identity
and links. Existing whole-value replacement keeps its return-value contract.

Eight focused tests cover exact shared budgets, rejected edits, detached-node
charges, deletion/destruction, invalid handles/kinds/offsets, surrogate edits and
4,096 chunked appends. A 2,500-operation independent UTF-16 model checks accepted
and rejected edits after every step; a separate arithmetic test covers impossible
length/byte overflow without large allocations. [DOM.md](DOM.md) defines the
contract, specification reference, capacity accounting and remaining web APIs.

These primitives support the initial tree builder described below; they are not
a full `CharacterData` implementation. Live ranges, mutation records/observers and
bindings remain pending. No additional whole-engine capability gate is completed.

## DOC-04c — Full node kinds, cloning, adoption and lifecycle

`rustic-dom` now has every DOM tree node kind (shadow roots came with CSS-07b): free-standing
`DocumentFragment`s, `ProcessingInstruction` (XML `Name` target, data without
`?>`) and `CdataSection` (data without `]]>`) join documents, doctypes, elements,
text and comments. Processing-instruction and CDATA data use the checked
character-data edits; a processing instruction's target stays fixed and charged.
Inserting any fragment, including template contents, moves its children in
order after validating all of them. Pre-insert checks follow the DOM step
order, and the ancestor check walks host-including ancestors, so a template can
no longer be inserted into its own contents.

`clone_node(node, deep)`, `adopt_node(source, node)` and `clone_document()` share
an iterative snapshot-then-materialize engine. Templates get their own contents
(filled when deep). Adoption copies the subtree into the target with new IDs,
destroys it in the source and returns an old-to-new ID map (TD-16). Any node,
data, depth or allocation failure rolls back what was created, so both documents
stay unchanged. `ReadyState` adds the document lifecycle: parser documents start
`Loading` and only move forward; script-style documents start `Complete`.
[ADR 0011](adr/0011-fragments-cloning-adoption.md) records the design and
[DOM.md](DOM.md) the contracts. The HTML parser does not yet set readiness, and
live ranges, mutation records and the inert template owner document are pending.

Sixteen tests in `tests/node_kinds.rs` and `tests/adoption.rs` cover fragment
moves, atomic rejection, step order, host-including cycles, kind validation and
accounting, deep/shallow clones, limit failures in both documents, ID maps,
stale source IDs, document cloning and readiness. `dom.nodekinds` and
`dom.adoption` are complete.

## DOC-04a — Deterministic inspection

`Document::dump_tree` now emits a preorder diagnostic dump of one valid subtree,
with a caller-provided output byte cap. It omits IDs and allocation history,
preserves attribute order, quotes names and values, and escapes unpaired UTF-16
surrogates, control characters and line separators. A failed dump returns no
partial string. The format is a development diagnostic, not HTML serialization
or a stable embedding protocol.

Golden output tests compare independently constructed documents with different
allocation histories. Other tests cover exact output limits, Unicode escaping,
invalid roots, sibling/detached-node exclusion and escaped names.

Run a real constructed-tree demonstration:

```sh
cargo run --locked -p rustic-dom --example tree
```

The example creates a doctype, HTML/body nodes, an attribute, mixed Arabic/Latin
text and an SVG-namespaced node. There is no parser involved; the separate
parser-backed `dump-dom` command arrived with DOC-07.

## DOC-02a — URL records, parsing and origins

`rustic-url` now implements immutable URL records, original special/generic URL
and reference parsing, ASCII and Unicode (UTS #46 IDNA) hosts, IPv4/IPv6,
encoding/serialization and structured origins. It depends only on `rustic-base`;
IDNA uses generated Unicode 17.0.0 tables (see [URL.md](URL.md)). File/blob URLs
return explicit unsupported errors. Limits and cooperative cancellation are integrated;
the supplied base is immutable even on failure. Debug/error output omits userinfo
and private URL payloads.

DOC-02b adds `file:` URLs and validation-error diagnostics; see the section below.

Tuple origins compare canonical scheme/host/port. Opaque origins have unique
process-local identity; `null` is never compared as authority. Each URL-origin
derivation for a non-tuple URL is fresh, while cloning an assigned `Origin`
retains its identity. Document inheritance and navigation authority remain future
work, separate from URL parsing.

Eleven focused regression tests cover canonicalization, references, addresses,
origin equality/hashing, resource boundaries, cancellation and sensitive debug
output. An offline WPT-data runner passes 685 statically selected cases from 899
upstream records: 443 positive, 242 negative, 214 excluded. The exact revision,
source/generated digests, indices, license, selection rules and untested fields
are recorded; this is not whole-WPT or complete URL conformance. See [URL.md](URL.md)
for contracts, evidence and the runnable `resolve` example.

## DOC-02b — File URLs and URL validation diagnostics

`rustic-url` now parses `file:` URLs with the standard's file, file slash and file
host states: empty/`localhost` hosts, UNC-style hosts, Windows drive letters
(including `C|` and drive letters in the host position) and resolution against
file bases. The rules are platform-independent; parsing does not touch the file
system, and file URLs get a fresh opaque origin. `ParseError::UnsupportedFile` is
gone. Native path conversion and access policy remain loader/platform work.

`UrlParser::parse_with_diagnostics` returns the unchanged parse result plus up to
64 standard-named validation errors with byte offsets into the original input,
covering the URL parser, host code points and all IPv4/IPv6 errors. IDNA-specific
errors arrive with the IDNA adapter.

Evidence: the pinned WPT subset grew from 685 to 815 cases (all 130 file cases
pass), then to 887 once IDNA allowed the 72 non-ASCII records (only 12 blob
records remain excluded), every expected failure there yields a diagnostic, two new
file tests and eight diagnostics tests in `rustic-url`, and the URL fuzz target
now also uses file bases and checks diagnostic offsets and result equality.

## DOC-05a — Incremental HTML input, tag and declaration states

`rustic-html` now implements explicitly UTF-8 streaming input and the initial
data/tag/attribute tokenizer with comments, doctypes and processing instructions.
BOM stripping, invalid-sequence replacement and
CR/CRLF preprocessing survive arbitrary byte boundaries. Token grouping is
deterministic across feeds. Names use ASCII case normalization; attributes retain
source order and the first duplicate. Supported syntax errors have bounded
diagnostics and recovery. EOF, budgets and cancellation have defined terminal behavior.

Twenty-nine focused integration tests include every two-byte input compared with a separate
whole-buffer decoding/preprocessing oracle, fixed expected tokens/errors, all
fixture split positions, one-byte feeds, exact budgets and poisoned/closed stream
checks. One compiled rustdoc example and a runnable `tokenize` example accompany
the crate. See [HTML.md](HTML.md) for specification references, resource units,
diagnostic offsets and API contracts.

Comment/declaration, doctype and processing-instruction states have separate
modules. Doctype fields distinguish absent and empty identifiers and preserve the
force-quirks recovery rules. Invalid declarations/targets recover as bogus
comments; HTML-context CDATA has defined recovery. Token payload limits now cover
all markup, including keyword fallback and instruction-to-comment conversion.

An offline corpus test passes 1,079 statically selected html5lib cases from 1,846
records in five files, with complete token fields and ordered error codes checked.
It also passes 16,539 two-chunk splits and 1,079 one-byte runs, comparing local
diagnostic offsets across feeds. Provenance, exclusions, notices and untested
fields are pinned; the importer has three Python tests. This begins DOC-08's
corpus work without claiming full tokenizer conformance or fuzzing.

DOC-05a's initial data/tag/comment scope is complete. Its capabilities describe
their declared tested scope; full tokenizer/tree construction remains unfinished.

## DOC-05b (partial) — Character references

Named/numeric references now expand in data and quoted/unquoted attributes, with
longest-name matching, legacy attribute ambiguity, Unicode/control recovery and
EOF handling. Expanded characters are appended as data rather than retokenized.
The original lookup/state machine uses a bounded name probe and constant-size
numeric accumulator, with decoded-payload budgets and cooperative cancellation.

Eleven new focused tests cover state restoration, offsets, decoded markup/quotes,
two-scalar values, malformed prefixes, large numbers, exact budgets and poisoned
streams. An offline reference corpus passes all 4,626 upstream cases with zero
exclusions, plus 43,069 two-chunk splits and 4,626 one-byte runs. The declaration
subset remains unchanged. Generated WHATWG standard data has 2,231 names, a
pinned source snapshot/digests, a reproducible generator and retained notice.
See [HTML.md](HTML.md) for algorithms, provenance and untested contexts.

`html.references` is complete for its algorithmic scope. Foreign-content CDATA,
broader tree construction and loading remain pending. No full-parser claim is made.

## DOC-05b — Text modes and token-at-a-time drive

RCDATA, RAWTEXT, script-data escape/double-escape and plaintext states are now
implemented in a focused text module. Appropriate end-tag matching preserves
original spelling on fallback and bounds probes by the known context; long
nonmatching names/keywords stream as literal text. EOF/null behavior is explicit.

The pull driver separates input submission/closure from token delivery, allowing
mode feedback at a delivered start-tag boundary within the same queued chunk.
Input ownership, amortized compaction, token queuing and lifecycle live apart from
syntax state modules. Invalid control operations preserve state; fatal processing
errors terminate it. Collecting feed/finish helpers remain available. [ADR 0008](adr/0008-tokenizer-drive.md)
records this contract and pending script reentry/encoding/fragment controls.

Thirteen focused tests cover exact token behavior, same-chunk feedback, queued
append/read order, chunk invariance, long probes, limits, cancellation and lifecycle.
A pinned text corpus passes 109 selected records in 282 contexts, with 1,902
two-chunk splits and 282 one-byte runs. Unicode fixture adaptation preserves an
intentional leading U+FEFF without changing the byte decoder's BOM contract.
Earlier declaration/reference selections still pass. The importer and manifest
checker account separately for records, selected contexts and omitted states.

`html.textmodes` completes its declared four-mode scope. DOC-05b's broader encoding
work, foreign-content CDATA, broader tree construction and the corpus/fuzz gate remain
pending. The new example demonstrates tokenizer feedback, not a document parser.

## DOC-06a — Initial document construction subset

`HtmlDocumentParser` now owns the tokenizer and a checked DOM until successful
EOF. Initial/before-html/before-head/head/noscript/after-head/text modes create
explicit/implied shell nodes, select text contexts and compute compatibility
mode. A small body subset adds p/div/span/br/hr/plaintext, paragraph/end-tag
recovery, repeated html/body attribute merging, text coalescing and post-body
recovery. Syntax families, driver lifecycle and DOM mutation remain separate.

Fatal errors discard private partial trees and poison the parser; unsupported
body families, templates, framesets and instruction nodes fail explicitly.
Scripting is disabled and input is fixed UTF-8. [ADR 0009](adr/0009-parser-owned-construction.md)
records ownership, and [HTML_TREE.md](HTML_TREE.md) lists exact accepted/rejected
constructs, diagnostics, resource contracts and pending web integration.

Sixteen focused tests cover fixed trees, text-mode feedback at all byte splits
and three token sizes, attribute/whitespace/paragraph recovery, exact DOM and
diagnostic budgets, Unicode, unsupported inputs, cancellation and lifecycle.
A pinned 45/112-record tree subset passes complete-tree comparisons, all 905
two-chunk splits and 45 one-byte runs. Offline regeneration retains the complete
upstream source, source/fixture digests, selection counts and MIT notice. Four
Python regressions and ordinary repository checks validate importer provenance.

`html.tree` is now visibly in progress in the README map; broad body rules,
tables, formatting, templates, foreign content, script reentry and the full
corpus/fuzz gate remain unfinished. No new completion credit is awarded yet.

## DOC-06b — Complete document tree construction

The tree builder now implements all 21 document insertion modes: the full body
rules, the list of active formatting elements and adoption agency, tables with
pending character tokens and foster parenting, the current customizable-select
rules, templates with a template-mode stack, framesets, and SVG/MathML foreign
content with name/attribute adjustment and integration points. The tokenizer
gains CDATA sections, enabled per token by the tree builder. `rustic-dom` gains
template contents fragments owned by their template ([ADR 0010](adr/0010-template-contents.md)).
Body, table, template and frameset constructs no longer return `Unsupported`;
only processing-instruction tokens do. Scripting remains disabled.

All 57 top-level html5lib tree-construction files at the pinned revision are
vendored with a digest manifest. **1,580 of the 1,584 document records** that do
not need fragments, scripting or instruction nodes pass complete-tree comparison
for unbroken input, all 70,993 two-chunk splits and one-byte feeds; the four
explicit known failures need `selectedcontent` mirroring. Focused tests cover
template ownership and 20,000-deep template nesting, CDATA permission, foreign
adjustments, foster parenting, adoption, framesets and newline skipping. The
earlier 45-record subset and its generator are replaced by the full runner.
See [HTML_TREE.md](HTML_TREE.md) for exact boundaries.

`html.tree` and `html.tables` are complete for document parsing. The fragment
parsing algorithm, scripting/reentry, encoding restart, `selectedcontent`,
processing-instruction nodes and the fuzz gate remain open.

## DOC-06c — HTML fragment parsing algorithm

`HtmlFragmentParser` runs the WHATWG fragment parsing algorithm for an HTML, SVG
or MathML `FragmentContext` (with optional attributes), sharing the document
parser's tree builder, budgets, lifecycle and failure atomicity through one
private driver. The context selects the tokenizer state (no last start tag) and,
standing in for the scratch `html` root, the reset insertion mode; a `template`
context pushes "in template" and a `form` context is the form pointer. The
adjusted current node now drives HTML/foreign dispatch, CDATA permission
(including before the first token, a case the corpus does not cover) and foreign
element namespaces. Fragment-case rules cover `</html>`, `</frameset>` and
`input`/`select` in a `select` context; foreign breakout now reprocesses with
the insertion mode's rules as the standard says. `ParsedFragment::root()` is the
scratch `html` element whose children are the fragment; the detached context is
destroyed at EOF.

**All 192 html5lib fragment records** now pass for unbroken input, every
two-chunk split and one-byte feeds, so the tree runner passes 1,772 of 1,776
runnable records (74,661 splits); the four known failures remain document
`selectedcontent` records and only 16 scripting/instruction records are
skipped. Seven focused tests cover tokenizer states, the absent context node,
table/template/select/form and foreign contexts, integration points, CDATA,
splits, budgets, cancellation and lifecycle. A fourth fuzz target,
`html-fragment`, picks one of 28 contexts per input; 300,000 mutated executions
found no failures. See [HTML_TREE.md](HTML_TREE.md). DOM-string/UTF-16 fragment
input and `innerHTML` bindings remain future work.

## DOC-06d — `selectedcontent` mirroring

The tree builder now tracks option selectedness for single-selection selects
(the last option inserted with `selected`, otherwise the first non-disabled
option) and runs "maybe clone an option into selectedcontent" when an option
leaves the stack of open elements, including the stop-parsing pops at EOF. The
selected option's children are deep-cloned with `Document::clone_node` (DOC-04c)
into the select's enabled `selectedcontent` (none for `multiple`, or when the
first one sits in a nested select), replacing earlier mirrored contents. Clones
consume the ordinary node and payload budgets; a limit failure is fatal like any
other DOM failure. Selectedness is evaluated when the parser notices the pop, at
the end of the token that caused it, which yields the same final tree.

The four `webkit02.dat` records that were known failures now pass, so **all
1,776 runnable html5lib tree records pass** at every split and `KNOWN_FAILURES`
is empty. Two focused tests cover default/explicit/disabled selection,
`multiple`, clone independence and exact node budgets with mirrored clones.
Mirroring after parsing (user selection changes, script-set `selected`) is DOM
element behavior for the bindings milestone.

## DOC-07 — Bounded local loader and `dump-dom`

`rustic dump-dom [OPTIONS] [--] <file>` loads exactly one local file granted on the command line and prints the
deterministic `Document::dump_tree` output. The loader lives in
`rustic-cli/src/loader.rs` and only calls the public `HtmlDocumentParser`
feed/finish API; it adds no tree-construction rules of its own.

Arguments with a URL scheme of two or more characters (`https:`, `file:`,
`data:`, `about:` and similar) are rejected before any filesystem access;
single-letter prefixes stay paths for Windows drives. Directories, devices and
FIFOs are rejected from metadata before opening and again through the handle.
The file is read in fixed chunks (default 64 KiB) and never buffered whole. Its
byte limit (default 8 MiB) is checked from metadata and enforced while reading,
and also becomes the tokenizer's raw input budget. Parser token/node/depth/
payload/diagnostic limits keep their defaults, and dump output is capped at
64 MiB. Because exceeding a parser resource limit fails the whole load, large or
deep pages can raise `--max-nodes` and `--max-depth` (default 256).
`--max-diagnostics` (default 1,024, applied to tokenizer and tree recoveries
separately) only bounds retained recoveries; later ones are counted, not fatal;
`--max-input-bytes`, `--max-output-bytes` and `--chunk-bytes` set the rest. Cancellation is checked between reads. Any failure prints nothing on
stdout: usage/URL errors exit 2, load/parse/budget failures exit 1. Unsupported
constructs (processing instructions) fail explicitly rather than dumping a partial
tree. No network, script, subresource, encoding sniffing or base-URL resolution occurs.

Nine loader unit tests cover URL/path classification, exact file and dump byte
limits, chunk-size invariance at every size up to the input length, parser
budgets, directories, `/dev/zero`, missing files, zero limits
and cancellation. Eight CLI tests compare a malformed fixture against a checked
snapshot for 19 chunk sizes and check URL rejection, usage errors, exact budgets,
configurable depth/diagnostic/node limits and clean failures. `html.loader` is complete for this scope; tree coverage
still grows with DOC-06.

## DOC-08 — Parser fuzz targets and CI smoke job

`rustic-fuzz` is a dependency-free, deterministic mutation fuzzer in safe,
portable Rust (standard library only, so it builds on every supported host). It
is blind, not coverage-guided: coverage engines and sanitizers stay behind the
[dependency review](DEPENDENCIES.md). Five targets check crash-freedom at
default budgets plus a differential invariant:

| Target | Invariant beyond "no panic, no hang" | Seeds |
| --- | --- | --- |
| `html-tokenizer` | Tokens and diagnostics match the unbroken input for a two-chunk split, fixed-size chunks and (up to 512 bytes) one-byte feeds | Checked-in pages plus all 1,792 html5lib tree `#data` inputs |
| `html-document` | The same feed plans yield the same dump or the same `ParseError`; completed trees always dump; a fresh parser never reports a lifecycle error; a cancelled parser never completes | Same as above |
| `html-fragment` | The same feed-plan equality for fragment parsing, with one of 28 HTML/SVG/MathML contexts chosen from the input's fingerprint (added with DOC-06c) | Same as above |
| `css` | Token spans are ordered, nonempty, on character boundaries and cover all non-comment input; stylesheet and nested block parsing are total and deterministic (added with CSS-01); typed longhands serialize to a fixed point (CSS-03) | Checked-in sheet plus the css-parsing-tests inputs |
| `css-selector` | Every valid selector list serializes to a fixed point with equal specificities and selects the same elements of a fixed document in HTML, quirks and XML modes (added with CSS-02) | Checked-in selectors plus the pinned `An+B` inputs |
| `css-cascade` | Styling a fixed document with an arbitrary author sheet is total and unchanged by splitting the sheet, repeating it or adding an empty user sheet (added with CSS-04); computed values stay finite and the style dump always succeeds (CSS-05) | The `css` seeds |
| `css-invalidation` | A fixed document styled with an arbitrary sheet and mutated by a script of up to 96 attribute, insertion, removal, move, text and container size changes restyles incrementally to exactly a full restyle (added with CSS-06) | The `css` seeds |
| `css-media` | Media query list serialization is a fixed point after one round and the reparsed list matches the same desktop, phone, print and zero-size environments; the same input as an `@container` prelude also serializes to a fixed point with unchanged names, axes and results (added with CSS-06) | `corpus/css-media` |
| `url` | Parsing with no base and five pinned bases is total; every success reserializes to a fixed point and an equal record | Inputs and bases of the pinned WPT URL cases |

Feed plans come from the input's FNV-1a fingerprint, so a saved file replays the
same check alone. Each input runs on a fresh worker thread with a time limit;
panics are caught at the thread boundary and a timeout abandons the worker and
fails the run. A campaign replays every seed and saved regression, then applies
seeded SplitMix64 byte mutations (bit flips, interesting bytes, range
deletion/duplication/reversal, cross-seed splicing and target dictionaries). The
first failure is minimized by chunk deletion (timeouts are kept as found) and
saved as `<target>/<kind>-<fingerprint>.bin` with a note holding the seed,
iteration and replay command. `rustic-fuzz replay` re-runs any saved file.

The required CI job **Parser fuzz smoke** replays all seeds and runs 20,000
fixed-seed mutations per target, uploading reproducers on failure; a separate
nightly/dispatchable `Fuzz` workflow runs ten-minute campaigns per target with a
fresh seed and is not a merge gate. Five harness tests inject panicking,
violating and hanging targets to check classification, minimization, reproducer
contents, seed-first stopping and per-seed determinism, and replay every seed of
every target; unit tests pin the generator, mutation bounds and literal
decoding. Before landing, 1.2 million mutated executions over five seeds found
no failures, so `regressions/` is empty. That is evidence of robustness at the
tested depth, not proof of absence of defects.

## DOC-09 — DOM/host tracing prototype and DOM conformance gate

DOC-09 first tested the DOM side of the tracing contract against a prototype
`HostHeap` inside `rustic-dom`
([ADR 0012](adr/0012-dom-tracing-prototype.md), [DOM.md](DOM.md)). JS-03
replaced that stand-in with the real JavaScript heap: the DOM keeps tree
marking (`tree_marks`, `mark_tree`, `sweep_unmarked_trees`), and
`rustic-bindings` runs the shared collection. The rules are unchanged: holding
any node keeps its whole tree; a template and its contents keep each other; the
document's tree is always live; unreachable parentless trees are destroyed
through `destroy_subtree` (their IDs go stale).

The gate half adds `Document::check_invariants`, a linear structural checker,
and `tests/conformance.rs`, which runs all 25,230 (parent, node, reference
child) combinations over a fixture with every node kind, connected and detached
trees, template contents and four free fragments against an oracle transcribed
from the DOM Standard's pre-insert steps (reviewed 2026-11-08). It checks the
exception class and step precedence, resulting child order, unchanged trees after
a rejection and invariants after every call. It found and this change fixes two
gaps in `insert_before`: the document node was rejected before the ancestor and
reference steps, and re-inserting the existing document element or doctype into
the document was accepted as a reorder instead of `HierarchyRequestError`. The
`html-document` and `html-fragment` fuzz targets now also check invariants on
every completed tree; 600,000 mutated executions found no violations.

Ten tracing tests cover rooted detached trees, wrapper/listener cycles, connected
nodes keeping objects, template liveness both ways, engine destruction and
adoption pruning, foreign/stale/node-to-node rejections, exact limits, a
100,000-object ring through a 256-deep chain, and 200 seeded graphs compared with
an independent fixpoint model. A unit test corrupts links, kinds, accounting,
parent cycles and document order to show the checker detects each. Not covered:
a real JS heap, multi-document heaps, incremental collection, replace/remove
algorithms (no such APIs yet) and web-platform-tests, which need bindings.
## CSS-01 — CSS syntax tokenizer and parser

`rustic-css` implements CSS Syntax Level 3 tokenization, component values and
the stylesheet/rule-list/rule/declaration/block-contents/component-value entry
points, with CSS Nesting's block contents (declarations, at-rules and nested
qualified rules) and byte spans on every token, value, rule, declaration and
diagnostic. Rule blocks stay raw component values; `parse_block_contents` reads
them on demand. Input/token/nesting limits and cancellation are fatal with no
partial result; diagnostics are bounded with a dropped count. The algorithms are
iterative and the nesting limit bounds result depth.

The vendored CC0 css-parsing-tests corpus passes **139 of 149** cases (9
unicode-range cases excluded, 1 documented 2021-vs-Nesting difference) after the
adaptations listed in [CSS.md](CSS.md). Eight focused tests cover spans,
escapes, recovery, numbers, nested blocks, exact limits, cancellation and entry
point errors; a fifth fuzz target, `css`, checks span coverage and totality
(300,000 executions, no failures). Byte-stream encoding, properties and the
cascade are later CSS tasks.

## CSS-02 — Selectors, specificity and matching

`rustic-css` now parses Selectors Level 4 syntax from component values: type,
universal, ID, class and attribute selectors (all operators, `i`/`s` flags and
`@namespace` prefixes), the four combinators, the structural pseudo-classes
including `:nth-child(An+B of S)`, `:is()`/`:where()` (forgiving) and `:not()`,
`:scope`, the link and user-action pseudo-classes, and five pseudo-elements.
Unsupported syntax (`:has()`, `&`, `||`, form-state pseudo-classes and others)
is rejected with an error kind and span. Specificity follows Selectors 4, and
CSSOM serialization is a tested fixed point. `parse_an_plus_b` implements the
CSS Syntax microsyntax on tokens: all **128** pinned `An+B.json` cases pass.

The new `rustic-style` crate matches selectors over an `ElementView` trait, with
`DomElement` for `rustic-dom` documents and `query_selector_all`. Matching
honors HTML-document case rules (including HTML's legacy case-insensitive
attribute values), quirks-mode IDs and classes, XML documents and `:scope`. It
runs right to left with an explicit stack and restart pruning, so neither long
selectors nor deep descendant chains recurse or backtrack exponentially. A sixth
fuzz target, `css-selector`, checks serialization and matching invariants
(600,000 executions, no failures). `:nth-*` sibling counting is uncached
(TD-20). See [CSS.md](CSS.md#selectors).

## CSS-03 — Typed property values

`rustic-css` parses `<color>` (named, hex, `rgb`, `hsl`, `hwb`, `lab`, `lch`,
`oklab`, `oklch` and `color()` with `none`), `<length>` (absolute,
font-relative and viewport units) and `<length-percentage>`, and turns
declarations into typed longhands for `display`, colors, margins, padding,
borders, sizes, `box-sizing` and font basics, expanding the box shorthands and
applying CSS-wide keywords. Every longhand has an initial value and an
inheritance flag. All **8,041** pinned css-parsing-tests color cases pass (76
within a float tolerance, because the expectations used 32-bit floats). Math
functions, `var()` and the wider property catalog are still open, so
`css.properties` has two of four steps. See [CSS.md](CSS.md#property-values).

## CSS-03b — Math functions

`rustic-css` parses `calc()`, `min()`, `max()` and `clamp()` in every
supported `<length>`, `<length-percentage>` and `<number>` slot: a bounded
recursive-descent parser (32 levels, 1,024 nodes) builds a calculation tree,
type-checks it against its context and simplifies it per CSS Values 4 §10.10,
and specified values serialize per §10.12. `rustic-style` computes trees with
pixel lengths and clamps single results to the property's range; a mix of
pixels and percentages stays a calculation for layout. Degenerate results are
censored (NaN to 0, infinities to the largest finite value). Typed division,
the Level 4 stepped/trigonometric/exponential functions and math functions in
colors are not supported yet. See [CSS.md](CSS.md#math-functions).

## CSS-03c — Property catalog

`rustic-css` adds typed longhands for positioning (`position`, the four
offsets, `z-index`, `float`, `clear`), `overflow-x`/`-y`, `visibility`,
`opacity`, `vertical-align`, text (`direction`, `text-align`, `text-indent`,
`text-transform`, `letter-spacing`, `word-spacing`, `white-space`,
`text-decoration-line`/`-style`/`-color`), fonts (`font-variant-caps`,
`font-stretch`) and the seven list-valued background longhands, with the
`inset`, `overflow`, `text-decoration`, `font` and `background` shorthands
(67 longhands in all). `rustic-style` computes them (blockification of floats
and absolutely positioned boxes, overflow pairing, `match-parent`, background
positions as offsets) and the HTML user-agent sheet uses them for `pre`,
links, decorations, `sub`/`sup`, table alignment and `dir`. Gradients, system
fonts and the Text 4 `white-space` longhands (TD-27) remain. `url()` values
resolve against their sheet's base URL (TD-26, paid). See [CSS.md](CSS.md#property-values).

## CSS-04 — Cascade and inheritance

`rustic-style` turns stylesheets into cascade-ready rules (`StyleSheet::parse`,
with diagnostics for every dropped rule, declaration or unsupported at-rule and
`@namespace` support) and computes each element's specified style: origin and
importance tiers, style attributes, specificity, order of appearance, the
CSS-wide keywords including `revert` across origins, and inheritance.
`style_tree` styles a document subtree. Computed values are CSS-05, so
inheritance passes specified values for now. The same change paid TD-21:
nested `:is()`/`:where()`/`:not()` matching is memoized per element and no longer
exponential. A seventh fuzz target, `css-cascade`, checks cascade invariants.
Cascade layers, shadow encapsulation and animation origins remained for
CSS-07b. See [CSS.md](CSS.md#cascade).

## CSS-07b — Cascade layers, shadow-tree contexts and animation origins

`@layer` statements, named and anonymous blocks and nested layers parse into
per-sheet layer lists; the cascade merges them per origin and tree into a layer
tree and applies the layer criterion with the important reversal, and
`revert-layer` now rolls back by layer (style attributes and the animation
origin act as their own layers). The animation and transition origins have
their tiers, fed through `StyleInputs` once an animation engine exists.
`rustic-dom` gained shadow roots (`attach_shadow`, owned like template contents
through destruction, adoption, dumps, tracing and invariants), and the cascade
gained encapsulation contexts: sheets belong to a tree, `:host`/`:host()`
style the featureless host from inside, outer normal and inner important
declarations win, `<style>` elements in shadow trees style their tree, and
`style_tree` walks shadow-including order with shadow trees inheriting from the
host. `css.cascade` is complete and `dom.shadow` has one of four steps. Slot
assignment is pending, so light children of a host inherit from the host
(TD-23). See [CSS.md](CSS.md#cascade) and [DOM.md](DOM.md#shadow-roots).

## CSS-08 — Declared CSS conformance gate

`tools/import_wpt_css_tests.py` extracts the literal `test_valid_value`,
`test_invalid_value`, `test_valid_selector` and `test_invalid_selector` calls
from a pinned WPT checkout (2,916 cases; 219 non-literal calls counted, not
guessed) and `tests/wpt_conformance.rs` runs the in-scope ones: 1,115 of
1,455 pass, and every other in-scope case is listed with a reason in a ratchet
expectation list. Four serialization bugs the gate found were fixed first.
`css.conformance` is complete. See [CSS.md](CSS.md#conformance-gate).

## CSS-05 — Computed values, stylesheet attachment and style dump

`ComputedStyle::compute` resolves the CSS-03 longhands to computed values:
lengths in pixels (font-relative, `lh` and viewport units included), font-size
keywords, percentages and `em`/`rem`, relative font weights, `currentcolor`,
border widths (zero under `none`/`hidden`) and root blockification, while
containing-block percentages stay for layout. `style_tree` is now the
full-restyle reference path: it cascades and computes every element and
inherits computed values. `document_cascade` attaches the HTML user-agent
stylesheet subset and the document's `<style>` elements (type and media
checked, statuses and diagnostics reported), `dump_computed_styles` prints a
deterministic dump, and `rustic dump-style <file>` exposes it with the
`dump-dom` loader budgets and a checked fixture snapshot. The restyle shares one
match cache, which also paid TD-20: `:nth-*` positions are memoized and derived
from the previous counted sibling, so long lists match in linear time. The
`css-cascade` fuzz target gained computed-value invariants. `css.values` and
`css.queries` each have one of four steps; variables, media queries and
external sheets remain. See [CSS.md](CSS.md#computed-style).

## CSS-06 — Media queries, invalidation, custom properties and container queries

`rustic-css` parses, serializes and evaluates Media Queries 4 lists (with the
Level 5 preference and capability features), including range syntax,
`<general-enclosed>` as unknown and three-valued logic. `@media` rules in
`rustic-style` sheets, nested to any depth, flatten into rules that carry their
media conditions; `<style media>` restricts a whole sheet. A `Cascade` holds a
`MediaEnvironment`, caches query results and reports from `set_environment`
whether any changed. An eighth fuzz target, `css-media`, found and pinned two
serialization bugs.

`StyledDocument` restyles incrementally: callers report attribute, child-list
and text mutations, an `InvalidationMap` built from the cascade's selectors
picks the affected elements (the element, its subtree, following siblings,
siblings and parent for structural selectors), and the walk reuses every other
style, restyling children only when a parent's computed style changed. `:has()`
and HTML element states first fell back to a full restyle for the mutations
they can see (TD-32); targeted invalidation later restyles only the possible
`:has()` anchors and the elements a state change reaches (see
[CSS.md](CSS.md#invalidation)). A ninth fuzz target, `css-invalidation`, checks incremental
results against full restyles after scripted mutations.

Custom properties (`--*`) and `var()` come next. Custom values are kept as
component values, and declarations that use `var()` are kept unparsed until
computed-value time. Each element's custom properties are resolved in
dependency order, with every cycle member guaranteed-invalid. Each `var()`
longhand is then substituted and parsed, and a failure acts as `unset`. Each
element has a substitution budget and a nesting limit. Serialization no
longer escapes an `e`-leading unit unless it could read back as an exponent
(`2em` stays `2em`).

Container queries complete CSS-06. `@container` preludes parse with the media
condition grammar and the container feature set, plus `style()` queries. The
`container-type`, `container-name` and `container` properties are typed.
Rules flatten like `@media`, as an always-matching media entry plus a
container query list. The cascade picks the nearest eligible ancestor
container for each condition. Style queries read that container's custom
properties. Size features read sizes that the caller supplies until layout
exists (`style_tree_with_sizes`, `StyledDocument::set_container_size`). With
container rules present, a changed computed style restyles the whole subtree.
See [CSS.md](CSS.md#media-queries), [CSS.md](CSS.md#invalidation),
[CSS.md](CSS.md#custom-properties) and [CSS.md](CSS.md#container-queries).

## External stylesheets — `<link rel=stylesheet>` and `@import`

`document_cascade_with` loads linked and imported sheets in tree order through
a caller-supplied `StylesheetFetcher`, so fetch policy stays with the embedder
and `rustic-style` never touches files or the network. A `StyleLoader` applies
document-wide budgets (fetched sheets, import depth, total bytes), refuses
import cycles, caches fetches, resolves URLs against `<base href>` and each
importing sheet, and orders imported sheets before their importer. Every
refusal is a per-sheet status, never fatal. `rustic dump-style` now loads
stylesheets with a local-only fetcher confined to the document's directory
(lexical and symbolic-link checks), with three new budget options and a
`linked.dump` snapshot. `rustic-style` now depends on `rustic-url`. UTF-8 was
the only stylesheet encoding until the M6 entry encoding work paid TD-28. `css.queries` now has its
external-sheet step; import media lists restrict imported sheets. See
[CSS.md](CSS.md#external-stylesheets).

## M2 review — structural invalidation

The 2026-11-08 review reproduced stale styles in three differential scenarios:
removing a sibling when `:first-child`/`:nth-child()` occurs in an ancestor
compound, changing membership of `:nth-child(2 of .hot)`, and changing `:empty`
text/children before a sibling subject. Structural changes now reach descendant
and following-sibling subjects even when the ancestor's own style is unchanged.
Filtered `of S` selectors conservatively use full restyles after mutations
until counting-scope dependencies exist (TD-36). All new cases compare against
the independent full-restyle path; ordinary targeted invalidation remains.

## CSS-09 — Animation and transition easing

`rustic-css` parses and evaluates CSS easing functions, including the
standard keywords, `steps()`, `cubic-bezier()` and `linear()`. The two
timing-function longhands pass through the regular cascade and computed
style. Evaluator and cascade tests cover invalid grammar, step jumps,
Bézier extrapolation, linear stop normalization and custom-property
substitution. This completes the easing step of `css.animations`.
[CSS.md](CSS.md#easing-functions) describes the sampler and remaining
playback work.

## CSS-09a — Explicit stylesheet scopes

`rustic-style` applies `@scope (<selectors>)` and optional
`to (<selectors>)` limits in the ordinary cascade. Scoped relative
selectors use `&` and `:scope` against each applicable root. The cascade
uses the closest matching root after comparing specificity, and a scope
limit blocks its subtree. Media, layer and container grouping preserve the
scope. Regression tests cover matching, overlap, cascade ordering, malformed
boundaries and restyling after changes to roots and limits.

This implements the explicit stylesheet scope step of `css.modern`.
[CSS.md](CSS.md#explicit-stylesheet-scopes) records the remaining scope
work and the conservative invalidation path.

## REN-01a — Checked geometry, principal boxes and block widths

M3 has started in `rustic-layout`: checked CSS/device geometry, an immutable flat
DOM/style-to-principal-box snapshot, raw UTF-16 text with correct boxless-parent
inheritance, resource/cancellation guards, and normal-flow non-replaced block
width measurement. `rustic dump-boxes` exposes a bounded deterministic snapshot
through the existing local HTML/stylesheet loader. [LAYOUT.md](LAYOUT.md) specifies
the supported width algorithm and exact limits. Anonymous boxes, vertical flow,
fragments, text layout and painted images remain pending; REN-01 is partial.

## REN-01b — Initial block-only used geometry (partial)

`BlockLayout::compute` now emits physical content/padding/border rectangles
through an iterative top-down/bottom-up reference pass. It handles nested
non-replaced blocks, auto/fixed/min/max heights, border-box adjustment, definite
and indefinite percentage heights, calc, horizontal positioning and resize.
`rustic dump-layout` exposes a deterministic geometry fixture through the same
local HTML/style loader. Fourteen flow scenarios include an independent prefix-
sum model, depth/budget/overflow boundaries and atomic failure; CLI tests check
chunking, exact output limits, linked CSS and unsupported text.

That initial slice was a margin-free static block subset (TD-38); REN-02a
below removes the margin restriction. General normalization,
anonymous/inline boxes, margin collapse, special/replaced content, positioning,
overflow semantics and shaped text remain pending. Unsupported input returns
explicit errors, and no full block/fragment progress gate is claimed. See
[LAYOUT.md](LAYOUT.md) for the exact contract and follow-up units.

## REN-02a — Static block margin collapse

The block reference now resolves adjoining sibling, parent-child and empty-
through margins, including negative values, root/flow-root and border/padding
boundaries, fixed/min/max heights and the nonzero-minimum-height exception.
Three iterative passes separate measured constraints, bottom-up collapsed
struts/relative positions, and absolute geometry; no completed subtree needs
repeated translation. The former `VerticalMargins` refusal is removed.

Ten margin scenarios, an independent adjacency-graph model over 192 generated
sixteen-sibling layouts, strut grouping tests, deep/budget/overflow cases and a
new CLI golden fixture provide evidence. The original zero-margin fixture is
unchanged. `layout.block` now has width, vertical flow and margin-collapse
steps complete; anonymous mixed inline/block flow remains planned. The full
capability, general fragments, text layout, floats/clearance and image output
are not marked complete. [LAYOUT.md](LAYOUT.md) defines the exact subset.

## REN-01c — Anonymous flow boxes and inline continuations

`FormattingTree` now derives a separate borrowed normal-flow forest from the
principal snapshot. Mixed block/inline children get minimal anonymous blocks;
block descendants split inline ancestors into source-linked continuations with
open-edge metadata, including empty before/after pieces. Inline-blocks remain
atomic outside while normalizing their own contents. Anonymous styles inherit
supported inherited values, reset other values, and respect custom-property
registration flags. Original UTF-16 stays in the principal snapshot; omitted
collapsible boundary whitespace is reported by source index.

Independent box/depth/work limits, cancellation and flat arenas bound expansion
without recursive traversal or destruction. Sixteen scenarios include a 508-tree
independent grouping model, deep splits, exact limits and atomic rejection;
three CLI tests cover the reviewed fixture, local sheets and documented defaults.
A new `layout-formatting` mutation target checks source/text partition and roles.
`dump-formatting` is structural; `dump-layout` remains the block-only geometry
reference. See [LAYOUT.md](LAYOUT.md) for the exact contract and TD-39's follow-up.

Only the existing normalized-box step of `layout.boxes` advances, with source
and test evidence. General fragments and mixed inline/block *used flow* remain
planned until REN-03 supplies shaping/line layout. M3 is still in progress.

## REN-04a/REN-05a — First display list, CPU raster and PNG output

`rustic-paint` builds an immutable display list from the block reference:
canvas background with root/`body` propagation, background colors clipped to
`background-clip`, and solid borders (one ring when the sides match, mitred
quads otherwise). Computed colors in every supported color space convert to
8-bit sRGB. `rustic-raster` clears a checked premultiplied surface, fills
shapes with exact-area antialiasing and composites source-over using only IEEE
`f64` arithmetic, so a golden checksum holds on every target. `encode_png`
writes stored-block RGBA PNG within an exact size budget. The CLI gains
`dump-paint` and `render --output <png> [--scale N]`; a `paint-raster` fuzz
target checks determinism, opacity and PNG framing.

Text, images, opacity, non-solid borders and stacking contexts fail with typed
errors. Catalog steps credited: `paint.display` (block display list),
`paint.raster` (fills/compositing), `paint.images` (color/alpha conversion) and
`paint.conformance` (deterministic PNG output). Shortcuts are TD-41. See
[PAINT.md](PAINT.md). M3 is still in progress.

## REN-03a — Font adapter and font-relative units

The new `rustic-text` crate parses TrueType (`glyf`) sfnt fonts from scratch in
safe Rust with no dependencies. Loading validates the table directory and the
`head`, `hhea`, `maxp`, `hmtx`, `cmap` (formats 4 and 12), `name`, optional
`OS/2` and `loca` tables with checked reads; outlines (simple and composite,
with transforms) are parsed on demand through an explicit work stack under
`FontLimits`. `FontDatabase` implements CSS Fonts 4 face matching (family list,
generic mapping and fallback, then stretch, style and weight). Face metrics
supply x-height and cap height (OS/2, else the `x`/`H` glyph tops) and the `0`
and 水 advances, with CSS fallbacks when absent.

`rustic-style` gains `FontMetricsSource` and an optional `ComputeContext::fonts`;
computed `ex`/`ch`/`cap`/`ic` and their root forms now use the first available
font, and `ComputedStyle::font_metrics` exposes the ratios. Without a source the
earlier fallback values are unchanged. Four original CC0 test fonts are generated
by `tools/generate_test_fonts.py` (checked byte for byte) and embedded by
`rustic_text::bundled`. Fourteen font tests cover metrics, cmap differential
lookup, short `hmtx`, outlines, matching, every truncation, 4,000 seeded
mutations and limit/cycle/format rejections; eight style tests cover units,
fallbacks, parent/root fonts, the query contract and incremental restyle
parity. A new `text-sfnt` fuzz target replays the fonts and their prefixes.
Three of four `text.fonts` steps are credited; discovery, CFF/WOFF, shaping and
query-unit fonts remain (TD-42, TD-43). See [LAYOUT.md](LAYOUT.md#font-adapter-ren-03a).

## REN-02b — Floats, positioning and overflow

The block reference is now one iterative top-down walk per block formatting
context, with an unresolved margin strut and a queue for floats and static
positions met before it resolves. REN-02a's margin fixtures and models pass
unchanged. New: floats with shrink-to-fit widths and §9.5.1 placement;
clearance against the hypothetical position; formatting roots that narrow
beside or move below floats, laid out again when an auto height meets a float;
relative offsets; absolute and fixed boxes solved by the §10.3.7/§10.6.4
equations against their containing block after it is laid out. Overflow is
supported without scrolling UI: used values with root/body-to-viewport
propagation, clips that follow the containing-block chain, and clamped
scrollable-overflow rectangles. Fragments gain `scheme()`,
`relative_offset()`, `containing_block()`, `overflow()`, `clip()` and
`scrollable_overflow()`. Dump lines add fields only for non-default values, so
the existing CLI goldens are unchanged.

Thirteen scenarios and an independent row-raster float model (1,200 positions)
are the evidence. Work is metered by `MAX_FLOW_WORK` (TD-44); spec-permitted
approximations are listed in TD-45. Sticky positioning stays an explicit
refusal. `layout.position` gains positioning, float and overflow steps; sticky
remains planned. See [LAYOUT.md](LAYOUT.md#floats-positioning-and-overflow-ren-02b).

## REN-03b (part 1) — Unicode segmentation and bidi

`rustic-text` gains generated Unicode 17.0.0 tables
(`tools/generate_text_data.py`, pinned inputs and outputs) and three modules:
`segment` (UAX #29 grapheme clusters and default UAX #14 line breaks) and
`bidi` (UAX #9 with isolates, bracket pairs and line rules L1–L2). The
complete LineBreakTest and GraphemeBreakTest suites and deterministic samples
of BidiTest and BidiCharacterTest are committed and pass; the full bidi files
also pass from an `#[ignore]`d test. Tailoring and L3 are TD-47. Shaping,
line boxes and text fragments are the next REN-03b units. See
[TEXT.md](TEXT.md).

## REN-03b (part 2) — Shaping, line boxes and text fragments

`rustic-text::shape` adds per-cluster font fallback, glyph advances, bidi
mirroring and letter/word spacing. `rustic-layout` gains inline formatting
contexts (`inline.rs`), line boxes (`lines.rs`) and public `LineFragment`,
`TextFragment` and `InlineFragment` results (`text.rs`) through the new
`BlockLayout::compute_with_fonts`. This covers white-space processing,
`<br>`/`<wbr>`, anonymous blocks, float avoidance by line, bidi reordering,
text-align/indent/justify, line-height and vertical-align, and text-based
shrink-to-fit. OpenType shaping, atomic inlines and the other gaps are TD-50.
See [LAYOUT.md](LAYOUT.md#inline-formatting-and-text-fragments-ren-03b) and
[TEXT.md](TEXT.md#opentype-shaping-and-positions).
## REN-04b — Paint order, stacking contexts, overflow clips and opacity

The display list now follows CSS 2.2 Appendix E for the block reference:
stacking contexts from the root, positioned boxes with integer `z-index`,
fixed boxes and `opacity < 1`; negative, block, float, zero/auto and positive
layers; pseudo-contexts for floats and `z-index: auto` positioned boxes that
hand positioned descendants to the real context. Items carry the layout's
containing-block clip chain, and the rasterizer clips geometrically. Opacity
contexts are composited as groups (TD-46 for their memory shape). Steps
credited: `paint.display` order, `paint.stacking` contexts and clips, and
`paint.raster` clip/opacity layers. See [PAINT.md](PAINT.md).

## REN-05b — Bounded inflate and PNG decoding

`rustic-codecs` adds RFC 1950/1951 decompression and a PNG decoder for every
color type, bit depth, filter and Adam7, with CRC, chunk-order and exact-size
checks, limits applied before allocation, and cancellation. PngSuite images
match an independent decoder's references; a `codec-png` fuzz target covers
mutations. `paint.images` credits its PNG decode step; painting images waits
for replaced-element sizing. Shortcuts are TD-51. See [PAINT.md](PAINT.md).


## REN-05d — JPEG, GIF and WebP decoding and the image store

`rustic-codecs` adds bounded decoders for JPEG (baseline and progressive),
GIF (with animation) and WebP (lossless, lossy, alpha and animation), format
sniffing, header probing and `ImageStore`, which shares entries by URL,
decodes lazily within a memory budget with LRU eviction and keeps failures
sticky. 47 synthetic reference images match Pillow (JPEG within 3, GIF and
WebP exactly), three fuzz targets cover mutations, and two reftests show the
formats in `rustic render`. `paint.images` credits its formats and
lifecycle steps. Debt is TD-80 to TD-84. See [PAINT.md](PAINT.md).
## REN-07a — Reftest harness

`rustic reftest` renders a test and each `<link rel=match|mismatch>` reference
through the same pipeline and compares the surfaces (`rustic_raster::compare`),
honoring WPT-style `<meta name=fuzzy>` tolerances. References are confined to
the test's directory like linked stylesheets. A checked suite runs at scales 1
and 2 under `cargo test`. `paint.conformance` credits its reftest step;
deterministic clocks, allocation counters, reference chains and an imported WPT
reftest subset remain for later REN-07 work. See [PAINT.md](PAINT.md#reftests).

## REN-06a — Hit testing

The display list records every visible box's border rectangle and clip in
paint order, and `DisplayList::hit_test` finds the topmost one at a point;
`rustic hit-test` prints it. `paint.hit` credits its hit-testing step; resize
and zoom relayout remain. See [PAINT.md](PAINT.md#hit-testing).

## REN-04c — Text painting

The display list paints inline content after floats in each layer: inline
box backgrounds and borders, then one glyph path per text fragment, built
from `glyf` outlines and clipped by the block's own overflow. The rasterizer
flattens quadratic contours at device scale. `rustic` layout and paint
commands load the bundled test fonts, so `dump-layout`, `dump-paint`, `render`,
`reftest` and `hit-test` now accept text. Three text reftests run at scales 1
and 2. `paint.raster` credits glyph rasterization; gaps are TD-52. See
[PAINT.md](PAINT.md#text).

## REN-05c — Image painting

The display list paints decoded images for block-level replaced elements
(`Shape::Image`, bilinear sampling that copies exactly at one-to-one), and
the command line loads local PNG `img` sources under the stylesheet
confinement rules and image budgets, feeding natural sizes to layout. Image
reftests cover natural size, scaling, alpha and broken images.
`paint.raster` credits image rasterization; gaps are TD-53. See
[PAINT.md](PAINT.md#images).

## REN-04d — Text decorations

Underline, overline and line-through propagate from decorating boxes to the
in-flow text inside them and paint as rectangles under or over the glyphs,
with `solid` and `double` styles. Two decoration reftests and a propagation
test cover it; `paint.display` credits its content step, and outlines are a
new planned step. Approximations are in TD-52. See [PAINT.md](PAINT.md#text).

## REN-04e — Outlines

The outline longhands and shorthand parse and compute (width 0 when the style
is `none`), and each stacking context paints its boxes' outlines last, inside
its opacity group, as rings around the border box grown by `outline-offset`.
`solid`, `double` and `auto` (as solid) paint; other styles fail atomically.
Two reftests and a paint test cover order, negative offsets and failure;
`paint.display` credits its outline step. Gaps are TD-54. See
[PAINT.md](PAINT.md#outlines).

## REN-04f — Rounded corners

`border-radius` parses and computes, and paint rounds backgrounds, borders
(including mixed colors), outlines, overflow clips and image content, with
rounded clips chained along the containing-block chain and honored by hit
testing. Corner curves use constant tables so output stays identical on
every platform. Three reftests (exact clip and border matches and a
mismatch), a paint test for clip chains and hits, and unit tests for radius
scaling cover it. Adding the properties brought 34 more WPT parsing cases
into scope, all passing. Gaps are TD-55. See
[PAINT.md](PAINT.md#rounded-corners).

## REN-04g — Clip paths

`clip-path` parses and computes basic shapes and reference boxes, makes a
stacking context, and paints that context into a layer composited through
the shape's coverage; hit testing follows the shape for the box and its
descendants. Three exact reftests (circle against `border-radius: 50%`, a
rectangle polygon clipping an overflowing positioned child, and a rounded
inset in the padding box) and a paint test cover it. Writing them exposed a
rasterizer bug that predates this work: when an edge ended exactly on the
left of an item's pixel window, stepping could give x = -1e-16 and move the
edge's coverage one column over. Clamping fixes it, and a unit test covers
it. `paint.stacking` credits its rounded and clip-path step. Gaps are
TD-56. See [PAINT.md](PAINT.md#clip-paths).

## REN-04h — Transforms

Every transform property parses and computes, and transformed boxes paint
through plane homographies: paint keeps local coordinates inside a
transformed context and records its clips in the parent's coordinates, the
rasterizer projects shapes, clips and images with a stack of maps, and hit
testing inverts the chain. Perspective, singular matrices and hidden back
faces follow CSS Transforms 2. Trigonometry is plain arithmetic so matrices
match on every platform, and output without transforms is byte-identical to
before. Five exact reftests (translate against offsets, a 90° rotation, a
scale about the corner with a mirrored box, an overflow clip rotated 180°,
and a flipped box with a hidden back face) plus a paint test for 45°
coverage, outer clips, perspective, hits and degenerate cases cover it.
`paint.stacking` credits its transforms step. Gaps are TD-57. See
[PAINT.md](PAINT.md#transforms).

## REN-04i — Shadows, blending and filters

`box-shadow`, `mix-blend-mode`, `isolation` and `filter` parse, compute
and paint. Shadows are items over a side table, blurred deterministically
(exact Gaussian below two pixels, three box blurs above); blend modes and
filters ride on groups, with filters inside clip paths and blending
isolated by stacking contexts. Five exact reftests (offset and spread
shadows, inset shadows, `multiply` with and without isolation, color
filters with a drop shadow) and one fuzzy one (rounded spread, whose
corners differ only by coverage conflation), paint tests for shadow order
and blur, blend formulas and filter nesting, and unit tests for the blur
cover it. `box-shadow` brought 78 WPT parsing cases into scope; 50 pass and
28 fail only because named colors serialize as `rgb()`. `paint.raster`
credits its blend step. Gaps are TD-58. See
[PAINT.md](PAINT.md#shadows-blending-and-filters).

## REN-04j — Tiled raster, damage, resize and zoom

The rasterizer paints a fixed 256-pixel tile grid, each tile in a frame
grown by the list's filter reach, with fixed-point blur sums, so
`rasterize_region` gives exactly the full surface's pixels for any region.
`damage(old, new, scale)` lists the tiles whose pixels can change: fills
are keyed by resolved content and by the groups, clips and transforms
around them, and the fills outside the lists' common prefix and suffix
damage their device bounds, grown by shadow blur and enclosing filters.
`repaint` paints those tiles over the old surface. A paint test checks
that repainting equals a full raster for color, position, opacity,
transform, shadow, filtered-child, removal, filter and canvas changes at
two scales, with shadows and blurs crossing tile seams; `rustic reftest`
also repaints each reference into its test through damage and fails if
the pixels differ (the paint conformance gate), and the paint fuzz target
checks that an unchanged list reports no damage. Tiles skip fills and
whole layers whose bounds miss their frame; a paint test checks the culled
raster against `rasterize_reference` byte for byte (with and without
filters, at two scales, with shadows, transforms and text near seams) and
that culling keeps a sparse 1280×720 page within a work budget the
reference exceeds. The `frame_budget` example measured a one-box repaint
at 3.5 ms (scale 1) and 11 ms (scale 2) on the sandbox, so `paint.raster`
credits its performance step.

Atomic inlines from the M3 layout work now paint atomically after their
line in the inline phase instead of in the block phase; a paint test checks
they land above a later block and a float, after the line's text, with
their own content (TD-70's paint-order part is paid). See
[PAINT.md](PAINT.md#atomic-inlines).

`rustic_layout::View` (window size at 100% zoom, device pixel ratio, page
zoom from 25% to 500%) drives resize and zoom: styles recompute against its
viewport (media queries and viewport units), layout and paint rerun, and
rasterization uses ratio × zoom; `View::to_css` maps window device points
for hit testing. `rustic render` and `rustic reftest` take `--viewport` and
`--zoom`. A paint test checks reflow, paint size and hits across a resize
and a zoom, and a command-line test checks that a zoomed render equals the
pre-zoomed page in the smaller viewport, with a media query and `vw`
switching, and that a resize reflows. `paint.conformance` is complete and
`paint.hit` credits its resize step. Gaps are TD-59. See
[PAINT.md](PAINT.md#rasterizer-rustic-raster) and
[PAINT.md](PAINT.md#resize-and-zoom).

## M3 closing snapshot

*Historical section, written between 2026-11-08 and 2026-11-10. The catalog
now uses `engine-v4` (see [PROGRESS.md](PROGRESS.md) and the
[measured inventory](progress/summary.md)), and the current queue is
[ROADMAP §18](ROADMAP.md#18-current-implementation-queue). The paragraphs
below record how the scope grew and are kept for that history.*

The README now includes an automatically regenerated engine progress map. Its
21-subsystem, 172-capability engine-v3 catalog (sized capabilities, roadmap
milestones and evidence-backed partial credit) includes unfinished libraries, all five native
platform acceptance targets and final release/security/conformance gates. Source
and test references are validated; score calculations and safe Git publication
have Python regression tests. See [PROGRESS.md](PROGRESS.md) for definitions
and the automatic post-CI default-branch update path. Reporting infrastructure
does not itself add engine completion credit.

The accepted full-product requirements now include Brave-comparable security/
privacy, broad standards/site coverage, measured Chrome/Firefox improvements,
required GPU/Wasm, Rustic-only MV2 extensions and a uBO port. [PRODUCT.md](PRODUCT.md),
[EXTENSIONS.md](EXTENSIONS.md) and ADR 0007 define tasks/gates; these features remain
planned. The catalog retained all 142 prior capabilities and added 30 unfinished
gates. The renderer now sizes the progress map for 21 subsystems. Scope expansion
earns no completion credit; the reweighting is recorded in [PROGRESS.md](PROGRESS.md).

Platform scope now includes Windows, macOS, Linux, Android and iOS/iPadOS, with
Mozilla/Firefox/Gecko and SpiderMonkey explicitly excluded as engine foundations.
MOB-01 configures seven shared-library cross-checks; see [MOBILE.md](MOBILE.md) and
[ADR 0006](adr/0006-desktop-and-mobile-platforms.md). Native mobile hosts,
link/package checks, runtime tests and device support remain planned.

Rustic must support any device that can run a browser ([ADR 0013](adr/0013-any-capable-device.md),
[PLATFORMS.md](PLATFORMS.md)). CI now runs the full suite natively on Linux,
Windows and macOS for both x64 and ARM64, under QEMU for 32-bit ARM, RISC-V and
big-endian s390x (32-bit x86 natively), and cross-checks eight more targets. The
first 32-bit run found a DOM test that built a multi-gigabyte dump, impossible in
a 32-bit address space; TD-18's linear dump format removes it. Every later task
must keep all tiers green.

## JS-01 — ECMAScript lexer and parser

`rustic-js` parses scripts and modules from UTF-16 source into an AST with
source spans, reporting early errors, strict-mode rules and automatic
semicolon insertion during the parse; Annex B syntax is accepted in scripts
only. Cover grammars convert expressions to arrow parameters and patterns
without backtracking. Depth, measured stack use and cancellation bound every
parse, and left-nested chains build and drop iteratively.

Evidence: lexer and parser integration tests; a Test262 parse-phase gate
(22,956 of 23,123 `test/language` files at revision `48221d7c`, with the 167
RegExp-pattern failures committed as an exact expected list); and the 18th
fuzz target, `js-parse`, with a strict/sloppy differential. Identifier data is
generated from pinned Unicode 17 files. Nothing executes yet: values, heap and
interpreter are JS-02 to JS-04, and the Test262 runner with published results
is JS-07. See [JS.md](JS.md) and TD-88/89/90.

## JS-02 — Runtime data model

`rustic_js::runtime` implements the values, objects and environments the
interpreter will run on, designed for memory first (ADR 0015): values are 8
bytes, every heap item is a `u32` index into a typed arena charged to a byte
budget, Latin-1 strings use one byte per unit, and objects share shapes, so a
property costs one 8-byte slot. Ordinary, Array and String internal methods,
the §7.1/§7.2 conversions and comparisons, environment and Reference Records
and completion records follow ECMA-262. Tests check those rules and pin the
memory costs (72-byte empty object, 8 bytes per shared-shape property and per
dense element). BigInt conversions (TD-92) remain.

## JS-03 — Garbage collector (first part)

`rustic_js::runtime` now frees what script can no longer reach (ADR 0016): a
nonmoving, stop-the-world mark/sweep over the JS-02 arenas, with an explicit
worklist, side mark bits (no per-object header), free lists that reuse the
lowest index and return emptied arena tails, collection of unused shapes and
atoms, and the byte budget reset to the exact live footprint. Collection runs
at caller safe points with explicit `Roots`; hosts keep values alive through
generation-checked `HostRoot`s. Twelve tests and the 19th fuzz target,
`js-heap` (a shadow-model check), cover it. Weak references and DOM
host-object tracing, native-function safe points (TD-94) and incremental
marking (TD-95) remained after the first part.

## JS-03 — Weak references and DOM collection (second part)

Weak objects: the internal slots and operations of `WeakRef`, `WeakMap`,
`WeakSet` and `FinalizationRegistry`, with weak-map entries marked as
ephemerons to a fixpoint, dead targets cleared and held values queued for the
host. Host objects: an object created with `Agent::new_host_object` carries a
`u64` for the embedder, and `collect_garbage_with` asks a `HostTracer` for its
roots and each reachable host object's edges and reports collected ones.
`Heap::set_gc_stress` makes every safe point collect. The new
`rustic-bindings` crate uses these for the DOM: `DomHeap` keeps one wrapper per
node and node-held values, and collects a document and an agent together. The
DOC-09 scenarios, a seeded reachability model and a stress run pass against the
real heap, and the prototype `HostHeap` was removed (TD-96 paid). WEB-02
subsequently extended this collector to multiple documents (TD-17 paid). The constructors and prototype methods of the weak built-ins arrive with
JS-05.

## JS-04 — Bytecode compiler and interpreter (first part)

Scripts run. `rustic_js::vm` resolves scopes ahead of time (registers for
uncaptured bindings, indexed environment slots for captured ones), compiles
each function once to 12-byte register instructions kept in a collected arena,
and interprets them with frames on agent-owned stacks, so script recursion
never grows the Rust stack and ends in a catchable `RangeError` (ADR 0017).
Loop back edges and calls are safe points for cancellation, a deterministic
step budget and collection. Property and global sites have one-entry inline
caches for own, inherited and added properties, invalidated by a single epoch.
`Agent::evaluate` is the entry point. Twenty-two test functions run about 270
scripts, and the 20th fuzz target, `js-run`, compares cached, uncached and
collect-at-every-safe-point runs. Classes, `super`, private names, generators,
async functions, modules, regular expressions and tagged templates are not
compiled yet (TD-97);
see [JS.md](JS.md#bytecode-and-interpreter-js-04). A follow-up made function
`prototype` objects lazy (TD-98 paid) and scope environments share their name
lists: a closure costs 120 bytes instead of 200, and the environment for one
captured variable 64 instead of 112. Classes followed: constructors,
`extends`, `super`, methods and accessors, instance and static fields and
static blocks compile onto the same bytecode with a handful of new
instructions. Private names (`#x` fields, methods, accessors, statics and
`#x in o`) are symbols hidden from reflection: fields are ordinary shape
properties, and methods live once in the class scope behind a per-instance
brand check. Object-literal `super` (through the closure's home object),
tagged templates (one frozen template object per site, kept by the code) and
optional calls completed the JS-04 syntax.

## JS-07 — Test262 runner (first part)

`rustic_js::test262` now executes tests as well as parsing them: a fresh agent
per mode, the harness files and includes, strict and sloppy runs, negative
expectations by phase and error name, and a heap limit plus a step budget per
run so results do not depend on the machine. `examples/test262.rs` prints
counts per directory and a verdict per file. At the pinned revision 7,895 of
the 17,773 `test/language` files that run pass (44.4%), in 16 seconds, after
fixing the four interpreter bugs the first run found; the
passing files are committed as an exact list that the ignored gate test
compares. Modules, async files and `test/built-ins` are not run yet (TD-105).
See [JS.md](JS.md#test262-execution-js-07).

## JS-05 — Core built-ins (part 1)

The first library part installs `Error` and the native errors, `Object` with
its static methods and the `Object.prototype` methods, `Function.prototype`
(`call`, `apply`, `bind`, `toString`, `[Symbol.hasInstance]`), the global
functions and the `Boolean`, `Number`, `String` and `Symbol` constructors.
Native functions can now be constructors: `new` passes a new target, and they
work as `extends` bases and `super()` targets. Test262 `test/language` passes
went from 7,895 to 10,726 of 17,773 run files (60.4%). A new agent holds 83
objects in 17,390 bytes. See [JS.md](JS.md#built-ins-js-05).

Part 2 so far adds the `Function` constructor (parsed as one function
expression in the global scope), every `Array` method of ES2025, keys and
entries iterators with `%IteratorPrototype%`, `Math` with a seedable
`Math.random`, and the `Symbol` statics with a registry. Then the `String`
methods, `Number` statics and formatting (rounding the exact binary value),
and `JSON` with parsing on an explicit stack. Test262 `test/language` now
passes 12,404 of 17,773 run files (69.8%), and the gate also covers the
`test/built-ins` directories of these areas: 8,375 of 9,467 (88.5%). Then
`Map` and `Set` on an insertion-ordered table whose holes are squeezed out
when no iterator holds a position (the collector recounts open iterators),
the ES2025 set methods, `groupBy`, the weak collections, `WeakRef`,
`FinalizationRegistry` and `Reflect`: 12,441 `test/language` files and 9,439
of 10,565 `test/built-ins` files (89.3%). Then `Date` with integer
civil-date arithmetic, a parser that reads back every string a Date writes, a
fixed embedder-set local offset (no time zone database, TD-108) and an
embedder-fixable clock: 12,450 `test/language` files and 10,178 of 11,175
`test/built-ins` files (91.1%). Then the iterator helpers, `Iterator.from`
and `Iterator.concat`, each lazy helper a boxed state struct stepped by
`next` rather than a generator: with `test/built-ins/Iterator` gated too,
10,502 of 11,853 `test/built-ins` files (88.6%; the `Iterator` failures
need generators or test later proposals). Then direct and indirect `eval`:
a direct call compiles to `DirectEval`, the resolver keeps every binding
visible from it in environments and makes names dynamic in functions whose
sloppy eval may add `var`s, and EvalDeclarationInstantiation rejects vars
that would hoist past lexical bindings: 13,087 `test/language` files
(73.6%) and 10,534 `test/built-ins` files (88.9%).

## JS-08 part 1: generators

`function*` declarations, expressions and methods, `yield`, `yield*` and
`%GeneratorFunction%` run. A call instantiates the parameters, then
`GeneratorStart` moves the frame's registers into the generator object
(about 100 bytes plus 8 per register) and returns it; `next`, `throw` and
`return` copy them back onto the value stack and run the frame until the
next `yield`. Resumption modes are handled in compiled code after each
`yield`, so `return()` runs `finally` blocks through the ordinary exit path.
`yield*` is a bytecode loop around one `Delegate` op. Array destructuring now
closes its iterator when a target or default throws or a generator returns
from inside it (TD-100 paid). Test262:
16,150 of 17,773 `test/language` files (90.9%), and 10,802 of 11,937
`test/built-ins` files (90.5%) with `GeneratorFunction` and
`GeneratorPrototype` gated.

## JS-06 part 1: promises, jobs and async functions

`Promise` with `then`, `catch`, `finally`, `resolve`, `reject`, `try`,
`withResolvers` and the four combinators, `AggregateError`, and `async`
functions, arrows and methods run. Settled promises queue reaction jobs on
the agent; the embedder drains them with `Agent::run_jobs`. Internal
reactions (an `await`, or `then` on an intrinsic promise) allocate no
resolving function objects. An async function shares the generator
machinery: `await` saves the frame into its state object and the reaction
job resumes it. The Test262 runner now runs async tests through
`doneprintHandle.js`, which moved about 4,650 `test/language` files from
skipped to run: 16,723 of 22,427 run files pass (74.6%; most failures are
async generators and `for await`), and 11,487 of 12,713 `test/built-ins`
files (90.4%) with `Promise`, `AsyncFunction` and `AggregateError` gated.
Unhandled rejections are not reported to the host yet (TD-109).

## JS-08 part 2: async generators and `for await`

`async function*` in every form, `yield*` over async and sync iterables,
`for await`, and the async iteration intrinsics run. An async generator
keeps a queue of requests in its generator record; the driver runs the
body for the head request, settles it at each `yield` and serves the next
one without suspending, and suspends at `await` like an async function.
The spec's implicit awaits compile to ordinary `await` ops, so the
interpreter gained only five small ops (getting an async iterator, a
`yield*` call, the result check, the missing-`throw` error and the call
half of AsyncIteratorClose). Test262 `test/language`: 20,966 of 22,427 run
files (93.5%, from 16,723); `test/built-ins`: 11,599 of 12,826 (90.4%)
with the async iteration directories gated.

## JS-08 part 3: regular expressions

`rustic-js` has its own RegExp engine (`src/regexp/`): a parser for the whole
ES2025 pattern grammar with Annex B, `v`-mode set operations and modifier
groups; a compiler to a short instruction list; and a backtracking matcher
with explicit stacks that reads Latin-1 and UTF-16 strings in place. Case
folding closes classes once at compile time from the standard library's
case tables. The script parser validates every literal, which empties the
parse gate's expected failures (TD-88 paid). The library covers the
constructor, `RegExp.escape`, `exec`/`test`, the flag accessors, the five
`Symbol` methods with `d`-flag indices, and the string iterator; the String
methods use them. The matcher polls the step budget and cancellation, so a
runaway pattern stops like a runaway loop (TD-111). Unicode property
escapes parse but cannot run (TD-110). A 21st fuzz target, `js-regexp`,
compares Latin-1 and UTF-16 matching. Test262 `test/language`: 21,220 of
22,427 run files (94.6%); `test/built-ins` with RegExp gated: 13,175 of
14,722 (89.5%), RegExp alone 1,224 of 1,879, of which about 570 failures
are property escapes.

## JS-08 part 4: BigInt

`runtime/bigint.rs` adds the arithmetic of §6.1.6.2 to the sign-and-limbs
storage: addition, subtraction, schoolbook multiplication, Knuth division
with truncation toward zero, exponentiation by squaring, shifts that round
down, the bitwise operators on the two's complement form, `asIntN`/`asUintN`
wrapping and printing in any radix. `builtins/bigint.rs` adds `ToBigInt`,
`ToBigInt64`, `ToBigUint64`, `ToIndex`, the `BigInt` function and its
prototype. The interpreter routes numeric operators through one check that
both operands have the same numeric type. BigInt literals and literal
property keys compile. Results are capped at 2²⁰ bits, checked before
allocation (TD-112); TD-92 is paid. Test262 `test/language`: 21,313 of 22,427
run files (95.0%); `test/built-ins` with BigInt gated: 13,269 of 14,799
(89.6%).

## JS-08 part 5: Proxy and mapped arguments objects

Exotic objects now have one dispatch point: an object flagged exotic is
handed by the ordinary internal methods to `runtime/exotic.rs`. The five
internal methods a proxy can make throw (`[[GetPrototypeOf]]`,
`[[SetPrototypeOf]]`, `[[IsExtensible]]`, `[[PreventExtensions]]`,
`[[OwnPropertyKeys]]`) return `JsResult`. `builtins/proxy.rs` implements
`Proxy`, `Proxy.revocable` and the thirteen traps with the invariants of
§10.5; proxies for functions are function objects; nesting is bounded at 128
levels. Mapped arguments objects (§10.4.4) alias parameters that the
compiler moves into the function environment when a sloppy function with
simple parameters names `arguments`; `%ThrowTypeError%` and the restricted
`caller`/`arguments` accessors exist (TD-114). `for-in` over a proxy is
eager (TD-113); the arguments half of TD-99 is paid. Test262
`test/language`: 21,402 of 22,427 run files (95.4%); `test/built-ins` with
Proxy gated: 13,724 of 15,109 (90.8%), Proxy 273 of 310 and Reflect 153 of
153.

## JS-08 part 6: ArrayBuffer, DataView and typed arrays

`builtins/buffer.rs` holds `ArrayBuffer` (fixed and resizable, `slice`,
`resize`, `transfer`), `DataView` and the element codec; a buffer's bytes are
charged to the heap budget and capped at 2³¹ − 1. `builtins/typed_array.rs`
holds `%TypedArray%`, the twelve constructors (with `Float16Array`), every
prototype method and the integer-indexed exotic internal methods, dispatched
through `runtime/exotic.rs`. Elements are little-endian on every target.
The Test262 runner gained a `$262` with `global` and `detachArrayBuffer`.
`SharedArrayBuffer`, `Atomics` and element fast paths are TD-115. Test262
`test/language`: 21,465 of 22,427 run files (95.7%); `test/built-ins` with
the four buffer directories gated: 16,629 of 18,081 (91.9%).

## JS-08 part 7: SharedArrayBuffer and Atomics

`builtins/buffer.rs` adds `SharedArrayBuffer` (fixed and growable, `slice`,
`grow`) as the buffer record with a `shared` flag, and `builtins/atomics.rs`
the `Atomics` object with every operation, `wait`, `waitAsync` and `notify`.
Sharing is within one agent (TD-115): `wait` throws unless
`Agent::set_can_block`, then only times out; `waitAsync` waiters are woken by
`notify` or by `Agent::expire_waiters`. Test262 `test/language`: 21,467 of
22,427 run files (95.7%); `test/built-ins` with `Atomics` and
`SharedArrayBuffer` gated: 17,109 of 18,574 (92.1%).

## JS-06 part 2: promise rejection tracking

`RejectPromise` and `PerformPromiseThen` record the two
`HostPromiseRejectionTracker` operations as events on the agent.
`Agent::take_rejection_events` hands them to the host at a microtask
checkpoint; a `reject` whose promise is handled before that is withdrawn, as
HTML's about-to-be-notified list requires. Events are collector roots until
taken. TD-109 is paid; firing `unhandledrejection` is M5.

## JS-09: limits and performance gate

`tests/limits.rs` gates the frame, stack and heap limits, cancellation and
the step budget; the eight workloads of `benchmarks/` with pinned checksums
that do not depend on inline caches or on a collection at every safe point,
and whose work less than 2.5-folds when the input doubles; and the committed
heap-size report (`tests/fixtures/heap_report.txt`). `examples/js_bench.rs`
reports median and p95 time, peak heap, collections and pauses. Long
concatenations are ropes flattened on first read and by the collector
(TD-101 paid, TD-116 opened); the string index accessors no longer copy the
string; top-level `var` globals are cached by dictionary entry; and `for-in`
skips prototypes that contribute no keys. Recorded x86-64 results are in
[JS.md](JS.md#limits-and-performance-gate-js-09). The ARM64 record is from QEMU
emulation. M8 later recorded native ARM64 timings (TD-125 paid). Collection pauses pass the 5 ms
target up to about 30 MiB of live heap (TD-95, `perf.gc`).

## REN-03 completion: font formats, shaping and text policies

Reviewed HarfRust/Skrifa/Wuff adapters add CFF/CFF2 and WOFF1/2, GSUB/GPOS/kern,
Arabic/Indic shaping and glyph offsets in paint. Font discovery walks sorted
host-granted local roots under independent bounds and publishes accepted faces
atomically. `--font FILE` configures computed metrics and rendering explicitly;
there are no implicit system-font reads or network downloads.

CSS `unicode-bidi` scopes map virtual controls back to original source indexes;
HTML dir/bdi/bdo rules and paragraph plaintext alignment are integrated. CSS Text
3 line-break/word-break/overflow-wrap/hyphens control real line geometry and
intrinsic sizes. Soft hyphen glyphs are measured and painted only at the selected
break. Pinned English patterns require known `en`/`en-US`; DOM language survives
contents/subtree snapshots. Source UTF-16 text is unchanged.

See [TEXT.md](TEXT.md), [ADR 0014](adr/0014-reviewed-font-adapters.md) and
TD-85/86/87 for bounds, independent reference tests, exact dependency review and
remaining native services, break reshaping, carets and language resources.
Earlier REN-03a/03b descriptions above are historical slices; their former
OpenType/format/tailoring gaps are paid by this completion. Broad text standards
acceptance and native platform runtime gates remain separate M9/M8 work.

The table below is the status of the original M1–M2 queue items and is kept as
history; the [roadmap's current queue](ROADMAP.md#18-current-implementation-queue)
lists the next tasks.

| First implementation queue item | Status |
| --- | --- |
| DOC-01a: typed document/node IDs and generation validation | Complete through the DOM storage layer |
| DOC-01b: explicit budgets and cooperative cancellation | Complete primitives; integrated into URL parsing and initial HTML tokenization |
| DOC-01c: structured diagnostics and redaction | Complete base contract; used for CLI error escaping; HTML diagnostics migrate after original-byte offset mapping |
| DOC-03: minimal document arena and node kinds | Complete internal subset described above |
| DOC-04a: mutation and deterministic tree inspection | Complete initial same-document subset |
| DOC-04b: character-data mutation primitives | Complete checked text/comment storage edits; live ranges, observers and bindings pending |
| DOC-04c: node kinds, cloning, adoption and lifecycle | Complete: general fragments, PI/CDATA, clone, cross-document adoption with ID maps, `ReadyState`; mutation records pending |
| DOC-02a: URL records and tuple/opaque origins | Complete initial declared subset plus UTS #46 IDNA (all 6,389 Unicode IdnaTestV2 cases); blob remains pending |
| DOC-02b: file URLs and validation diagnostics | Complete: platform-independent file rules, 887-case WPT subset (all but 12 blob records), standard-named diagnostics with offsets |
| DOC-05a: incremental tokenizer data/tag/comment states | Complete initial scope, with doctype and HTML-context declaration recovery |
| DOC-05b: references and alternate text modes | Reference/text modes complete; broader encoding cases remain pending |
| DOC-06a: initial/head/body tree construction | Done for document parsing; fragment parsing and scripting pending |
| DOC-06b: tables/formatting/template/foreign tree rules | Done: all 1,584 runnable html5lib document records at every split (with DOC-06d) |
| DOC-06d: `selectedcontent` mirroring | Done: last four known tree failures fixed; 1,776/1,776 runnable records |
| DOC-06c: fragment parsing algorithm | Done: all 192 html5lib fragment records at every split; DOM-string input and `innerHTML` bindings pending |
| DOC-07: bounded HTML loader/CLI | Complete: local-only `dump-dom` with file, parser and output budgets; tree coverage follows DOC-06 |
| DOC-08: parser corpus/fuzzing | Complete: tokenizer corpora, the full runnable html5lib tree corpus (documents and fragments) at every split, exact limits, and parser fuzz targets (now twelve, including `paint-raster` and `text-sfnt`) with a required CI smoke job; coverage-guided fuzzing and sanitizers await dependency review |
| DOC-09: traced node/JS ownership prototype | Complete: tree marking and sweep in `rustic-dom`, collected with the JS heap through `rustic-bindings` (the prototype `HostHeap` is replaced), `check_invariants`, 25,230-case pre-insert conformance gate |
| CSS-01: CSS syntax tokenizer/parser | Complete: tokens, component values, rules, declarations, nested block contents; 139/149 pinned corpus cases |
| CSS-04: cascade and inheritance | Complete: origins, importance, style attributes, specificity, order, CSS-wide keywords and inheritance; layers, shadow contexts and animation origins added by CSS-07b |
| CSS-07b: cascade layers, shadow contexts, animation origins | Complete: `@layer` and layered `revert-layer`, DOM shadow roots, per-tree sheets with `:host`, context precedence, animation/transition tiers; slots, `::slotted()`/`::part()` and `@import layer()` pending |
| CSS-06: media queries, invalidation, custom properties, container queries | Complete: Media Queries 4/5, incremental restyle checked against full restyles, `var()` with cycles and bounded expansion, `@container` with size and style queries, `@property` registration with font-relative unit cycles; container units and layout-provided sizes remain |
| CSS-05: computed values, attachment and style dump | Complete for the declared longhands: computed values, HTML UA sheet subset, `<style>` attachment, `dump-style` and a cached full-restyle path; `var()` and media queries followed in CSS-06; font-metric units move to M3 (REN-03) |
| CSS-03c: property catalog | Complete for the declared set: positioning, overflow, visibility, opacity, text, decoration, font shorthand and backgrounds with computed values; gradients and system fonts remain |
| CSS-03b: math functions | Complete for lengths, length-percentages and numbers: parsing, type checking, simplification, serialization, computed values; typed division and the newer math functions remain |
| External stylesheets (`css.queries` step 2) | Complete: `<link rel=stylesheet>` and `@import` over a policy-owning fetcher with budgets and cycle refusal; `dump-style` loads local files beside the document only; legacy-encoded sheets decode since the M6 entry encoding work (TD-28 paid); layer/supports imports remain |
| CSS-03: typed property values | Complete for the declared set: colors (8,041/8,041 pinned cases), lengths and the box-model, display and font longhands with shorthands; math functions and the wider catalog remain |
| CSS-02: selectors and specificity | Complete for the declared subset: selector syntax, specificity, serialization, An+B (128/128) and DOM matching in `rustic-style` |
| CSS-07a: remaining required selectors | Complete: `:has()` (linear for single-compound arguments, TD-30), HTML form states, `:lang()`, `:dir()` (Bidi_Class via TD-29), `&` with nested style rules expanded by `StyleSheet::parse`, more pseudo-elements and user-action states after them; `css.selectors` is complete. Constraint-validation states and form owners set by the parser (TD-31) remain |
| CSS-08: declared CSS conformance gate | Complete: pinned WPT parsing cases for selectors and supported properties, 1,115/1,455 in scope pass, the rest listed with reasons in a ratchet; shorthand serialization, named-color keywords and `calc()` wrappers in specified values remain |
| TD-32: targeted `:has()` and state invalidation | Complete: anchors within the relative selectors' reach and their preceding siblings, subtrees under changed `lang`/`dir`/`disabled`/`contenteditable`, `dir=auto` roots and form-group controls; `css.invalidation` is complete. A pragma language change and states in nested `:has()` ancestor positions still restyle everything |
| JS-01: lexer, parser, early errors, strict mode, ASI and UTF-16 | Complete for parsing: scripts and modules to a spanned AST, 22,956/23,123 Test262 parse-phase files at a pinned revision (RegExp pattern early errors remain, TD-88; proposals skipped, TD-89), bounded depth/stack/cancellation and the `js-parse` fuzz target; see [JS.md](JS.md) |
| JS-02: values, coercions, references, completions, strings, shapes and object internal methods | Complete for the data model: 8-byte values, budgeted `u32` arenas, Latin-1 strings and atoms, shared shapes with dictionary fallback, dense/sparse elements, ordinary/Array/String internal methods, conversions and comparisons, environments and references; collection came with JS-03 and BigInt conversions with JS-08 part 4; see [JS.md](JS.md#runtime-data-model-js-02) and ADR 0015 |
| JS-04: bytecode compiler and interpreter | First part complete: scope resolution, register bytecode, functions, closures, calls/`new`, exceptions, iteration, limits, cancellation, inline caches and the `js-run` fuzz target; classes with private names, object-literal `super`, tagged templates and optional calls run; generators (JS-08 parts 1 and 2), async functions (JS-06 part 1) and regular expressions (JS-08 part 3) run; static modules run, with asynchronous module execution remaining (TD-97, TD-99..104); see [JS.md](JS.md#bytecode-and-interpreter-js-04) and ADR 0017 |
| JS-05: core built-ins | Part 1 complete: Error and native errors, `Object`, `Function.prototype` with bound functions, global functions and primitive wrapper constructors, native constructors usable with `new`, `extends` and `super`; part 2 so far adds the `Function` constructor, `Array`, `String`, `Number`, `Math`, `JSON`, `Map`, `Set`, the weak collections, `Reflect`, `Date`, the iterator helpers, `eval` and the `Symbol` statics; function source text remains (TD-106, TD-107); see [JS.md](JS.md#built-ins-js-05) |
| JS-07: Test262 runner | First part complete: execution with modes, negative tests and deterministic limits, exact passing list for `test/language` (20,966 of 22,427 run files with JS-05, generators, async functions and async generators so far, plus 11,599 of 12,826 `test/built-ins` files in the gated areas); modules and the remaining built-ins remain (TD-105); see [JS.md](JS.md#test262-execution-js-07) |
| JS-03: heap, roots and collection | Complete: nonmoving mark/sweep with side mark bits, free lists, collected shapes and atoms, exact budget return, generation-checked host roots, safe-point policy and stress mode, weak references with ephemerons, host-object tracing, the shared DOM/JS collection in `rustic-bindings` and the `js-heap` fuzz target; native safe points (TD-94) and incremental marking (TD-95) remain; see [JS.md](JS.md) |

M1's catalog scope is complete (28/28). DOC-04c added node kinds, cloning and
cross-document adoption; mutation records and observers are an M5 gate
(`dom.observers`). With DOC-06c and DOC-08 done,
`html.conformance` is complete and DOC-06d removed the last known tree
failures. M2 has CSS-01 through CSS-05 and CSS-07a (selectors) done and CSS-06
complete (media queries, invalidation, custom properties and container
queries), and CSS-08 closed the declared conformance gate with known failures
recorded rather than hidden. The M2 catalog scope is complete, including its
math-function and invalidation steps; broader CSS compatibility remains open.
M3's declared rendering scope is complete (REN sections above, with open debt in
the ledger). At that checkpoint M4 had started with JS-01, the ECMAScript lexer and parser.
Later dependency reviews and native FFI boundaries are recorded in
[DEPENDENCIES.md](DEPENDENCIES.md) and [SECURITY.md](SECURITY.md).

## JS-06 — Static module records and graph resolution

The Module parser now feeds a static record and a host-loaded dependency graph.
Resolution preserves binding identity through re-exports, distinguishes missing
from ambiguous exports and terminates on cycles. The loader checks graph size,
total source length, resolution work and cancellation. The host supplies source
and decides request identity and import attribute policy. See [JS.md](JS.md#static-module-loading-js-06).
## JS-06 — Synchronous module evaluation

`Agent::evaluate_module_graph` compiles each record into an instantiation
entry point and an evaluation body. A traced module environment holds
declarations and direct live imports. The graph initializes functions and
`var` before running bodies in depth-first dependency order. Namespace
exotic objects expose the resolved exports, including later binding updates.
The focused regressions check cycles, lexical TDZ, namespace identity and
property semantics, garbage collection, and rejection before script side
effects when top-level await cannot compile. Asynchronous evaluation,
dynamic imports, `import.meta` and the module conformance gate remain in
TD-97 and TD-105.

## JS-07 — Static module Test262 baseline

The standalone evaluator creates a lazy per-module `import.meta` object.
The Test262 runner loads relative source text fixtures from the checkout and
records module verdicts separately from the existing script baselines.
The pinned `test/language` module selection has 382 passes, 314 failures
and 121 proposal skips, with zero engine panics reported. The failures cover
top-level await, dynamic import and fixtures with import attributes.
See [JS.md](JS.md#static-module-loading-js-06) and TD-97/105.

## JS-08 — Unicode string normalization

`String.prototype.normalize` implements all four Unicode forms over
UTF-16 code units. It preserves lone surrogates, checks coercion order and
invalid forms, and limits the decomposition workspace. The original IDNA
NFC implementation and canonical Unicode data moved to `rustic-base` so
both consumers share them. The pinned Test262 normalization selection
passes all 14 files. The heap report records a 193-byte increase for the
new method and its property name. Locale support remains in TD-107/108.

## JS-07 — Test262 script evaluation in the current global environment

`$262.evalScript` executes UTF-16 source through the regular script compiler
and returns its completion value or throws its exception. It uses the global
environment and the active run's limits. Global declaration instantiation
checks all lexical, function and `var` names before creating bindings, so
a failed declaration leaves the existing environment intact. Function
declarations install the winning closure with the specified property
attributes, including replacement of configurable accessors. See
[JS.md](JS.md#test262-execution-js-07) and TD-105 for the pinned results and
remaining hooks. The language gate adds nine passing cases, reaching 21,476
of 22,427 executed files. Built-in and module verdicts are unchanged.

## JS-06 — Host-provided module metadata

The standalone graph evaluator can accept UTF-16 string properties keyed by
the host's module identity. Each module that references `import.meta` sees its
own metadata object, shared with nested functions and retained by the traced
module environment. Each supplied property consumes graph work and heap
storage. The default evaluator retains its lazy empty object. See
[JS.md](JS.md#static-module-loading-js-06).

## JS-06 — Top-level await in static graphs

The asynchronous module entry point links the complete graph before execution.
It tracks cycles and pending dependencies with iterative traversal and resumes
module bodies through the existing promise queue. The pinned module gate gains
241 passes, reaching 623 of 696 executed files with 121 proposal skips.
Dynamic import and import-attribute fixtures remain open under TD-97/105.

## JS-06 — Synthetic JSON and text modules

Explicit host loaders can supply JSON and text data as default-only modules.
JSON is parsed before evaluation and shared by all importers of the same key.
Text preserves its UTF-16 units. The pinned module gate gains 24 passes from
data fixtures and rejected attribute requests, reaching 647 of 696 executed
files. Byte imports need immutable ArrayBuffer support and remain in TD-105.

## JS-06 — Host-driven dynamic imports

The compiler emits an import instruction that converts the request and queues
an explicit host job. Module referrers are retained with live environments,
and the import promise waits for the loaded module's completion promise.
The Test262 fixture host reuses pending and evaluated instances across graphs.
The pinned gates gain 44 module passes and 444 script passes. The five
remaining module failures require byte fixtures with immutable buffers.

## JS-06 — Byte modules

Byte sources export a Uint8Array backed by immutable storage. Aliases cannot
write or detach the buffer through indexed properties, typed array methods,
DataView, Atomics or transfer. The ArrayBuffer immutable accessor increases
the standard-library heap report by 286 bytes. The module gate passes all 696
executed files, with 121 proposal skips. The immutable accessor also adds
four passing built-in cases.

## JS-06 — Realms

An agent can hold several realms, each with its own global object and
intrinsics; symbols stay with the agent. Objects record their realm in two
bytes of former padding, and a call into another realm swaps the running
intrinsics and global environment in and back out. Missing constructor
prototypes fall back to the intrinsic of the realm of `newTarget`, found by
the offset of the object in its realm's creation order. `$262.createRealm`
and `Error.isError` let 189 more Test262 files pass. `test/language` is at
21,939 of 22,427 files run. `Error.isError` adds 215 bytes to the
standard-library heap report. A realm lives as long as its agent (TD-118). See
[JS.md](JS.md#realms-js-06).

## JS-08 — Locale identifiers and language-sensitive case conversion

`Intl.getCanonicalLocales` uses bounded locale-list traversal and pinned
CLDR 48 alias data. String casing applies Unicode special rules for Azerbaijani,
Lithuanian and Turkish. The selected Intl test262 gate passes 46 of 47 files.
The `Intl` object and its initial method add 499 bytes to the agent heap report.

## JS-08 — Intl.Locale and locale preferences

`Intl.Locale` implements the ECMA-402 §15 constructor, branded accessors,
`maximize` and `minimize`, and seven information methods. Pinned CLDR 48
supplies likely subtags and locale preferences. IANA tzdb 2026a supplies
canonical time-zone names by region. The selection now passes 233 of 237
Test262 Intl files. A focused GC-stress test checks that live locale objects
retain the tag and locale-list coercion reads the internal slot. The
constructor, prototype, accessors and methods increase the 64-bit standard
library heap report by 5,978 bytes. Realms, service negotiation, collation
and the Intl service constructors remain open.

## JS-08 — Intl.ListFormat and locale lookup

`Intl.ListFormat` uses generated CLDR 48 templates and a shared locale
matcher. It exposes formatted strings, parts, resolved options and supported
locale filtering. The focused tests exercise option handling, iterator
closing and preservation of lone surrogates. The pinned Test262 selection
passes 313 of 318 Intl files, including 80 of 81 ListFormat files. The
constructor, prototype and methods increase the standard-library heap
report by 1,237 bytes. TD-117 records the remaining list-formatting and
best-fit limits.

## JS-08 — Intl.Collator and String locale comparison

`Intl.Collator` uses shared locale lookup and negotiates Unicode collation,
numeric and case-order preferences with the matching constructor options.
Both `compare` and `String.prototype.localeCompare` compare canonicalized
Unicode strings using pinned CLDR root collation weights. The comparison
charges temporary storage to the heap and checks the native work budget.
The standard library increases the 64-bit heap report by 887 bytes for the
Collator constructor, prototype, methods and accessors. Its collation tables
are static data shared by agents.

The pinned Test262 Intl selection passes 388 of 393 files. Canonically
equivalent strings now pass the built-in `localeCompare` test, raising
that selection to 17,291 of 18,574. The five open Intl cases
require `eor` and other locale tailorings, agreement with the locale
preference methods, or `Intl.NumberFormat`. TD-107 describes the remaining
collation work.

Root collation extends contractions across unblocked combining marks in NFD
input. The skipped marks keep their order and weight. Equal-class marks can
block a contraction under UTS #10 §7.2, and repeated marks are handled with
cached run boundaries and links to unconsumed input.

## JS-08 — Intl.PluralRules

`Intl.PluralRules` exposes `select`, `selectRange`, `resolvedOptions`,
and `supportedLocalesOf`. Pinned CLDR 48 supplies cardinal and ordinal
rules, cardinal range tables, and compact decimal scales. The selector
evaluates decimal operands after rounding with the selected digit options.
Regressions cover Arabic and Russian plurals, Portuguese regional rules,
English ordinals, decimal rounding ties, BigInt and range selection.

The selected Test262 Intl gate passes 440 of 446 files, including 52 of
53 PluralRules files. The installed constructor and methods increase the
64-bit standard-library heap report by 1,044 bytes.


## JS-08 — Intl.NumberFormat and number `toLocaleString`

`Intl.NumberFormat` formats Numbers, BigInts and numeric strings as exact
decimals in every CLDR 48 locale: decimal, percent, currency and unit
styles; standard, scientific, engineering and compact notation; parts and
ranges. `Number`, `BigInt`, `Array` and typed array `toLocaleString` use it.
The data is one generated pack (`data/intl/number.bin`) read in place
through `intl/pack.rs`; `intl/service.rs` holds the option and locale
resolution operations that further services share, and service objects
keep their immutable settings in `Internal::Service`.

Regressions cover exact rounding of long decimals, grouping rules (Indian
groups, Spanish minimum grouping), numbering systems, currency spacing and
accounting signs, compact and scientific forms, unit compounds, parts,
range collapsing, the legacy constructor call, collection of the bound
`format`, and the step budget on long inputs.

The selected Test262 Intl gate passes 713 of 718 files, including 250 of
251 NumberFormat files. The constructors and the fallback symbol increase
the 64-bit standard-library heap report by 1,507 bytes.


## JS-08 — Intl.RelativeTimeFormat

`Intl.RelativeTimeFormat` formats a value and a unit with the CLDR relative
time patterns of every locale (`data/intl/relative.bin`), choosing the
pattern by the plural category of the formatted number and the named forms
for `numeric: "auto"`. Regressions cover plural selection in Polish, named
days, negative zero, numbering systems, parts with their unit, and invalid
units and values. All 80 Test262 `RelativeTimeFormat` files pass; the
selected Intl gate passes 793 of 798 files.


## JS-08 — Intl.DisplayNames

`Intl.DisplayNames` names languages, regions, scripts, currencies,
calendars and date-time fields from the CLDR display names of every locale
(`data/intl/names.bin`). Regressions cover dialect and standard language
names, composed names with script, region and variants, both fallbacks,
code canonicalization and the invalid codes of each type. 56 of 57 Test262
`DisplayNames` files pass; the selected Intl gate passes 849 of 855 files.


## JS-08 — Intl.DurationFormat

`Intl.DurationFormat` formats a duration record unit by unit through number
formats and joins the results as a unit list, with digital clocks, exact
fractional seconds and the sign shown once. Regressions cover every style,
fractional digits, negative and zero-valued leading units, large values,
parts with their units, invalid durations and invalid style combinations.
102 of 110 Test262 `DurationFormat` files pass (six need Temporal); the
selected Intl gate passes 951 of 965 files.


## JS-08 — Intl.Segmenter

`Intl.Segmenter` segments strings into grapheme clusters, words and
sentences with the default UAX #29 rules for Unicode 17.0.0, generated
break properties and the three Unicode conformance files as a unit test.
Regressions cover emoji sequences, flags, lone surrogates, apostrophes and
decimals in words, sentence terminators, `containing`, iteration after dropping the
original Segments reference, and the step budget. All 79 Test262
`Segmenter` files pass; the selected Intl gate passes 1,030 of 1,044 files.

Segment iterators keep the boundary table alive and charged after the original
Segments reference is dropped. Limit tests cover live heap accounting, metered
UTF-16 extraction and resuming an iterator after cancellation.

## JS-08 — Intl.DateTimeFormat and supported-value enumeration

Date and date-range formatting use the CLDR date/clock patterns and an IANA
zone table that carries historical and recurring offset transitions. Date's
locale methods share the formatter. Focused tests cover a DST transition,
civil Islamic calendar conversion, fixed offsets, common interval compression,
part provenance, and fresh supported-value lists.
See [JS.md](JS.md#intl-date-and-time-formatting-js-08) and TD-122.

The pinned Intl gate passes 1,240 of 1,326 files and preserves every prior
passing file. The source and test evidence completes the catalog's Intl
service step. The existing 128 KiB limit test still passes after removing temporary
global and Date prototype shape transitions at realm startup. The ARM64
benchmark record is from QEMU emulation (TD-125).

## HAR-01 — Browser harness crate

Added 2026-11-28 (`crates/rustic-harness`,
[ADR 0095](adr/0095-browser-harness-crate.md),
[HARNESS.md](HARNESS.md)). The first M13 slice of the browser harness: a
std-only crate with no workspace or external dependency. It is not yet
wired into `rustic view`; HAR-02 moves the M8 browser model onto it.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Design tokens | Light, dark and high-contrast palettes by role; text roles ≥ 4.5:1 on every surface (7:1 high contrast), boundary and focus ≥ 3:1; OS high contrast overrides a chosen theme; metrics on a 4 px grid, targets ≥ 24 px; reduced motion zeroes durations | `every_theme_meets_its_contrast_thresholds`, `contrast_matches_the_wcag_reference_values`, `os_contrast_preference_wins_and_system_follows_the_os`, `metrics_sit_on_the_grid_and_targets_are_large_enough` |
| Settings schema | 33 settings, one definition each; unique section-prefixed keys in section order; valid defaults; values validated before any change; choosing the default clears the override | `the_schema_is_consistent`, `values_are_validated_before_anything_changes`, `choosing_the_default_clears_the_override` |
| Settings layers and files | Policy over user over default; policy locks keys and is never written to the user file; `rustic-settings 1` text round-trips; damaged files recover line by line (header, malformed, unknown, invalid, duplicate) | `policy_wins_locks_and_lifts`, `text_round_trips`, `damaged_files_recover_line_by_line` |
| Keymap | 32 commands; per-platform defaults keep every M8 `browser.rs` shortcut; reserved chords (close/open tab and window, private window, quit, Alt+F4) cannot reach pages or be rebound; bare printable keys refused; overrides round-trip and bad lines are reported | `defaults_keep_the_m8_browser_shortcuts`, `reserved_chords_cannot_be_taken_by_pages_or_rebound`, `overrides_round_trip_through_text`, `every_command_has_a_default_chord_on_every_platform` |
| Address field | Navigation, search, internal page, local path or refusal; `javascript:`/`data:` refused even across pasted line breaks; loopback and IP literals `http://`, other hosts `https://`; single-label hosts search unless they have a port; engine table equals the `search.engine` choices; linear on long input | `hosts_become_https_and_loopback_http`, `schemes_are_navigated_as_typed_except_script_and_data`, `ambiguous_text_is_searched`, `engines_match_the_search_setting`, `long_input_is_handled_without_blowup` |

Open: HAR-02 to HAR-14 ([plan](HARNESS.md#13-m13-plan)).

## UI-05 — Hardware compositor (wgpu)

Added 2026-11-23 (`crates/rustic-gpu`, the `Device` in
`rustic-cli/src/gpuproc.rs`, the GPU confinement in
`rustic-cli/src/broker.rs` and `rustic_sandbox::seccomp`,
[ADR 0071](adr/0071-gpu-backend.md)). The GPU process composites frame
layers on a GPU through wgpu 26 (Vulkan, Metal, Direct3D 12). A WGSL
compute shader runs `Surface::add_frame`'s integer arithmetic, so the
result is the CPU reference's bytes.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Parity | Byte-identical to the CPU reference for odd sizes, overlapping layers, partial and zero coverage, frames smaller than their rectangles; compared exactly, no tolerance | `gpu_composition_is_byte_identical_to_the_cpu_reference`, `the_hardware_compositor_matches_the_reference_and_recovers_a_lost_device` |
| Adapter choice | `RUSTIC_GPU` unset: hardware adapters only; `any`: software ones too (lavapipe, WARP); `cpu`: none. No adapter composites on the CPU, not an error | `the_hardware_compositor_matches_the_reference_and_recovers_a_lost_device` |
| Device loss | A lost device is reopened and the composition retried once; at most 3 device opens per process, then the CPU; other device errors composite that frame on the CPU; no device error panics | `bad_layers_are_refused_and_a_lost_device_reopens` |
| Input | Layers outside the page or with the wrong coverage length are refused on the device as on the CPU | `bad_layers_are_refused_and_a_lost_device_reopens` |
| Linux confinement | bubblewrap adds `/dev/dri` and the sysfs paths drivers probe, read-only; the GPU seccomp filter adds only `memfd_create` and `ftruncate` | `the_gpu_filter_adds_anonymous_memory_files_only`, `the_sandboxed_gpu_process_cannot_reach_files_network_or_programs` |

Test hook `RUSTIC_TEST_GPU_DEVICE` (`report`, `lose-on:N`). CI installs
lavapipe on Linux and sets `RUSTIC_REQUIRE_GPU=1`, so the parity tests
cannot pass by skipping. Windows (`Rustic.Gpu` AppContainer) and macOS
(Seatbelt GPU profile) confined GPU processes reach the driver, and CI
requires the confined adapter to match the unconfined one on every desktop
runner (TD-186 paid). Open: pixels still cross the pipe (TD-184), the
window is presented by the broker (TD-185).

## TD-182 — Long-lived renderer per page

Added 2026-11-23 (`broker::live`/`LivePage` in `rustic-cli/src/broker.rs`,
the live loop in `rustic-cli/src/loader.rs`, `rustic drive` in
`rustic-cli/src/live.rs`, `PageInput`/`Painted` in `rustic_ipc::protocol`,
[ADR 0069](adr/0069-long-lived-renderer.md)). A page loads once in one
confined renderer that keeps its document, scripts and timers; the broker
sends clicks, keys and frame requests and gets back frames painted at the
asked size, scale, zoom and scroll position.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| State between frames | Clicks and keys run the page's handlers in the same document; timers fire when the broker's elapsed time reaches them; the page's next wanted frame is reported (1/60 s while animation callbacks wait) | `the_page_keeps_its_state_timers_and_input_between_frames` |
| Scroll ownership | User scrolls go through `scroll_viewport` (clamped, `scroll` event); a frame without a user scroll keeps the script's position | `user_scrolls_clamp_and_script_scrolls_are_not_reverted` |
| View | Window size, device scale and zoom per frame; script layout reads follow a resize | `frames_follow_the_window_scale_and_zoom` |
| Protocol | Strict request/answer (`Handled`, `Painted`); non-finite numbers, bad sizes, scales, zooms and keys over 64 bytes refused | `page_input_with_bad_numbers_or_long_keys_is_refused`, `every_message_round_trips_over_a_stream_pair` |
| Recovery | Watchdog per exchange (renderer timeout for the load, at most 10 s after); a dead, hung or protocol-breaking renderer is replaced and the page reloaded, at most 3 times | `crashed_and_hung_renderers_are_replaced_then_the_page_gives_up` |
| Authority | `render --live` only through `broker::live`; requests are answered from the page's grant as in one-shot runs | `bad_scripts_and_a_direct_live_render_are_usage_errors` |

Test hook `RUSTIC_TEST_LIVE_RENDERER` (`crash-on-frame:N`,
`hang-on-frame:N`). Open: `rustic view` adopts it with the UI-01 shell,
text/IME input, iframes paint white in live pages (TD-178).

## UI-05 — GPU process

Added 2026-11-22 (`rustic_ipc::gpu`, `rustic-cli/src/gpuproc.rs`,
[ADR 0068](adr/0068-gpu-process.md)). In a split run, a page surface with
out-of-process frame layers is composited by a `rustic __gpu` child
instead of the broker. The child runs the reference compositor
(`Surface::add_frame`), so pixels are unchanged; hardware backends replace
it inside the child later. `--single-process` composites in place.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Broker keeps decisions | The broker validates the renderer's surface, resolves handles from its own table and checks every layer's geometry before sending; the child sees renumbered frames, never handles, URLs or grants | `frames_composite_in_the_gpu_process_with_the_reference_pixels`, the ADR 0062 suites in `frames.rs` and `frames_render.rs` |
| Protocol | `Role::Gpu` handshake; stateless `Composite` / `Composited`, `Failed`; 256 MiB frames (larger compositions stay on the CPU); counts bounded before allocation; trailing bytes refused | `messages_round_trip_and_reject_trailing_bytes`, `layer_and_frame_counts_are_bounded_before_allocation`, fuzz target `ipc-frame` (sides 4 and 5) |
| Hostile replies | A reply with another id, another size or pixels that are not premultiplied kills the process; the frame is composited by the broker | `a_lying_or_hung_gpu_process_is_cut_off_and_the_page_is_unchanged` |
| Crash and hang recovery | A crashed, hung (an eighth of the renderer timeout, 1–15 s) or protocol-breaking process is killed, its frame composited on the CPU, and the next frame starts a fresh process, at most four per run; then the run composites on the CPU | `a_crashed_gpu_process_is_replaced_for_the_next_frame`, `frames_composite_in_the_gpu_process_with_the_reference_pixels` |
| Confinement | Like a renderer: bubblewrap + renderer seccomp filter (Linux), `Rustic.Renderer` AppContainer (Windows), Seatbelt renderer profile via `RUSTIC_SEATBELT=gpu` (macOS); a failed setup composites on the CPU, never unconfined | `the_sandboxed_gpu_process_cannot_reach_files_network_or_programs` |

Test hook `RUSTIC_TEST_GPU_PROCESS` (`crash`, `crash-on-layers:N`, `hang`,
`wrong-size`, `wrong-id`, `not-premultiplied`, `escape` with the
`RUSTIC_TEST_ESCAPE_*` targets) changes only what the GPU process does.
Open: pixel copies over the pipe (TD-184); `rustic view` still
composites in the broker (TD-185).

## UI-02 — Desktop window

Added 2026-11-21 (`rustic-shell`, `rustic-cli/src/lib.rs` `view_command`,
[ADR 0065](adr/0065-desktop-window-host.md)). `rustic view FILE` opens a
native window (winit, Wayland or X11 on Linux) and presents each frame with
softbuffer; every frame is a `render` in a sandboxed renderer at the
window's size, device scale and scroll position, composited by the broker
and returned instead of written (`broker::render_surface`).

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Presentation | Premultiplied pixels over white into the 0RGB buffer; uncovered pixels white; short buffers never panic | `surfaces_present_over_white_and_uncovered_pixels_stay_white` |
| Input | Wheel lines (40 CSS px), touchpad pixels, arrows, Page Up/Down (7/8 page), space, Home scroll; the position never goes negative and the renderer's clamped, snapped position is kept; Escape and close end the loop | `scroll_inputs_move_and_stop_at_the_origin`, `render_reports_the_clamped_snapped_scroll_position` |
| Window | Opens and presents frames under Wayland and X11 (`--exit-after N`); without a window system it fails with exit status 1; view options are usage errors | `view_presents_frames_in_a_window_or_fails_cleanly_without_one` |
| Untrusted report | `render --report-scroll` prints `scroll X,Y`; the broker passes only well-formed lines and `view` accepts only finite non-negative positions | the tests above |

Open: TD-182 (the window still re-renders per frame and routes no page input; the long-lived renderer it needs is ADR 0069; Linux only).

## UI-05 — Scroll positions

Added 2026-11-21 (`rustic-layout/src/scroll.rs`, `rustic-cli/src/loader.rs`
`scrolled`, [ADR 0064](adr/0064-scrolling-and-compositor-scenes.md)).
`BlockLayout::scrolled` applies viewport and scroll-container positions to
an unscrolled layout in one pass, without laying out again; `dump-paint`,
`render` and `hit-test` take `--scroll X,Y` and `--scroll-box N=X,Y`.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Movement | Contents move by the negated position along the containing-block chain; nested containers add up; absolute boxes follow their containing block, fixed boxes stay; lines, inline boxes and glyphs move with their block | `the_viewport_scrolls_content_but_not_fixed_boxes_within_its_range`, `nested_scroll_containers_move_their_contents_and_clips`, `absolute_boxes_scroll_with_their_containing_block_not_their_parent` |
| Sticky | Sticky offsets re-solve at the scroll container's position | `sticky_boxes_take_their_offset_at_the_new_scroll_position` |
| Clips and ranges | Clips recomputed over moved padding boxes; positions clamp to `min..=max` from the scrollable overflow; zero is the identity; non-scroll-container positions are ignored | the tests above |
| CLI | Painted pixels and hit testing follow; bad values are usage errors; frames and popups do not inherit the options | `the_viewport_and_scroll_containers_scroll_without_moving_fixed_boxes`, `hit_testing_follows_the_scroll_position_and_bad_values_are_usage_errors` |
| Script scrolling | `window.scrollX`/`scrollY`/`pageXOffset`/`pageYOffset`, `scroll`/`scrollTo`/`scrollBy` (numbers or options) and `Element.scrollTop`/`scrollLeft`/`scroll`/`scrollTo`/`scrollBy`, clamped to layout ranges (the document element is the viewport in no-quirks mode; non-containers stay at 0); one `scroll` event per target before animation frames; `getBoundingClientRect` follows; the render paints the script's positions, `--scroll` overrides | `scripts_scroll_the_viewport_and_containers_and_the_render_follows` |

| Incremental frames | `rustic_raster::Frames::submit` repaints only `damage` tiles (full on the first frame or a new size; a failed repaint keeps nothing stale); `render --frames N` steps the clock 1/60 s per frame, runs due tasks and animation frames, paints incrementally, writes numbered PNGs and a repaint line per frame; split and single-process runs agree byte for byte | `submitted_frames_repaint_only_damage_and_equal_full_rasters`, `frames_repaint_incrementally_and_match_across_process_modes` |

| Viewport scenes | `rustic_raster::Scene`: lazily rasterized, cached content tiles at unscrolled coordinates plus a fixed/viewport-sticky overlay over a transparent canvas; frames copy visible tiles at the snapped offset, content changes drop only damaged tiles; layering refused unless the overlay is painted last; incremental frames equal fresh scenes byte for byte | `scenes_reuse_content_tiles_across_scrolls_and_equal_fresh_scenes`, `scrolled_frames_reuse_cached_content_under_a_fixed_overlay` |

| Container layers | Top-level scroll containers get `Scroller` layers: contents painted without their own and ancestors' clips (`without_clips_above`), composited through the scrollport at the snapped offset; the page splits into segments around them in paint order; ineligible containers (split runs, groups, rounded clips) paint into the page | `a_scroll_containers_contents_can_be_unclipped_for_a_layer`, `scroller_layers_show_their_contents_through_the_port_at_their_offset`, `scroll_containers_scroll_from_cached_layers` |

Remaining limits: TD-181 (scenes), TD-180 (script scrolling).

## Remote origins and the Windows network container

Added 2026-11-22 (`rustic_net::policy`, `rustic-cli/src/netproc.rs`,
`rustic_sandbox::windows`, [ADR 0066](adr/0066-remote-addresses-and-windows-network-container.md);
pays TD-157 and TD-176). `--allow-origin ORIGIN` lets one origin, and
`--allow-remote` every `http`/`https` origin, resolve through the system
resolver in the broker; `--allow-origin ORIGIN=ADDRESS` still routes an
origin to a loopback fixture and wins for that origin.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Public addresses only | A resolved name or IP-literal host connects only to a public unicast address; loopback, private, shared, link-local, unique-local, documentation, multicast, reserved and unspecified ranges are refused before any socket opens, including IPv4-mapped, NAT64 and 6to4 forms (`rustic_net::is_public`, `TransportError::NotPublic`) | `resolved_origins_reach_only_public_addresses`, `special_purpose_addresses_are_not_public`, `resolved_origins_never_reach_local_addresses` |
| Who resolves | The broker resolves (`NetworkPolicy::address`); the network process never resolves and re-checks every address it is given | the tests above |
| Windows confinement | Without a loopback fixture grant, the network process runs in its own `Rustic.Network` LPAC (internetClient, lpacCryptoServices, registryRead) | `the_windows_network_process_is_confined_for_remote_origins` |

The initial Linux checks were followed by native desktop CI. See
[ADR 0066](adr/0066-remote-addresses-and-windows-network-container.md) and the
[platform verification record](PLATFORMS.md#verification-status).

## ISO-05 — Trusted address and permission strip

Added 2026-11-22 (`rustic-cli/src/chrome.rs`, `rustic_shell::present`;
TD-173 partly paid). `rustic view` draws a strip above the page that the
broker renders itself, with scripts off, from the URL it committed
(`broker::committed_url`): the address (ASCII host, no credentials or
fragment, Secure/Not secure) and any permission prompt. Page pixels never
reach its rows and clicks there never reach the page.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Address | Hosts in ASCII form, credentials and fragments dropped, long addresses keep the end of the host and the start of the path; every value escaped and limited to printable ASCII | `addresses_show_ascii_hosts_without_credentials_or_fragments`, `elision_keeps_the_end_of_the_host_and_the_start_of_the_path`, `the_strip_escapes_what_it_shows_and_renders` |
| Prompts | Only secure contexts with a non-opaque origin, only with transient activation, one prompt at a time; buttons ignore clicks for 500 ms after it appears; decisions kept per origin for the session; three dismissals embargo the origin; navigation closes the prompt | `prompts_need_a_secure_origin_activation_and_no_other_prompt`, `early_clicks_are_ignored_and_answers_are_kept_per_origin`, `dismissals_embargo_and_navigation_closes_the_prompt`, `buttons_hit_only_while_a_prompt_is_shown` |
| Clipboard | Needs focus and transient activation | `clipboard_access_needs_focus_and_activation` |
| Separation | The shell composes strip and page so page pixels never reach the strip | `page_pixels_never_reach_the_trusted_strip` |

Open (TD-173): no page API reaches the prompt yet, because renderers live
for one frame; downloads get no quarantine metadata.

## ISO-01 — Out-of-process frames and popups

Added 2026-11-21 (`rustic-cli/src/loader.rs` `render_layers`,
`rustic-cli/src/broker.rs` `open_frame`, `rustic_net::navigation::FrameContainer`,
`rustic_raster::Surface::add_frame`, the protocol 2 frame messages,
[ADR 0062](adr/0062-out-of-process-frames.md)). In a split `render`, each
`<iframe>` document is loaded by the broker and rendered in a renderer of
its own with its own grant; the embedding renderer receives a handle, never
the frame's bytes or pixels, and the broker composites the frame by the
coverage the embedder reports.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Nested navigation | `FrameContainer`: `Destination::Iframe`, the top-level site for cookies and cache, no Lax cookies or same-site status under a cross-site ancestor, `data:` frames allowed (opaque), `sandbox` without `allow-same-origin` opaque; `frame-ancestors` (enforced) or else `X-Frame-Options` with HTML's multi-value rules | `frames_obey_frame_ancestors_x_frame_options_sandbox_and_cookie_context` |
| Embedder policy | CSP `frame-src`/`child-src`/`default-src` and mixed content on every hop (`Navigation::step`), the embedder's COEP `require-corp` | `network_frames_follow_frame_policies_and_third_party_rules` |
| Grants | Local frames only inside the embedder's directory, granted their own directory; `data:` and sandboxed local `srcdoc` frames get nothing; `srcdoc` inherits the embedder's grant; sandboxed frames get no storage and no scripts without `allow-scripts` | `local_frames_render_in_their_own_renderers_under_parent_content`, `a_frame_grant_is_its_own_directory_and_a_failing_frame_costs_only_its_pixels` |
| Compositing | The embedder paints accepted frames black, re-rasterizes each frame rectangle with it white and sends one coverage byte per pixel; the broker validates the surface (budgets, premultiplied, bounds, issued handles) and adds coverage × frame pixel, then encodes the PNG | `foreign_surfaces_are_checked_and_frames_add_by_coverage`, overlay pixel in `local_frames_render_in_their_own_renderers_under_parent_content` |
| Failure | Refused, missing, crashing, protocol-breaking, late or wrong-size frames paint white with one diagnostic; 16 frames per document, depth 3, 32 per command | `a_frame_grant_is_its_own_directory_and_a_failing_frame_costs_only_its_pixels` (crash, forged handle, self-framing page) |
| Popups | `window.open()` needs and consumes transient activation (`--click X,Y` is trusted host input), records the resolved URL, `noopener` and `noreferrer` (HTML feature tokenizing) and returns `null`; `_self`/`_parent`/`_top` open nothing | `window_open_needs_and_spends_transient_activation`, `boolean_features_follow_html_tokenizing` |
| Opener groups | The broker navigates each popup (opener as initiator, `no-referrer` for `noreferrer`) into its own renderer and grant, at most 4 per command and none from frames or popups; COOP of the opener (inherited by the initial `about:blank`) against the popup's decides the group; `noopener` always severs | `popups_need_a_gesture_and_coop_decides_their_browsing_context_group`, `coop_decides_browsing_context_group_switches` (the initial-`about:blank` exception now matches HTML: an opener's `same-origin-allow-popups` keeps an `unsafe-none` popup) |

Test hook `RUSTIC_TEST_FAULT` (`crash`, `probe`, `forge`) applies only to
renderers whose document URL contains `RUSTIC_TEST_FAULT_URL`; it grants
nothing. Open: transforms, non-linear blending and transparent frame
canvases (TD-177); frame scripting, single-process frames and frames in
dumps, `window.opener` and popup output (TD-178); `width`/`height`
attributes (TD-179); Window named access and cross-origin WindowProxy
objects (TD-130).

## ISO-07 — Network process

Added 2026-11-21 (`rustic_net::remote`, `rustic_ipc::network`,
`rustic-cli/src/netproc.rs`, [ADR 0061](adr/0061-network-process.md)).
In a split run every exchange the broker's policy grants runs in a
`rustic __network` child: socket, TLS, HTTP/1.1 framing and content
decoding. The broker keeps grants, CSP, mixed content, CORS, cookies,
the HTTP cache and ORB. `--single-process` keeps exchanges in process.
Under the sandbox on Linux the child runs in bubblewrap with only the
network namespace shared and an Internet-socket seccomp filter; on macOS
it confines itself with the Seatbelt network profile of ADR 0063
(outbound IP connections and the trust daemons only,
`the_seatbelt_network_process_reaches_only_internet_sockets`); Windows
starts it unconfined (TD-176).

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Hand-off | `Transport::with_connector` passes a request only after `NetworkPolicy::route` granted it, with the granted address and the exchange limits; the child re-checks the grant (loopback only) | every CLI network suite, which now runs through the network process |
| Protocol | `Role::Network` handshake; `Configure`, `Open`, `Cancel`, `Credit` / `Head`, `Body`, `Finished`, `Failed`; 16 MiB frames; every prefix and trailing byte refused; transport errors as checked numeric codes | `every_message_round_trips_and_every_prefix_is_refused`, `unknown_tags_and_oversized_bundles_are_refused`, `every_transport_error_survives_its_code`, fuzz target `ipc-frame` (sides 2 and 3) |
| Hostile replies | Heads revalidated (`ResponseHead::from_parts`, `Headers::append`, header count); body bytes beyond the credit window, events out of order, unknown exchange ids and unknown error codes kill the process | `events_flow_in_order_and_consumption_is_reported`, `out_of_order_events_are_refused`, `a_compromised_network_process_is_cut_off_by_the_broker` (credit overrun, `101` head, foreign id, unknown error) |
| Flow control | The child sends at most one window per exchange before the consumer returns credit; cancelling or dropping an exchange sends `Cancel` and fails it locally | `dropping_an_unfinished_exchange_reports_cancellation`, `a_failed_feed_ends_the_exchange` |
| Crash recovery | A dead or protocol-breaking process fails only its in-flight exchanges (`TransportError::NetworkProcess`), and the next request starts a fresh one, at most four per run; no request is retried | `a_crashed_network_process_fails_its_requests_and_is_replaced`, `a_network_process_that_crashes_every_time_cannot_loop` |
| Linux confinement | bubblewrap `--unshare-all --share-net`, read-only `/usr`, executable and trust store, cleared environment; seccomp `network_filter` admits `socket` only for `AF_INET`/`AF_INET6`; file reads, directory listing, process starts and Unix-domain (abstract) connections fail | `the_network_filter_adds_internet_client_sockets_only`, `the_sandboxed_network_process_reaches_only_internet_sockets` |

Test hook `RUSTIC_TEST_NETWORK_PROCESS` (`crash`, `crash-on:PATH`,
`credit-overrun`, `bad-status`, `foreign-exchange`, `unknown-error`,
`escape` with `RUSTIC_TEST_ESCAPE_FILE`, `_DIR` and `_ABSTRACT`) changes
only what the network process does; it grants nothing.

## ISO-03/ISO-04 — Renderer sandboxes on by default (Linux, Windows, macOS)

Added 2026-11-21 (`rustic-sandbox`, `rustic-cli/src/broker.rs`,
[ADR 0058](adr/0058-linux-renderer-sandbox.md),
[ADR 0060](adr/0060-windows-renderer-sandbox.md)). Split document
commands confine their renderer by default; `--no-sandbox` or
`RUSTIC_SANDBOX=0` opts out, `--sandbox` or `RUSTIC_SANDBOX=1` demands a
sandbox (on macOS the Seatbelt profile of
[ADR 0063](adr/0063-macos-renderer-sandbox.md), applied by the renderer to itself with `sandbox_init`,
on by default since its native verification on 2026-11-22;
`the_profile_denies_by_default_and_names_only_the_renderer`,
`paths_are_quoted_or_refused`), any other `RUSTIC_SANDBOX` value is
a usage error (`a_bad_sandbox_setting_is_a_usage_error`), and a sandbox
that cannot start is an error, never an unconfined run.

Linux: bubblewrap as before plus a seccomp-bpf allowlist built by
`rustic_sandbox::seccomp::renderer_filter` (about 75 measured calls,
`clone` without `CLONE_NEW*`, `ioctl` without `TIOCSTI`/`TIOCLINUX`,
`ENOSYS` for everything else including sockets, other ABIs killed),
handed to `bwrap --seccomp` as descriptor 3 by `/bin/sh`
(`dangerous_calls_fail_and_measured_calls_pass`,
`the_allowlist_has_no_duplicates_or_dangerous_calls`,
`clone_creates_threads_but_no_namespaces`,
`terminal_injection_ioctls_are_refused`, `other_abis_are_killed`,
`programs_are_within_kernel_limits_and_serialize_eight_bytes_each`, run
against an interpreter of the generated program). x86-64 and aarch64
have tables; aarch64 also ran the CLI suites, escape probes included,
on the native Linux ARM64 CI runner (green at `9961c1c`, 2026-11-22).

Windows: `rustic_sandbox::spawn_app_container` starts the renderer in
the `Rustic.Renderer` AppContainer as an LPAC with no capabilities,
suspended, with only its standard pipes inherited, no console, child
processes restricted, a minimal environment, in a job that kills it with
the broker's handle and admits one process
(`command_lines_quote_spaces_quotes_and_trailing_backslashes`,
`environment_blocks_are_sorted_terminated_and_validated`). Under LPAC
Winsock cannot start, so the renderer has no sockets; a plain
AppContainer still reached loopback services and was rejected.

Verification on native Linux x86-64 (WSL 2, Ubuntu, bubblewrap 0.11.1)
and native Windows 11 x64: `the_sandbox_denies_files_network_and_processes_or_fails_closed`
reads a file beside the document, lists a directory, writes a file,
connects to a loopback listener and starts a shell from a compromised
renderer; all succeed with `--no-sandbox` and all fail with `--sandbox`
and by default. Every CLI suite runs with the default sandbox on both
systems, and on Linux the pinned Window WPT selection too.

## ISO-02 — Split renderer process and brokered authority

Added 2026-11-20 (`rustic-ipc`, `rustic-cli/src/broker.rs`,
`rustic-cli/src/renderer.rs`, [ADR 0056](adr/0056-ipc-format.md)). Every
document command except `reftest` runs its document in a child process,
`rustic __renderer`, over the IPC channel on the child's standard
streams; `--single-process` keeps the old in-process path. No OS
restrictions are applied yet (ISO-03).
Since 2026-11-22 `reftest` runs in a renderer too (TD-171): the renderer
resolves each reference lexically and asks the broker for it, and the
broker serves only files inside the test's directory after symbolic links
resolve, so verdicts match a single-process run.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Channel | Role and version handshake; frames capped at 128 MiB and read in 64 KiB steps; canonical strict decoding; `Closed` on peer death | `every_message_round_trips_over_a_socket_pair`, `handshakes_must_match_protocol_version_and_role`, `hostile_frames_are_refused_without_allocating_their_claims`, `malformed_payloads_decode_to_errors`, `a_child_process_speaks_the_protocol_over_its_standard_streams`, fuzz target `ipc-frame` |
| Grant | The broker reads the granted file (canonical, regular, bounded) or navigates to the granted URL, and sends only the bytes, URL, charset, CSP, referrer policy, storage flag and granted font bytes | `split_and_single_process_runs_agree` and every CLI test, which now run split |
| Brokered requests | Subresources, `fetch()` and Web Storage are numbered requests the broker answers from its own grant: local documents only inside their directory (after symbolic links), network documents through the session's CSP, mixed-content, CORS and MIME checks; the renderer's byte budget never raises the broker's; local documents get no network and no storage | `a_compromised_renderer_cannot_reach_beyond_its_local_grant`, `a_compromised_renderer_cannot_reach_beyond_its_network_grant` |
| Output | The renderer returns its output; the broker writes standard output or the `--output` file only after `Done`. Renderer standard error is relayed with control characters escaped | `crashed_and_protocol_breaking_renderers_end_the_command_cleanly` |
| Failure | A renderer that exits early or sends a malformed frame ends the command with status 1 and no output; the broker kills a protocol-breaking renderer; the next command starts a fresh renderer with a fresh grant | same |

Site isolation ([ADR 0057](adr/0057-process-model-and-site-isolation.md),
`rustic_net::isolation`): COOP, COEP and `Origin-Agent-Cluster` parsing for
secure contexts, process keys (site, origin, unique), COOP group-switch
matching, and in the broker Opaque Response Blocking and COEP
`require-corp`/`credentialless` on every no-cors subresource
(`policies_parse_and_apply_only_to_secure_contexts`,
`coop_decides_browsing_context_group_switches`,
`process_keys_follow_sites_origins_and_opaque_documents`,
`orb_blocks_cross_origin_documents_and_data`,
`require_corp_needs_resource_policy_cross_origin`,
`opaque_response_blocking_and_coep_keep_other_sites_out_of_the_renderer`).

Linux sandbox ([ADR 0058](adr/0058-linux-renderer-sandbox.md), opt-in
when added; on by default since 2026-11-21, see ISO-03/ISO-04 above): the
renderer runs under bubblewrap with every namespace unshared, no
capabilities, a new session, a cleared environment and only read-only
`/usr` and its executable; it fails closed. A watchdog
stops a renderer after `--renderer-timeout` seconds
(`a_hung_renderer_is_stopped_by_the_watchdog`).

User activation (HTML §6.4.3, `navigator.userActivation`): trusted clicks
and non-Escape `keydown`s give 5 s of transient activation and sticky
activation; script-dispatched events never do; hosts ask
`ScriptedDocument::has_transient_activation` and spend it with
`consume_user_activation`
(`trusted_input_gives_transient_and_sticky_user_activation`). Downloads
(ADR 0055): without `--download-dir` a download is refused; with it the
broker saves the body under the last component of the sanitized name,
renames Windows device names, never overwrites (` (n)`), writes an
exclusive `.part` file and renames it, and never opens the file
(`downloads_are_saved_only_to_the_granted_directory_without_overwriting`).

Test hooks `RUSTIC_TEST_RENDERER_CRASH`, `RUSTIC_TEST_RENDERER_HANG` and
`RUSTIC_TEST_COMPROMISED_RENDERER` (`1`, `garbage`, `escape`, with the escape targets in
`RUSTIC_TEST_ESCAPE_ADDRESS`, `_FILE`, `_HOME` and `_DIR`) change only what the renderer does,
which the broker treats as hostile anyway; they grant nothing.

## NET-03 — fetch(), Headers, Request and Response

Added 2026-11-20 (`rustic-bindings/src/page/fetch.rs`). The embedder gives a
document its network with `FetchHost` (`ScriptedDocument::set_fetch_host`);
the CLI's host is the document's network session.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| `Headers` | Fetch §5.2: construction from pairs, records or `Headers`; `append`, `delete`, `get`, `getSetCookie`, `has`, `set`, `forEach`, `entries`/`keys`/`values`/`@@iterator` over "sort and combine" (`set-cookie` kept apart); name and value validation and normalization; guards `request` (forbidden request headers ignored), `request-no-cors` (only no-CORS-safelisted), `response` (`Set-Cookie` ignored), `immutable` (throws), using `rustic-net`'s classifications | `fetch_headers_request_and_response_follow_the_fetch_standard` |
| `Request` | URL parsed against the host's base URL, credentials in URLs refused; `method` (token, forbidden methods refused, normalized), `headers`, `body` (string; `text/plain;charset=UTF-8` by default), `mode` (`navigate` refused), `credentials`, `redirect`, `referrerPolicy`; no-CORS needs a safelisted method; GET/HEAD with a body refused; `clone()`, `text()`, `json()`, `bodyUsed` | same |
| `Response` | Constructor with `status` 200–599 (`RangeError`), `statusText`, `headers` (response guard), null-body statuses; `Response.error()`; `type`, `url`, `redirected`, `status`, `ok`, `statusText`, `headers`, `bodyUsed`, `text()`, `json()`, `clone()` | same |
| `fetch()` | Builds a `Request`; any error rejects; the host runs it and the filtered response resolves with immutable headers; a network error rejects with `TypeError` | same, `script_fetch_applies_cors_and_connect_src` |
| CLI host | Same session, cookies and cache as the document; CORS mode by default (`Origin` sent, cross-origin needs `Access-Control-Allow-Origin`); `connect-src` and mixed content rechecked on every hop before sending | `script_fetch_applies_cors_and_connect_src` |

Bodies are buffered asynchronously without blocking the script turn on
network I/O: when the `FetchHost` implements `start_fetch`, `poll_fetch`, and
`abort_fetch` (used by `NetworkSession` and split-process `BrokeredSession`
over `RendererMessage::AsyncFetch` / `BrokerMessage::AsyncFetch`), `fetch()`
and async `XMLHttpRequest` start the transfer immediately, return control to
script and interactive input, and settle through `ScriptedDocument::poll_host_sources`
as network events arrive (bounded at `MAX_ASYNC_SCRIPT_FETCHES = 64` concurrent
requests and 32 MiB buffered body per request). `RequestInit.signal`
(`AbortSignal`) and `xhr.abort()` cancel in-flight transfers immediately via
`FetchHost::abort_fetch` (`crates/rustic-engine/tests/async_fetch.rs`,
`crates/rustic-ipc/tests/channel.rs`). Synchronous test hosts without
`start_fetch` keep the blocking `FetchHost::fetch` fallback. In M9 the input now
also accepts an unshared fixed-length `BufferSource` or `URLSearchParams`. A
buffer body copies only the view's bytes and receives no implicit Content-Type.
Search parameters receive the UTF-8 form Content-Type when the caller leaves it
absent. Both classes expose `arrayBuffer()` and `bytes()`. These read the raw
body bytes and share the consumption state of `text()` and `json()`.
`fetch_binary_and_search_params_bodies_snapshot_the_input_and_consume_once`
covers mutation, detachment, MIME defaults and body consumption. The pinned
`request-structure.any.js` check for `Request.arrayBuffer()` now passes.

Window `Blob` accepts strings, buffer sources and other Blobs. It copies
input views, normalizes optional line endings and media type, and supports
byte-range slicing. Its `text()`, `arrayBuffer()` and `bytes()` methods
return new promises and can read the same Blob repeatedly. Fetch accepts
a Blob as input for either body class. `blob()` consumes a body using the
MIME type extracted from the current headers. The pinned Window tests
cover buffered reads, object identity, integer clamping and default MIME
types. Stream methods, File and FormData have separate coverage gaps.

`Response.json(data, init)` serializes using the intrinsic JSON algorithm
and supplies `application/json` when the caller leaves Content-Type absent.
The constructor and factory share ResponseInit conversion and status checks.
The pinned `response-static-json.any.js` cases exercise serialization,
header overrides, error propagation and UTF-8 bytes.

## NET-04 — Partitioned HTTP cache

Added 2026-11-20 (`rustic_net::http_cache`), used by every `Fetcher`
`GET` (RFC 9111 as a private cache).

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Partitioning | Keyed by network partition key (top-level site; a navigation uses the site it goes to) and URL without fragment; one site's entries never answer another's | `fresh_responses_are_reused_within_their_partition_only` |
| Storing | Complete `GET` responses with a cacheable status and a `Content-Length` up to 4 MiB; not `no-store` (response or request), `Vary: *`, `Authorization` requests or responses that set cookies | `uncacheable_responses_and_unsafe_methods` |
| Freshness | `max-age`, else `Expires` − `Date` (invalid `Expires` is stale), else 10% of `Date` − `Last-Modified` capped at a day; `Age` and residence time; `no-cache`, request `no-cache`/`Pragma: no-cache` and request `max-age` force revalidation | `fresh_responses_are_reused_within_their_partition_only`, `uncacheable_responses_and_unsafe_methods` |
| Validation | Stale entries send `If-None-Match`/`If-Modified-Since` (not over author conditionals); 304 replaces the stored header fields except framing and delivers the stored body; stale entries without validators are dropped | `stale_responses_revalidate_with_etags_and_304_freshens_them` |
| `Vary` | Stored request values of the named headers must match | `vary_selects_on_request_headers` |
| Invalidation | A non-error response to an unsafe method removes the URL in every partition | `uncacheable_responses_and_unsafe_methods` |
| Bounds | 512 entries and 32 MiB of bodies; least recently used first | `the_cache_evicts_least_recently_used_entries_at_its_limits` |

The cache is memory-only (persisting it with the profile is TD-168), and
a cacheable body is read whole before it is delivered (TD-161).

## NET-06 — Profiles, storage keys and Web Storage

Added 2026-11-20: the `rustic-storage` crate, the `Storage` binding and
the CLI's `--profile DIR` and `--private`.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Profiles | Ephemeral (default), private (never written) and persistent profiles; a persistent profile is a directory claimed by an exclusive `LOCK` file for the life of the `Profile` | `persistent_profiles_survive_reopening_and_are_locked`, `private_and_ephemeral_profiles_write_nothing` |
| Files | `RUSTICPF`, format version, payload length, payload, CRC-32; written to `<name>.tmp`, synced, renamed and the directory synced; a newer format refuses to open the profile and leaves the file untouched; a bad checksum, malformed payload or quota breach moves the file to `<name>.corrupt-N` and starts that store empty, reported as a `Recovery` | `files_round_trip_and_damage_is_detected`, `corrupt_files_are_quarantined_and_newer_formats_refused`, `readers_check_counts_before_allocating` |
| Storage keys | Serialized origin plus serialized top-level site; opaque origins have no key; `clear_origin` clears an origin in every partition | `keys_refuse_opaque_and_malformed_parts_and_round_trip`, `storage_is_partitioned_by_top_level_site_and_cleared_per_origin` |
| Quotas | Two bytes per UTF-16 code unit of keys and values: 5 MiB per storage key, 256 MiB per profile (shared with service records), at most 4,096 keys; a failed write changes nothing | `quota_boundaries_leave_the_area_unchanged`, `per_key_total_and_key_count_quotas_hold_exactly` |
| `Storage` | HTML §12.2.1 `length`, `key()`, `getItem()`, `setItem()`, `removeItem()`, `clear()`, and named properties through `rustic-js`'s new `HostNamed` exotic object (Web IDL §3.9 legacy platform object: visible names only, setter on `[[Set]]` and `[[DefineOwnProperty]]`, deleter, `[[PreventExtensions]]` refused); `QuotaExceededError` and `SecurityError` `DOMException`s; one object per getter | `named_getters_setters_and_deleters_follow_web_idl`, `web_storage_reflects_the_host_and_throws_without_one` |
| Session storage | `SessionStorage` per top-level session, memory only, copyable for auxiliary contexts | `session_storage_is_separate_and_copyable` |
| Cookies | Persistent cookies (with an expiry) are saved in the profile's `cookies` record after each network document and restored before the next navigation, revalidated and limited on import; session cookies are not saved | `persistent_cookies_round_trip_and_session_cookies_do_not`, `profiles_keep_local_storage_and_persistent_cookies_and_private_writes_nothing` |
| Preflight cache | Keyed by the network partition key (top-level site) too | `preflight_grants_do_not_cross_network_partitions` |
| CLI | Network documents get `localStorage` for (origin, own site); local files get none (opaque origin) | `profiles_keep_local_storage_and_persistent_cookies_and_private_writes_nothing` |

Not yet: `storage` events to other documents of the same storage key
(TD-167), a stale-lock check (TD-166), IndexedDB and the Storage
Standard's `navigator.storage` (M9).

## url.restart — Encoding confidence and change the encoding

Added 2026-11-20 for network documents ([ENCODING.md](ENCODING.md)).
`rustic_html::sniff_declared_encoding` returns the BOM or prescanned
`<meta>` encoding or nothing, `meta_charset` maps a declaration as the tree
builder does, and `locale_fallback_encoding` is HTML §13.2.3.3's table
(`zh-TW`/`HK`/`MO`/`Hant` Big5, other Chinese GB18030, unknown locales
windows-1252). The CLI records whether the encoding is certain (BOM,
response charset, reload) or tentative (prescan, fallback); after a
tentative load it looks for the first `<meta>` declaration in tree order
and, if it names a different encoding, loads the same response bytes again
with it (scripts run again, as after HTML's "navigate to the document
again"). Regression evidence: `declarations_and_locale_fallbacks`,
`undeclared_encodings_fall_back_by_locale_and_late_declarations_reload`.

## NET-02 — Documents and subresources over HTTP in the CLI

Added 2026-11-20 (`rustic-cli/src/network.rs`). Every document command
accepts an `http://` or `https://` URL in place of the file when each
origin it may reach is granted with `--allow-origin ORIGIN=ADDRESS`
(loopback addresses only, no DNS); `--ca-file PEM` replaces the platform
trust store. Without grants an `http(s)` argument is a usage error and
nothing is sent.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Document | `Navigation` over one `Fetcher` per run (cookie jar, preflight cache); downloads, 204/205 and non-HTML responses are errors; the response URL is the base URL and the document URL, its origin the document origin | `documents_load_over_http_with_policies_applied`, `ungranted_origins_and_bad_grants_fail_without_sending` |
| Encoding | HTML encoding sniffing: BOM, then the `Content-Type` charset, then the `<meta>` prescan; classic scripts use their response charset before the document's encoding (`complete_script_with_charset`), stylesheets pass it to CSS Syntax §3.2 | `documents_load_over_http_with_policies_applied`, `stylesheets_follow_redirects_and_need_text_css` |
| Subresources | Stylesheets, `@import`s, images and scripts go through `NetworkSession::fetch`: no-cors with credentials for classic elements, CORS for modules, `Referer` by the document's referrer policy, cookies from the document's responses | `documents_load_over_http_with_policies_applied` |
| Per-hop policy | `Fetcher::fetch_checked` asks before every hop, so CSP (`script-src`, `style-src`, `img-src`, nonces and `'strict-dynamic'`) and mixed content are rechecked after redirects before a request is sent | `client_policy_is_asked_before_every_hop`, `documents_load_over_http_with_policies_applied` |
| Inline script CSP and `eval` | The document's CSP is the engine's `ScriptPolicy`; `'unsafe-eval'` decides string compilation; violations print to standard error | `documents_load_over_http_with_policies_applied` |
| MIME checks | Scripts: `audio/*`, `image/*`, `video/*`, `text/csv` never run, `nosniff` requires a JavaScript MIME type; stylesheets must be `text/css` | `script_and_style_mime_checks`, `javascript_and_script_blocked_types`, `stylesheets_follow_redirects_and_need_text_css` |
| TLS | Certificates verify against the platform store or `--ca-file`; a failure fails the load, with no override | `https_documents_verify_certificates_against_the_given_roots` |
| Pinning | Stylesheet and image bytes are pinned in the document's applied snapshot on first read, so repeated layout reads see the same bytes and make no new requests | the tests above |

Bodies are read whole, one request at a time, and the quirks-mode
stylesheet MIME exception is not implemented (TD-165).

## NET-07 (partial) — Session history

Added 2026-11-20 as `rustic_engine::history`. `SessionHistory` is one
top-level traversable's bounded list of entries (URL, document state,
POST body for reload, serialized state, scroll restoration mode) with a
current index. Every traversal reloads the document: there is no
back/forward cache.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Push and replace | HTML "finalize a cross-document navigation": push truncates forward entries; replace swaps the current entry (`location.replace`, redirects during a reload) | `push_traverse_and_truncate` |
| Traversal and reload | Traverse by a delta returns the entry to load, an out-of-range delta is an error; reload returns the current entry with its POST body | `push_traverse_and_truncate`, `post_entries_and_state` |
| Bounds | At most 50 entries (Chromium's limit); the oldest entry is dropped | `the_list_is_bounded` |
| URL rewriting | `pushState`/`replaceState` URLs must be same-origin and keep the scheme, user, host and port (for `file:` only the query and fragment may change) | `url_rewriting_rules` |

Not yet: the script-facing `History` and `Location` bindings, downloads
broker contract and the WebSocket plan (NET-07's documentation part).

## NET-05 (partial) — CSP, mixed content and secure contexts

Added 2026-11-20 to `rustic-net` (`csp`, `mixed_content`) with the engine
hooks for scripts.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Parsing | CSP3 §2.2: serialized policies split on `,`, directives on `;`, names lowercase, first occurrence wins, invalid directives ignored; enforce and report-only dispositions from `Content-Security-Policy` and `-Report-Only` | `parsing_keeps_the_first_directive_and_splits_policies` |
| Fetch directives | `script-src-elem`/`-attr` → `script-src` → `default-src`, likewise for styles; `img`, `font`, `connect`, `media`, `object`, `frame`/`child`, `worker`, `manifest` | `fetch_directives_fall_back_to_default_src` |
| Source lists | `*` (not `data:`/`blob:`/`filesystem:`), scheme sources with the `http`→`https` upgrade, host wildcards, ports (`*`, default port upgrades), path prefixes ignored after redirects, `'self'` (including `ws`/`wss` upgrades), `'none'` | `source_expressions` |
| Inline content | Nonces (ignored when `'unsafe-inline'` is overridden by a nonce or hash), SHA-256/384/512 hashes (`ring::digest`), `'unsafe-inline'`, `'unsafe-hashes'` for attributes | `inline_scripts_and_styles` |
| Script URLs | Nonced elements allowed; `'strict-dynamic'` trusts non-parser-inserted scripts and drops host sources and `'unsafe-inline'` | `nonces_and_strict_dynamic_for_script_urls` |
| Other directives | `'unsafe-eval'` (engine refuses `eval`/`Function` with `EvalError`), `form-action`, `base-uri`, `frame-ancestors`, `sandbox` flags, `upgrade-insecure-requests` | `eval_forms_base_frames_sandbox_and_upgrades` |
| Report-only | Violations produced, nothing blocked; reports returned to the caller, not sent (TD-163) | `report_only_policies_report_without_blocking` |
| Engine hooks | `ScriptPolicy::allows_inline_script` gates parser-inserted inline scripts; `ClassicScriptRequest` carries `nonce` and `parser_inserted` for the host's URL check; `set_string_compilation_allowed(false)` | `script_policy_refuses_inline_scripts_and_string_compilation`, `hosts_can_refuse_string_compilation` |
| Mixed content | Secure documents upgrade `http:` images, audio and video to `https:` and block every other insecure subresource and `fetch()`; top-level navigations are not mixed content | `secure_documents_upgrade_images_and_block_the_rest` |
| Secure contexts | Potentially trustworthy origins (`https`, `wss`, `file`, loopback, `localhost`), inherited through `about:blank`/`srcdoc`, opaque `data:` documents are not secure | `secure_contexts` |

Inline `<style>` elements and `style` attributes are checked through
`rustic_style::InlineStylePolicy` (`csp_blocks_unnonced_inline_styles_and_style_attributes`);
event-handler content attributes are not compiled yet (TD-153). Not yet:
report delivery (TD-163).

## NET-02 (partial) — Navigation, referrer policy and data: URLs

Added 2026-11-20 to `rustic-net` (`navigation`, `referrer`, `data_url`,
`mime::sniff_unknown`) and `rustic-url` (`form`). The engine gains
`begin_network_scripted_document_with_clock`, whose script requests may
name any `http(s)` URL; the local entry point still rejects them.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| State machine | `Navigation` advances one hop per `step` over `Fetcher`: request, redirect (policy rechecked, `Referrer-Policy` of the redirect applied), response, then commit, download (`Content-Disposition: attachment` or a non-renderable type) or nothing for 204/205; cancellation between hops and the redirect limit end it | `redirects_step_by_step_then_commit_with_response_policies`, `no_content_downloads_and_sniffing`, `cancellation_and_redirect_limits` |
| Origins and policy containers | HTML "determining the origin": `about:blank` and `about:srcdoc` take the initiator's origin and a copy of its policy container, `data:` gets an opaque origin, HTTP(S) responses their URL's origin and a container built from `Content-Security-Policy` and `Referrer-Policy` | `local_schemes_inherit_or_get_opaque_origins` |
| Forms | `application/x-www-form-urlencoded` serializer in the form's encoding and parser (URL §5); GET replaces the query, POST sends a body with `Content-Type` | `form_submissions_navigate_with_get_queries_and_post_bodies`, `serializes_with_plus_and_percent_encoding`, `legacy_encodings_and_unmappable_characters`, `parser_round_trips_and_handles_edge_cases` |
| Referrer Policy | All eight policies, default `strict-origin-when-cross-origin`; header takes the last valid token; referrer stripped of credentials and fragment, origin-only above 4,096 bytes | `every_policy_against_same_cross_and_downgrade_targets`, `header_parsing_takes_the_last_valid_token`, `stripping_removes_credentials_and_fragments` |
| Request metadata | `Referer`, `Sec-Fetch-Dest`/`-Mode`/`-Site`/`-User` (site across the redirect chain) and `Accept-Language` on every `Fetcher` request | `referrer_and_fetch_metadata_follow_the_policies` |
| `data:` URLs | Fetch §4.2 processor and forgiving-base64: all 72 pinned WPT `data-urls.json` and 80 `base64.json` records pass | `data_urls` |
| Sniffing | MIME Sniffing §7.1 unknown-type rules for responses without `Content-Type`; `X-Content-Type-Options: nosniff` disables it | `unknown_types_are_sniffed`, `no_content_downloads_and_sniffing` |

The CLI loads documents and subresources through `Navigation` (next
section).

## NET-04 (partial) — Cookie jar and sites

Added 2026-11-20 to `rustic-net` with NET-03. [ADR 0054](adr/0054-sites-and-cookie-policy.md)
records the policy choices and the open Public Suffix List question.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| `site::PublicSuffixList` | `bundled()`: publicsuffix/list `d7d7f1fd` vendored and parsed once per process; host-supplied text (4 MiB cap, `//` comments, rule ends at whitespace, Unicode rules through domain-to-ASCII); public suffix by exception, then most labels, then the implicit `*` rule; registrable domain; trailing dots kept. `fallback()` has only the implicit rule | All 78 upstream `tests/tests.txt` vectors (`bundled_list_passes_the_upstream_test_vectors`), `suffixes_follow_rules_wildcards_and_exceptions`, `invalid_rules_and_oversized_lists_are_rejected` |
| `site::Site`, same-site | HTML "obtain a site", "same site", "schemelessly same site"; IP hosts are their own site; opaque origins compare by identity | `sites_and_same_site` |
| `site::is_potentially_trustworthy` | Secure Contexts §3.1 for `https`/`wss`, `127.0.0.0/8`, `::1`, `localhost` and `*.localhost`; `about:blank`, `about:srcdoc` and `data:` URLs | `potentially_trustworthy_origins` |
| `cookie::parse_set_cookie` | RFC 6265bis-15 §5.6: CTLs other than tab reject the header, nameless cookies, 4,096-byte name plus value, 1,024-byte attribute values, last attribute wins, `Expires`, `Max-Age` (saturating), `Domain` (leading dot removed, lowercase, empty ignored), `Path` (must start `/`), `Secure`, `HttpOnly`, `SameSite`, `Partitioned` | `name_value_pairs`, `attributes_last_wins_and_invalid_ones_are_ignored` |
| `cookie::parse_cookie_date` | §5.1.1 tokenizer and time/day/month/year productions, two-digit years, range checks, invalid calendar dates rejected, years from 1601 | `cookie_dates` |
| `CookieJar` storage | §5.7: `Max-Age` over `Expires`, 400-day cap, deletion by past expiry; `Domain` domain-match and public-suffix rule (host-only when the suffix is the host); IP hosts match exactly; default-path; `Secure` only from potentially trustworthy URLs; `HttpOnly` against non-HTTP APIs and on overwrite; non-secure cookies cannot shadow secure ones; `SameSite` other than `None` only from same-site requests or top-level navigations; `SameSite=None` needs `Secure`; case-insensitive `__Secure-`/`__Host-` prefixes and nameless-cookie prefix rule; replacement keeps creation time | `host_only_and_domain_cookies`, `paths`, `expiry_max_age_and_deletion`, `replacement_keeps_creation_order`, `secure_http_only_and_shadowing`, `prefixes`, `same_site_rules` |
| `CookieJar` retrieval | §5.8.3: host-only and domain matching, path-match, `Secure`, `HttpOnly`, `SameSite` with `Lax` and missing values allowed only on top-level navigations with safe methods (Lax-by-default), longest path then earliest creation, last-access update, `Cookie` header serialization | `paths`, `same_site_rules` |
| Third parties and CHIPS | Cross-site subresource requests neither send nor store unpartitioned cookies by default (`ThirdPartyCookies::Block`); `Partitioned` cookies need `Secure` and a top-level site and are only sent under that site | `third_party_cookies_are_blocked_unless_partitioned` |
| Limits | 180 per site, 3,000 total (configurable); expired first, then non-secure, then least recently used | `eviction_prefers_non_secure_and_least_recently_used`, `random_sequences_keep_the_jar_invariants` (3,000 random stores: unique identities, limits, `__Host-` invariants, nothing expired is sent) |

Cookie values never appear in `Debug` output. Not yet: the partitioned
HTTP cache and validators, persistence and partition keys (TD-160,
NET-06) and `document.cookie`.

## NET-03 (partial) — Fetch modes, CORS and filtered responses

Added 2026-11-20 to `rustic-net`. `fetch::Fetcher` runs Fetch's main fetch
for `http`/`https` over the NET-01 transport; it is blocking and has no
HTTP cache (TD-161). Nothing in the engine or CLI calls it yet.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Header classes (`cors`) | Fetch §2.2.2: forbidden methods and method normalization, CORS-safelisted methods, forbidden request headers (including `Proxy-`/`Sec-` prefixes and method-override values), forbidden response header names, CORS-safelisted request headers with value rules (128 bytes, unsafe bytes, language bytes, the three `Content-Type` essences, single non-suffix `Range`), no-CORS-safelisted headers, CORS-unsafe names (sorted, lowercase, the 1,024-byte rule), safelisted response names | `methods_are_classified_and_normalized`, `forbidden_request_headers`, `safelisted_request_headers`, `unsafe_names_are_sorted_lowercase_and_count_safelisted_bytes` |
| CORS check | Fetch §4.9 over the combined `Access-Control-Allow-Origin` (two values never match), `*` only without credentials, exact `Access-Control-Allow-Credentials: true` | `cors_check_follows_the_algorithm` |
| Preflight | Fetch §4.8: `OPTIONS` with `Accept: */*`, `Access-Control-Request-Method`, `Access-Control-Request-Headers` and `Origin`, no cookies; 2xx and CORS check; token lists for allowed methods and headers (malformed lists fail); case-sensitive methods; `*` only without credentials; `Authorization` never covered by `*`; `Max-Age` default 5 s, capped at 2 h | `preflight_validation`, `preflights_run_validate_and_are_cached` |
| Preflight cache | Keyed by serialized origin, URL without fragment and credentials; method and header entries with expiry; wildcard entries only for uncredentialed requests; cleared for an (origin, URL) after a failed CORS check; at most 1,024 keys (expired keys first, then a full clear) | `preflight_cache_matches_expires_and_is_bounded` |
| Main fetch | Method normalization and forbidden methods; `no-cors` requires `follow`; `same-origin` mode refuses other origins before connecting; tainting basic, cors or opaque per hop and never back to basic; CORS check on every CORS-tainted response including redirects; `Cross-Origin-Resource-Policy` for `no-cors`; default `Accept` (HTML types for navigations) | `same_origin_mode_refuses_other_origins_before_sending`, `no_cors_cross_origin_responses_are_opaque`, `cors_responses_need_allow_origin_and_filter_headers`, `resource_policy_blocks_no_cors_responses` |
| `Origin` header | Fetch §3.1: always for CORS-tainted requests, for other non-GET/HEAD requests through the referrer policy (`null` for `no-referrer`, downgrades and cross-origin `same-origin`) | `unsafe_methods_send_origin_by_referrer_policy`, `same_origin_responses_are_basic_and_hide_set_cookie` |
| Credentials and cookies | `include`, or `same-origin` with basic tainting; `Cookie` from the jar and `Set-Cookie` stored per hop, with same-site computed along the redirect chain from the request's site for cookies; navigations are top-level with their own site as partition | `credentialed_cors_sends_and_stores_cookies_when_allowed`, `same_origin_credentials_exclude_cross_origin_same_site_requests`, `navigations_store_lax_cookies_and_subresources_respect_same_site` |
| Redirects | Shared `rewrite_for_redirect` with `RedirectChain`; CORS redirects to URLs with credentials fail; cross-origin hops from a cross-origin URL taint the origin (`Origin: null`); `manual` gives an opaque-redirect response; every hop goes back through the policy | `cross_origin_redirects_taint_the_origin`, `manual_redirects_are_opaque_redirects` |
| Filtered responses | Basic drops `Set-Cookie`/`Set-Cookie2`; CORS keeps safelisted and exposed names (`*` without credentials); opaque has status 0, no headers, no URL and no visible body; opaque-redirect status 0 and no headers; `into_internal` gives the engine the unfiltered response | the tests above |

Not yet: the script-facing `fetch()`, `Headers`, `Request` and `Response`
bindings with header guards, decoded content codings (TD-158), `Referer`
and fetch metadata (TD-161), and the HTTP cache (NET-04).

## NET-02 (partial) — Redirects and response MIME types

Added 2026-11-20 to `rustic-net`, on top of NET-01. Nothing loads pages
over HTTP yet; the navigation state machine and the engine/CLI wiring are
the rest of NET-02.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| `mime::MimeType` | MIME Sniffing §4.4 "parse a MIME type" and §4.5 serialization: HTTP whitespace trimming, lowercase type, subtype and parameter names, first parameter wins, quoted-string values with escapes, invalid parameters dropped; `charset()` through the Encoding Standard labels | All 74 records of WPT `mimesniff/mime-types/resources/mime-types.json` and all 881 of `generated-mime-types.json`, with no expected failures |
| `mime::extract_mime_type`, `legacy_extract_encoding`, `split_header_value` | Fetch "get, decode, and split" (commas outside quoted strings), "extract a MIME type" (skips failures and `*/*`, later values win, a charset carries over within one essence) and "legacy extract an encoding" | All 20 records of WPT `fetch/content-type/resources/content-types.json`, one header line per value |
| `redirect::RedirectChain` | Fetch §4.4 without I/O: redirect statuses 301, 302, 303, 307, 308 with a `Location`; relative locations against the current URL; the request fragment kept when the location has none; duplicate differing `Location` values and unparsable ones are errors; only `http`/`https` targets; at most 20 redirects; POST on 301/302 and non-GET/HEAD on 303 become GET without body or request-body headers; cross-origin hops drop `Authorization`; modes follow, error and manual; the URL list | `crates/rustic-net/tests/redirects.rs` |
| `redirect::fetch_following_redirects` | Blocking driver: each hop is a new exchange through `Transport::start`, so the `NetworkPolicy` is checked again per hop and `https` still fails closed; redirect bodies are discarded | `every_hop_is_checked_against_the_policy`, `the_twenty_first_redirect_is_an_error` |

The WPT data is vendored unchanged under `crates/rustic-net/tests/fixtures/wpt`
from wpt `8c17bfeb` (the revision of the URL fixtures).
`tools/import_wpt_mime_tests.py` checks the pinned digests and generates
`mime_cases.rs`; `tools/check_repository.py` checks the manifest.

Not yet: referrer and referrer-policy updates on redirect (NET-02).
Request modes, CORS checks on redirect, credentials in redirect URLs and
opaque-redirect responses came with NET-03 in `fetch::Fetcher`.

## NET-01 — HTTP/1.1 transport without TLS

Started 2026-11-20 after the M5 completion review. New crate `rustic-net`
(std only, depends on `rustic-base` and `rustic-url`). [ADR 0051](adr/0051-transport-and-tls.md)
makes HTTP/1.1 Rustic code and proposes rustls for TLS;
[ADR 0052](adr/0052-network-io-model.md) is the I/O model and
[ADR 0053](adr/0053-loopback-fixture-server.md) the fixture server. Nothing
in the engine or CLI uses the transport yet; NET-02 connects it to
navigation.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| `Request` | Token method, `http`/`https` URL with a host; origin-form target without fragment or userinfo; `Host` with non-default port; `Content-Length` for bodies and POST/PUT/PATCH; `Connection: close`. Caller-supplied `Host`, `Content-Length`, `Transfer-Encoding`, `Connection`, `Keep-Alive`, `TE`, `Trailer`, `Upgrade` and CR/LF/NUL values are refused | `request.rs` tests, `content_length_response_and_request_serialization` |
| Response head | Incremental; `HTTP/1.x NNN [reason]` (higher 1.x minors read as 1.1), bare-LF line endings, leading blank lines ignored, obsolete folding unfolded to one space, malformed lines rejected, anything that cannot start a status line (HTTP/0.9) rejected on the first bytes; 1xx skipped up to `max_interim_responses`, 101 rejected; `max_head_bytes` (256 KiB) counts interim heads too, `max_header_count` 512 | `status_lines_versions_and_reason_phrases`, `header_lines_folding_and_malformed_lines`, `head_limits_count_interim_responses_and_header_lines` |
| Body framing | RFC 9112 §6.3: none for HEAD, 1xx, 204, 304; a single final `chunked` wins over `Content-Length` (as Chromium); other codings rejected; HTTP/1.0 with `Transfer-Encoding` reads to close; identical repeated lengths are one length, differing or non-decimal ones are errors; close-delimited otherwise; early close is `Truncated`, no byte at all is `Empty`. Chunk extensions ignored, trailers validated and dropped, chunk line and trailer sizes bounded; `max_body_bytes` bounds decoded bytes | `content_length_bodies`, `chunked_bodies_with_extensions_and_trailers`, `chunked_errors`, `chunk_line_trailer_and_body_limits`, `protocol_errors_and_limits_end_the_exchange` |
| Split invariance | Every response in the parser tests is also parsed at every two-piece split and byte by byte, with identical results; 3,000 random inputs never panic | `parse_all_splits`, `arbitrary_input_never_panics` |
| Authority | `NetworkPolicy` maps (scheme, host, effective port) to a loopback `SocketAddr`; non-loopback addresses are refused; anything not listed is `Blocked` before a socket opens | `policy.rs` tests, `origins_outside_the_policy_are_blocked_before_any_connection` |
| Exchange | One thread per request; events `Response`, `Body`, then `Finished` or `Failed`, none after the end; `cancel()` or drop stops within one `poll_interval` (10 ms) after connecting; `connect_timeout`, `idle_timeout` (no peer progress; consumer waits excluded) and optional `total_timeout`; refused connects reported | `events_arrive_in_order_and_stop_after_the_end`, `cancellation_and_drop_stop_the_exchange`, `idle_timeout_while_waiting_for_the_head_and_the_body`, `a_dripping_peer_is_not_idle_but_hits_the_total_timeout`, `refused_connections_are_reported`, `concurrent_exchanges_are_independent` |
| Backpressure | Body bytes count against `buffer_window` (256 KiB); the thread stops reading the socket while the window is full; a 4 MiB body through a 64 KiB window arrives byte-exact with the peak within one read of the window | `a_slow_consumer_bounds_buffered_bytes`, `pipe.rs` tests |
| Fixture server | `127.0.0.1:0`, scripted writes, pauses, drips and holds per request-target, request log and connection count, 404 default; `start_tls` serves the same scripts over TLS with a test certificate; a plain server closes on a TLS ClientHello | used by every test in `crates/rustic-net/tests/transport.rs` and `tls.rs` |
| Content codings | `Accept-Encoding: gzip, deflate, br` unless the request has its own or a `Range`; `Content-Encoding` undone last-applied first: `gzip`/`x-gzip` (RFC 1952 in `rustic-codecs`, members, flags, header CRC, CRC-32 and size), `deflate` (zlib, falling back to raw DEFLATE), `br` (incremental, `brotli-decompressor` without `std`); `identity` ignored, unknown codings passed through; output bounded by `max_body_bytes` (bombs stop at the limit), corrupt or truncated bodies are `InvalidContentCoding`; `HEAD`, 204 and 304 untouched; gzip/deflate buffer (TD-162) | `coding.rs` tests (every split, stacked `gzip, br`, 16 MiB bombs), `gzip.rs` tests, `content_codings_are_advertised_and_decoded` |
| TLS (ADR 0051) | rustls 0.23 with `ring`, TLS 1.3/1.2, ALPN `http/1.1`; `TlsConfig::platform()` (default, created on first `https` use) or `with_roots_pem`; no way to skip verification; handshake completed before the request under cancellation and idle checks; SNI for domains, IP SAN checks for addresses; certificate failures as `TransportError::Certificate` (unknown issuer, expired, wrong name, revoked, invalid), other failures as `TransportError::Tls`, never retried over `http`; close without `close_notify` is end of stream | `a_trusted_certificate_carries_the_exchange`, `certificate_errors_are_typed_and_never_bypassed`, `the_platform_verifier_does_not_trust_the_test_ca`, `tls_against_a_plaintext_peer_fails_without_downgrading`, `an_http_to_https_redirect_is_verified`, `secure_cookies_over_https` |

Plain HTTP/1.1 uses nonblocking I/O on Windows and pauses for one polling
interval when the socket would block. This keeps an active exchange within its
idle and total deadlines when short Winsock read timeouts would end it early
([ADR 0052](adr/0052-network-io-model.md),
`a_dripping_peer_is_not_idle_but_hits_the_total_timeout`).

Errors and `Debug` output carry no URL, header value or body
(`Headers` prints names only, `NetworkPolicy` a count). Debt taken:
TD-156 (thread and connection per exchange, no HTTP/2), TD-157 (no DNS;
its TLS half was paid by the TLS adapter), TD-158 (no content-coding
decoding, paid the same day with content codings).

## M6 entry — Encoding Standard decoders and encoders

Started 2026-11-18, in parallel with the end of M5, because it depends on no
M5 task. [ADR 0043](adr/0043-encoding-standard.md) chose an original
implementation over a reviewed crate; [ENCODING.md](ENCODING.md) is the
subsystem guide.

| Contract | Behavior | Regression evidence |
| --- | --- | --- |
| Data | Label table and every index generated from whatwg/encoding `be17ac5c`, inputs pinned by SHA-256, outputs checked by `--check` | `tools/generate_encoding_data.py`, `crates/rustic-encoding/data/manifest.json` |
| `Encoding` | All 40 encodings, "get an encoding" over 228 labels, names, output encodings | `labels_follow_get_an_encoding`, `output_encodings_and_classes` |
| `Decoder` | Every decoder as the standard's handler, restore queue across chunks, replacement and fatal modes, ASCII and valid-UTF-8 fast paths | Per-decoder tests, `streaming_matches_one_shot`, fuzz target `encoding` |
| `Encoder` | Per-scalar encoders returning unmappable values ("encode or fail"), ISO-2022-JP state and end escape, Shift_JIS/Big5 pointer rules, gb18030 side table | `encoders`, `iso_2022_jp_encoder`, `every_encodable_scalar_round_trips` |
| Hooks | `decode`, `bom_sniff`, `encode` (`&#NNNN;`), the UTF-8 decode variants | `hooks` |
| Stylesheets | CSS Syntax §3.2 fallback chain in `rustic_css::decode_stylesheet`; the CLI's local fetcher uses it (TD-28 paid) | `decode` unit tests, `stylesheets_decode_with_their_charset_rule` |

Compared with Chromium 157 (`tools/encoding_reference.js` and the
`compare_reference` example): 44,469,888 cases agree, including every
encoder on every scalar value. The 242 decoder differences are three
documented places where Chromium departs from the standard's text.
Transport encoding confidence and navigation replacement (`url.restart`),
URL query encoding and the TextDecoder/TextEncoder bindings remain.

## WEB-05 — Local HTML encoding replay

The CLI retains a bounded prefix of file bytes. A private UTF-8 parse
can find the first effective legacy declaration before the prefix is
replayed into the admitted document. A BOM takes precedence. The
encoding stays fixed after the definitive parser starts accepting bytes.
The parser reports it through the Document encoding getters and the
local host uses it to decode stylesheets and classic sources. The test
places a Windows-1252 declaration after an inline script and checks the
script's decoded text and single execution. [ADR 0044](adr/0044-local-html-encoding-replay.md)

URL query encoding (same day): `UrlParser::with_query_encoding` implements
the URL Standard's "percent-encode after encoding" for the queries of
special, non-WebSocket URLs, writing unmappable characters as
`%26%23NNN%3B`; `StyleLoader::with_document_encoding` uses it for `<base
href>` and `<link href>`, and `dump-style`/`render` pass the document's
selected encoding. Evidence: `crates/rustic-url/tests/query_encoding.rs`
(Shift_JIS, ISO-2022-JP escapes, ws/wss and non-special URLs, base queries)
and `link_and_base_urls_use_the_document_encoding_for_queries`.

## WASM-01/02 — Module decoding and core validation

`rustic-wasm` now decodes module sections into typed function signatures,
imports, exports, tables, memories, globals, tags, start, element and data
declarations. Names and data bytes borrow the input. Instruction and operand
vector budgets are cumulative across function bodies and initializer
expressions. The decoder checks all eight element and three data encodings.

`validate_module` builds import-first index spaces and checks declaration
limits, export names, start and tag signatures, constant expressions and
function references. The iterative body pass checks the numeric instruction
set, multi-value blocks and branches, locals, globals, direct and indirect
calls, abstract function and external references, and scalar and bulk
instructions for 32- and 64-bit memories and tables. Stack, local
and work limits apply before producing a `ValidatedModule`.

The integration suites in `crates/rustic-wasm/tests/sections.rs` and
`validation.rs` cover positive and malformed modules, unreachable stack
polymorphism, initializer visibility, and cancellation and resource limits.
The `wasm-binary` fuzz target exercises both passes. GC and concrete reference
types and legacy exception instructions
remain outside the supported profile.
[ADR 0077](adr/0077-wasm-decoding-and-execution-boundaries.md)

## WASM-03 — Bounded numeric interpreter

`NumericInstance::instantiate` prepares structured control targets and runs
the optional start function. The interpreter executes validated scalar
numeric instructions, locals, typed selection, multi-value control flow,
direct calls and direct tail calls. It preserves float bit patterns for
reinterpretation and reports Wasm traps at the originating instruction.
Execution uses explicit stacks, with separate preparation, invocation,
call-depth, control-frame and value limits. Cancellation is checked during
preparation and execution. Each invocation starts with a fresh budget.

`crates/rustic-wasm/tests/execution.rs` covers returns and branches that unwind
frames, loop arguments, recursive calls, tail-call frame reuse, numeric
boundaries, start traps and resource limits. The fuzz target runs compatible
zero-argument exports under a small execution budget.
[ADR 0077](adr/0077-wasm-decoding-and-execution-boundaries.md)

## WASM-04 — Instance globals and linear memory

`Instance::instantiate` creates independent local numeric globals and linear
memories, evaluates their initializers, applies active data segments
and then runs the start function. Function calls share that state. Changes
made before a trap remain visible to later calls.

The interpreter performs little-endian scalar loads and stores, tracks
memory size and growth in 64 KiB pages, and implements copy, fill,
`memory.init` and `data.drop`. It checks the full effective address and the
source and destination ranges before each transfer. Initial allocation and
growth share a total byte cap. Bulk work and initialization consume their
respective execution or preparation budgets.

`crates/rustic-wasm/tests/instances.rs` covers initialization order, isolated
instances, range failures, segment lifetime and allocation limits.
[ADR 0077](adr/0077-wasm-decoding-and-execution-boundaries.md)

A local run of the pinned core suite used WABT 1.0.42 to generate binaries
and replayed supported invocations in the original module context. Numeric
and control suites matched 13,224 executions and rejected 746 malformed or
invalid binaries. The memory, bulk-memory, multi-memory and global suites
matched 5,871 invocations and 20 instantiation traps and rejected 510
malformed or invalid binaries. The run used a 64 MiB instance cap for the
memory-growth fixtures and excluded cases that required linked imports or
types and instructions outside the implemented profiles.
[Pinned core suite](https://github.com/WebAssembly/spec/tree/fad6ff682c3dddf4dc35d9df6997ce91ebe15435/test/core)

### WASM-03/04 — Tables, references and indirect calls

Local instances initialize 32- and 64-bit tables and active element segments before
calling start. Passive segments retain their entries until `elem.drop`. The
interpreter implements indexed get and set, size and growth, copy, fill and
`table.init`. Tables and retained passive entries share an instance-wide entry
budget. Copy, fill and initialization check ranges and work before mutation.

Function references carry local function indexes inside the guest. The
interpreter carries references through globals, locals, control flow and
function calls. `call_indirect` and `return_call_indirect` check the table
entry and the callee's signature and distinguish bounds, null and signature
traps. Function exports invoked from Rust exchange scalar numbers.

The table tests cover equivalent signature indexes, indirect tail calls,
initialization order, segment lifetime, allocation limits, and failed writes.
A local replay of 13 files from the pinned suite matched 783 invocations and
8 instantiation traps and rejected 136 malformed or invalid modules. Cases
requiring linked modules, reference-valued host invocations or wider types and
instructions were outside that run.
[Pinned core suite](https://github.com/WebAssembly/spec/tree/fad6ff682c3dddf4dc35d9df6997ce91ebe15435/test/core)

Table instructions and indirect calls use the address width of the selected
table. A mixed-width copy uses an i32 length, and passive initialization
uses i32 for the source index and element count. The interpreter checks
full-width indices and ranges before converting to host indices. A table's
declared maximum can exceed the instance's shared element budget. Rejected
growth preserves entries and returns the width-appropriate failure value.

Window modules can use local table64 through scalar exports. The focused
tests cover indirect calls, mixed copies, failed allocation and indices
above 32 bits. A WABT 1.0.42 replay matched 2,492 executions and 81
validation rejections across ten pinned table64 fixtures. The replay covers
numeric host signatures and leaves the array-reference case in
`table_init64.wast` to the GC profile.
[Pinned table64 fixtures](https://github.com/WebAssembly/spec/tree/fad6ff682c3dddf4dc35d9df6997ce91ebe15435/test/core/memory64)

### WASM-05/06 — Numeric host function bindings

`Instance::instantiate_with_imports` links explicitly supplied Rust callbacks
by exact module and field names. It checks every declared import and signature
before applying segments or running start. Linked functions can serve as
exports and table entries. Direct and indirect calls use the same argument,
result, budget and cancellation checks.

The import tests cover start, re-exports, ordinary and tail calls, bad bindings,
host traps, cancellation and mismatched results. Replaying the pinned table
selection with five numeric provider bindings matched 1,881 invocations,
including 1,098 additional bulk table cases using imported functions. A
separate numeric, control and memory replay matched 16,108 invocations.
Window links numeric JavaScript callbacks by function index.
Reference-valued host calls, table bindings and threaded memories remain open.
[ADR 0079](adr/0079-wasm-function-imports.md),
[ADR 0083](adr/0083-wasm-js-function-imports.md)

### WASM-06 — Window module compilation and MIME/CSP

Window exposes `WebAssembly.validate`, `new WebAssembly.Module`, `compile`
and `compileStreaming`, plus the WebAssembly error constructors.
Module reflection reports ordered imports and exports and returns independent
copies of matching custom sections. Compilation uses the original decoder,
with per-operation resource and cancellation limits. Promise jobs retain
a byte snapshot for a BufferSource or consume the branded Fetch response.

Network compilation checks the response status, readability, and exact
`application/wasm` MIME type. The document's CSP applies to module
construction and both compilation entry points independently of string
evaluation. Validation can run under a compilation restriction. The eight
pinned Window WPT files cover compilation, validation and module reflection.
All 120 subtests pass.
Imported string builtins and asynchronous compilation scheduling remain open.
[ADR 0080](adr/0080-window-wasm-module-compilation.md)

### ECMAScript Annex B — Legacy percent functions

The global `escape` and `unescape` functions operate on UTF-16 code units.
They preserve lone surrogates and keep malformed percent sequences literal
on decode. Encoding uses the Annex B alphabet and uppercase hex digits.
The runtime test covers conversion, edge cases and intrinsic descriptors.
All 35 files in the two pinned Test262 Annex B directories pass. The
upstream Wasm module builder uses `unescape` for UTF-8 fixture names.

### WASM-05/06 — Owned instances and numeric Window exports

`Instance::instantiate_owned` consumes validated code, copies retained names
and passive data, and keeps mutable guest state after the input is released.
Window exposes `Instance`, `instantiate` and `instantiateStreaming` for
modules with numeric function, numeric global and unshared memory
imports and exports.
Exported functions retain their instance through the collector. Export aliases
share identity.
Arguments use JavaScript coercion, `i64` crosses as BigInt, multi-value results
are arrays, and execution traps surface as `WebAssembly.RuntimeError`.
Both pinned Instance WPT files pass all six subtests, covering the exports
getter and string tag. A network integration test covers streaming
instantiation under enforced and report-only CSP.

The standard-library heap baseline grew by 328 bytes for the Annex B
`escape` and `unescape` function objects and their properties. The standalone
ECMAScript agent still has no Window Wasm objects.

Shared memories remain open.
[ADR 0081](adr/0081-owned-wasm-instances.md)

Window implements numeric `WebAssembly.Global` construction, `value` and
`valueOf`. Numeric global exports have stable identity across aliases and
expose the interpreter's live storage, including mutations after the start
function. Numeric conversion and immutability checks apply before a write.
Four pinned Global WPT files pass all 132 subtests. Reference-typed globals
remain open.
[ADR 0082](adr/0082-wasm-numeric-globals.md)

### WASM-06 — Window numeric function imports

Each declared function import reads its module and field from the supplied
object in declaration order. Callbacks can run in start functions and reenter
the current instance. The browser applies numeric conversion in both
directions. A multi-value callback result is consumed as an iterable before
any result coercion. A JavaScript exception crosses the Wasm frames as the
original value. Promise instantiation propagates it through rejection.

Linking an existing Wasm function checks its numeric signature. Re-exporting
the linked function preserves its identity. Calls between instances preserve
numeric bit patterns, including NaN payloads. The host bounds interoperation
depth and result iteration. The three subtests in the pinned multi-value
Window fixture pass. [ADR 0083](adr/0083-wasm-js-function-imports.md)

### WASM-06 — Window numeric global imports

A numeric `WebAssembly.Global` links by identity and exact type and
mutability. Its re-exports use the original JavaScript wrapper. Standalone
globals and globals exported from another instance both share live storage
with their consumers. An immutable numeric import also accepts a Number
for the 32-bit integer and floating-point types or a BigInt for `i64`.
That primitive is snapshotted for the instance and can initialize local
globals. Function and global import indices are independent.

`instantiate(module, imports)` reads imports before it returns its promise
and runs start later. The byte and Fetch response overloads read imports
after compilation. Replacing an import property after the lookup leaves
the selected binding intact. A write to a selected mutable global remains
visible to the guest. [ADR 0084](adr/0084-shared-numeric-wasm-globals.md)

The pinned `Instance` and `instantiate` constructor fixtures exercise
numeric imports, memory links and synchronous Module lookup. They passed
71 of 86 subtests at the standalone-table checkpoint.

### WASM-06 — Window unshared 32-bit memory bindings

`WebAssembly.Memory` supports construction, `grow`, `buffer` and
`toFixedLengthBuffer`. JavaScript views and guest instructions use the same
backing bytes. Re-exporting an imported memory preserves its wrapper.
Successful growth, including zero pages, detaches the previous fixed-length
buffer. The next buffer preserves the old contents and exposes a zeroed tail.
Failed growth leaves the current view attached.

Linking checks the current minimum and declared maximum. Memory owned by one
instance shares an aggregate growth budget, including growth through any
exported wrapper. Browser-owned allocations are capped at 8 MiB per standalone
memory or per instance's locally allocated memories. Imported allocations
remain charged to their owner. [ADR 0085](adr/0085-wasm-fixed-memory-buffers.md)

The pinned runner preserves helper paths so the general Wasm and memory
assertion scripts can load together under their original basenames.

### WASM-04/06 — Unshared 64-bit memory

The validator checks the address width of each memory index, including
imports and active data destinations. The interpreter supports scalar
loads and stores, size and growth, fill, copy, and passive initialization
with the core memory64 operand types. Mixed-width copies use a 32-bit
length. Passive initialization uses a 64-bit destination for memory64
and 32-bit data offsets and lengths. Full-width bounds checks precede
host indexing and mutation.

Window accepts `address: "i64"` on `WebAssembly.Memory`. The constructor
converts the page counts to BigInt before checking the unsigned range;
`grow` converts its input the same way and returns the previous page
count as a BigInt. Memory imports require the declared address width.
Both widths use the allocation cap and buffer lifecycle described above.
[ADR 0086](adr/0086-wasm-memory64.md)

The native and Window regression tests cover address overflow, invalid
operand widths, live imports, growth and fixed buffer detachment. A local
replay generated with WABT 1.0.42 matched 5,343 invocations and 353 binary
or validation rejections across 14 files from the pinned memory64 suite.
The memory-only cases in the pinned import fixture also passed in Window
with 14 successful links and 22 incompatible imports rejected.
[Pinned memory64 suite](https://github.com/WebAssembly/spec/tree/fad6ff682c3dddf4dc35d9df6997ce91ebe15435/test/core/memory64)

### WASM-06 — Resizable unshared memory buffers

`WebAssembly.Memory.prototype.toResizableBuffer()` requires a declared
maximum and exposes that maximum as `maxByteLength`. It supports both
address widths. A resizable buffer keeps its identity and expands
when the guest grows memory, JavaScript calls `Memory.grow()`, or
`ArrayBuffer.resize()` requests a larger whole-page length. All three
paths use the same owning memory's byte budget. Length-tracking typed
arrays and DataViews see the new size, and explicit-length views keep
their original lengths.

Switching to a fixed or resizable buffer detaches the old buffer and
preserves the memory contents. The new wrapper and cache entry are
prepared before the bytes move. An attached buffer continues to
trace its allocation owner. [ADR 0087](adr/0087-wasm-resizable-buffers.md)

The six pinned memory WPT files pass 55 of 56 subtests. The five resizable
buffer cases and both fixed-buffer cases pass. Shared memory growth
accounts for the remaining expected failure.

### WASM-06 — Standalone Window tables

`new WebAssembly.Table` supports `anyfunc` and `externref` with both address
widths. The `length` getter and the return value of `grow` use Number for
`i32` and BigInt for `i64`. The `get` and `set` methods check the full
index before accessing an entry. Function tables accept Wasm functions
and `null`. External reference tables preserve JavaScript values and
their identity. Entries remain live through the table wrapper, including
the Wasm instance retained by a stored function.

Construction and growth admit at most 65,536 entries per table and charge
the JavaScript heap. Failed growth preserves the previous length and
entries. The regression tests cover collection, reentrant count coercion,
default values and the exact host limit. All 88 subtests in the five pinned
Window table WPT files pass.
[ADR 0088](adr/0088-window-wasm-tables.md)

### WASM-06 — Live function table exports

Window instances can export module-defined nullable function tables in both
address widths. Aliases return the same wrapper. `get`, `set`, `length` and
`grow` use the live interpreter table, so mutations through either API are
visible to guest instructions and JavaScript. Growth uses the allocating
instance's entry budget, including entries in other tables and passive segments.

A function read from a table shares the wrapper used by ordinary exports.
Functions reachable through the table alone are wrapped on demand. A table
can store null or any branded Wasm function in the agent. JavaScript calls
to a wrapper still require a numeric signature. The collector follows table
wrappers to their allocating instances, and traces the defining instances
of functions stored in each allocation. [ADR 0089](adr/0089-live-wasm-function-tables.md)
records the original export path. [ADR 0092](adr/0092-wasm-function-table-imports.md)
extends it to independently defined functions.

Six previously failing `Instance` and `instantiate` subtests now pass. They
exercise table exports under ordinary and empty names, including both promise
overloads. With function-table imports, all 86 subtests in those files pass.

Window also exposes module-defined nullable external-reference tables in both
address widths. JavaScript reads and writes the same entries as guest code.
Guest initialization uses null, and omitted JavaScript write and grow values
use undefined. The instance traces native references in guest state. Suspended
guest locals and operands stay rooted across imported calls, including JS
callbacks that reenter Wasm. The Window regression covers collection during a
callback, collection after overwriting an entry, identity, shared mutation,
bounds and failed growth. [ADR 0090](adr/0090-live-wasm-external-tables.md)

### WASM-06 — External-reference table imports

A module can import a standalone or previously exported nullable `externref`
table in either address width. Matching uses the table's current length,
declared maximum, address width and element type. A re-export returns the
original wrapper. Multiple import indices for one allocation share growth
and use overlap-safe copy. The allocation owner retains its slot budget.

Active elements write to imported tables before start. Initialization commits
the completed segment prefix on a guest bounds trap. The instance and its
imports are rooted during start, so collection in callbacks can follow private
guest state and suspended frames. Regression tests exercise shared identity,
growth, overlap, import mismatch, initializer ordering and start-time GC.
[ADR 0091](adr/0091-wasm-external-table-imports.md)


### WASM-06 — Function-table imports

Window links standalone and exported nullable `funcref` tables in both address
widths. They use the same import matching, growth pool, alias tracking and
re-export identity as `externref`. Entries retain the function's defining
instance and index, so a table write or bulk copy preserves function identity
across instances. Indirect and indirect tail calls check the callee's signature
before entering it. When they cross instances, the dispatcher carries numeric and nullable
reference values under the existing call-depth and work limits.
[ADR 0093](adr/0093-wasm-reference-interop.md) describes the reference boundary.

The host attaches runtime and import records before applying active segments.
Functions published by an earlier segment remain live if a later segment
traps. Regression tests cover the failed-instantiation prefix, collection while
a function remains reachable only from a suspended frame or an active callee,
reclamation after overwrite, exact maxima, and aliasing between table indices.

The pinned Window `Instance` and `instantiate` WPT files gained nine passes for
function-table imports, including empty module or field names and both promise
overloads. The full pinned Window selection has 1,289 passes and 79 expected
failures. [ADR 0092](adr/0092-wasm-function-table-imports.md)


### WASM-05/06 — Reference-valued calls and globals

Window function imports, exports, and cross-instance indirect calls exchange
`externref` and nullable function references alongside the scalar types.
A JavaScript object, symbol or primitive round-trips with its identity.
A function reference resolves to the original branded Wasm wrapper.
Imported callbacks can return references, including in multi-value iterables.
Multi-value exports preserve occupied slots whose values are undefined.
The Rust numeric execution entry points still use scalar-only signatures.

Window global constructors support `externref` and `anyfunc`. Imported and
exported wrappers share the live mutable cell. An immutable reference import
can also snapshot an ordinary host value. The collector traces the current
cell, reference arguments and results, and suspended frames. Regressions cover
callback result coercion, GC during reentry, direct and indirect calls across
instances, global re-exports, and collection after overwriting a global.
[ADR 0093](adr/0093-wasm-reference-interop.md)


### WASM-06 — Progressive Fetch compilation

For readable `application/wasm` network responses, Fetch supplies filtered
headers and a private body reader. The single-process and brokered renderer
paths pull chunks under bounded transport buffers. The incremental decoder
checks complete sections as they arrive and retains the decoded declarations
and code. It validates the complete module and builds reflection metadata at
EOF. A decoding error can reject and close the body before the rest arrives.
Both stream entry points enforce the MIME, status, CSP, byte and work limits.

IPC protocol 3 adds renderer-scoped Fetch body handles and bounded pull and
close messages. The broker remains responsible for network policy and limits.
Fetch body methods can consume the same reader, and cloning buffers the body
for the two consumers. Constructed responses and other MIME types continue
through the buffered body path. TD-200 tracks task scheduling off the agent's
promise reaction. [ADR 0094](adr/0094-wasm-progressive-response-decoding.md)

### WASM-07 — Shared memory and atomic instructions

The decoder reads shared memory limits and the `0xFE` threads instructions.
Tables cannot be shared. Validation requires a declared maximum for a
shared memory, and each atomic access must use its natural alignment. The
interpreter executes atomic loads, stores, read-modify-writes and
compare-exchanges for both memory widths and every access width, plus
`atomic.fence`, `memory.atomic.notify` and both waits. Atomic accesses
check bounds before alignment, and narrow accesses zero-extend their
result. A wait on an unshared memory traps.

A shared memory stays in its allocating agent, so `notify` finds no
waiters. A wait whose value differs returns 1. A matching wait returns 2
for a finite timeout. A negative timeout would block forever, so it traps.
`ExecutionLimits::can_block` selects whether an agent may wait. Window
instances cannot block, so a matching wait traps there. Memory imports must
match the declared sharing.

Window constructs and exports shared memories. Their `buffer` is a frozen
fixed-length SharedArrayBuffer that is replaced, never detached, after
growth. `toResizableBuffer()` gives a frozen growable SharedArrayBuffer whose
`grow()` grows the memory by whole pages. The views cannot be posted to
workers yet (TD-223).
[ADR 0096](adr/0096-wasm-threads-in-one-agent.md)
`crates/rustic-wasm/tests/atomics.rs` covers each instruction group,
masking, trap order, waits, validation and import matching.
`crates/rustic-bindings/tests/page.rs`
(`wasm_shared_memory_exposes_shared_array_buffers_that_never_detach`) covers
the Window views, Atomics on them, growth from either side and exports.

### WASM-08 — Fixed-width and relaxed SIMD

`v128` values cross the operand stack, locals, globals, select and the
Rust embedding as little-endian 128-bit integers. The decoder reads every
`0xFD` instruction and rejects the reserved codes. Validation checks lane
and shuffle indices and the natural alignment of vector loads and stores,
and admits `v128.const` in constant expressions.

The interpreter implements the integer, float, conversion, lane, shuffle,
swizzle and memory instructions, including extending, splatting,
zero-padding and lane loads and lane stores. Float lanes use the scalar
rules for NaN, signed zero and rounding. Relaxed SIMD uses the
deterministic profile, so results match on every host. JavaScript values
cannot carry `v128`: such calls and global accesses throw TypeError.
`crates/rustic-wasm/tests/simd.rs` covers each instruction family, trap
bounds and validation. [ADR 0097](adr/0097-wasm-simd-interpreter.md)

### WASM-09 — Exception handling

The decoder reads `throw`, `throw_ref` and `try_table` with `catch`,
`catch_ref`, `catch_all` and `catch_all_ref` handlers. Validation checks
each handler's payload against its label outside the protected block,
checks tag signatures and keeps `exnref` out of tables and globals.
Throwing unwinds blocks and calls to the first matching handler and
branches to its label with the payload and, for the reference forms, an
`exnref`. Rethrowing a caught reference keeps its payload. An exception
with no handler ends the invocation with `UncaughtException` and leaves
its tag and payload for the host. Tags have identity per instance and can
be imported and exported. A host raises an exception into the invocation
that called it, and the interpreter throws it at the call site. Window
provides `WebAssembly.Tag`, `WebAssembly.Exception` and `WebAssembly.JSTag`:
JavaScript throws from imports are catchable in Wasm, and an exception keeps
its JavaScript identity when it leaves again. `exnref` stays in the
invocation that caught it (TD-234).
[ADR 0103](adr/0103-wasm-exceptions-at-the-host-boundary.md)
`crates/rustic-wasm/tests/exceptions.rs` covers handlers, unwinding,
rethrow, null references and validation.
[ADR 0099](adr/0099-wasm-exceptions-in-one-invocation.md)

### WASM-10 — Extended constant expressions

Initializers for globals and segment offsets accept `i32` and `i64`
`add`, `sub` and `mul` in addition to constants, `global.get` of an
immutable global, `ref.null`, `ref.func` and `v128.const`. Other operators
remain non-constant. `crates/rustic-wasm/tests/constants.rs` checks global
and data offset arithmetic.

### WASM-12 — Typed function references

Value types may name a function type, `(ref null? $t)`, and the bottom
types `nofunc`, `noextern` and `noexn`. Validation gives each function type
the index of its first equivalent definition, so equivalent types match,
and applies the subtyping rules: non-null below nullable, concrete function
types below `func`, and the bottom types below their hierarchy. `ref.func`
produces a non-null reference of the function's type. `call_ref` and
`return_call_ref` call a typed reference and trap on null; `br_on_null`
and `br_on_non_null` branch on nullness and narrow the reference. Locals of
non-nullable types must be set before they are read, and a set inside a
block lasts only until the block ends. Tables of non-nullable references
need an initializer. Concrete types do not cross module or host
boundaries: such table and global imports are unsupported, and Window
rejects functions with concrete reference types at its boundary.
`crates/rustic-wasm/tests/typed_references.rs` covers calls, branches,
narrowing, equivalence and the validation rules.

### WASM-13 — Garbage-collected structs and arrays

The type section accepts recursion groups, `sub` and `sub final` types,
and struct and array types with packed `i8` and `i16` fields. Types are
canonicalized iso-recursively and declared supertypes must be earlier, not
final and structurally compatible. Validation covers the `0xfb`
instructions and `ref.eq`, with the `any`, `eq`, `i31`, `struct`, `array`
and `none` heap types. Each instance runs them on its own uncollected heap
capped by `InstanceLimits::gc_slots`; constant expressions may allocate.
GC values stay out of JavaScript (TD-254).
[ADR 0104](adr/0104-wasm-gc-heap-per-instance.md)
`crates/rustic-wasm/tests/gc.rs` covers execution and validation.

### WASM-11 — Byte compilation off the agent

With an event loop, `WebAssembly.compile()` and `instantiate()` from bytes
snapshot the input, check CSP, charge the work and start a bounded helper
thread that decodes and validates the module. A zero-delay Window task
waits for any remaining helper work, builds the Module and settles the
promise, so the rest of the script and its microtasks run while the helper
works. At most four helpers run per
process; beyond that, or without an event loop, compilation stays in a
promise job. A host that attaches a compilation signal gets the result
through `poll_host_sources`, which queues the settling task once the helper
has finished, and streamed responses whose reader can detach are read and
decoded on a helper too; brokered renderers still read streamed bodies on
the agent (TD-200).
[ADR 0101](adr/0101-wasm-helper-thread-compilation.md),
[ADR 0105](adr/0105-wasm-compilation-completion-source.md)
`crates/rustic-engine/tests/wasm_compile.rs` checks settlement order,
input snapshots, rejection and `instantiate()` from bytes.
