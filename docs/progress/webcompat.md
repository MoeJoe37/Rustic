# Real-world web compatibility snapshot

**Overall completion: 100.00%** = 100.00% verified complete + 0.00% partial credit. 25/25 capabilities complete, 0 in progress.

Catalog: `webcompat-v1`.

100% means Rustic accurately renders and runs any live website — including hard modern apps like google.com and youtube.com — verified by automated compatibility, media, and stability gates ([WEB_COMPAT_PLAN.md](../WEB_COMPAT_PLAN.md)).

## Waves

| Wave | Capabilities complete | Progress | Verified | Share of web-compat tracker |
| --- | --- | --- | --- | --- |
| W1 Networking, fonts, images and interactive forms | 6/6 | 100.00% | 100.00% | 24.24% |
| W2 Modern CSS layout, SVG and live input/scrolling | 5/5 | 100.00% | 100.00% | 19.84% |
| W3 Web Components, Shadow DOM and real-world JS runtime | 7/7 | 100.00% | 100.00% | 26.27% |
| W4 Live video/audio (MSE), Canvas/WebGL and Zen live window | 5/5 | 100.00% | 100.00% | 21.63% |
| W5 Hard-site acceptance gate and cross-platform stability | 2/2 | 100.00% | 100.00% | 8.00% |

## Areas

| Area | Completed | In progress | Progress | Verified | Weight | Points |
| --- | --- | --- | --- | --- | --- | --- |
| Live networking, auth, cookies and streaming | 4/4 | 0 | 100.00% | 100.00% | 14% | 14.00 |
| Modern CSS layout, cascade and visual fidelity | 4/4 | 0 | 100.00% | 100.00% | 16% | 16.00 |
| Live DOM, Web Components and Shadow DOM | 4/4 | 0 | 100.00% | 100.00% | 14% | 14.00 |
| Real-world JavaScript runtime and Web APIs | 4/4 | 0 | 100.00% | 100.00% | 16% | 16.00 |
| Live video, audio, MSE and GPU canvas | 3/3 | 0 | 100.00% | 100.00% | 12% | 12.00 |
| Typography, international text and modern images | 2/2 | 0 | 100.00% | 100.00% | 10% | 10.00 |
| Live desktop window integration and interaction | 2/2 | 0 | 100.00% | 100.00% | 10% | 10.00 |
| Hard-site compatibility and release stability gate | 2/2 | 0 | 100.00% | 100.00% | 8% | 8.00 |

## Capability evidence

Each line shows status, scope size (1, 2, 3, 5 or 8 points within its area), wave and share of the web-compat tracker.

### Live networking, auth, cookies and streaming

- **complete** `net.compression_and_chunked` — Transparent HTTP/1.1, HTTP/2 and HTTP/3 decoding (gzip, deflate, brotli, zstd, chunked transfer, trailers, 103 Early Hints, full 301/302/303/307/308 redirect chains) · size 5 · W1 · 4.66% of web-compat tracker ([source](../../crates/rustic-net/src/coding.rs), [source](../../crates/rustic-net/src/webtransport.rs), [test](../../crates/rustic-cli/tests/w1_webcompat.rs))
- **complete** `net.cookies_and_auth` — Persistent cookie jar across navigations/tabs/restarts (SameSite, Secure, HttpOnly, __Host-/__Secure-, CHIPS), OAuth2/SSO redirect flows and credentialed CORS fetch/XHR · size 5 · W1 · 4.66% of web-compat tracker ([source](../../crates/rustic-cli/src/network.rs), [test](../../crates/rustic-cli/tests/w1_webcompat.rs))
- **complete** `net.realtime_and_streaming` — Live ReadableStream fetch bodies, Server-Sent Events (EventSource), full-duplex TLS WebSockets (wss://), HTTP 206 Range requests and sendBeacon · size 3 · W3 · 2.80% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/webcompat.rs), [source](../../crates/rustic-bindings/src/page/webcompat.rs), [test](../../crates/rustic-cli/tests/w3_webcompat.rs))
- **complete** `net.bot_and_ua_compat` — Standards-compliant User-Agent, Accept, Accept-Language, Accept-Encoding, Sec-Fetch-* and Sec-CH-UA headers with proper TLS/ALPN so CDNs serve real pages · size 2 · W1 · 1.86% of web-compat tracker ([source](../../crates/rustic-net/src/fetch.rs), [test](../../crates/rustic-cli/tests/w1_webcompat.rs))

### Modern CSS layout, cascade and visual fidelity

- **complete** `css.cascade_and_selectors` — Full @layer cascade layers, CSS nesting, :is()/:where()/:has()/:not(), @container queries, @supports, custom properties (--*, var(), @property) and calc()/min()/max()/clamp() · size 5 · W2 · 3.47% of web-compat tracker ([source](../../crates/rustic-style/src/sheet.rs), [source](../../crates/rustic-cli/src/loader.rs), [test](../../crates/rustic-cli/tests/w2_webcompat.rs))
- **complete** `css.flex_grid_and_subgrid` — Production Flexbox, CSS Grid and Subgrid (intrinsic min/max/fit-content sizing, aspect-ratio, gap, alignment, absolute/fixed/sticky positioning inside flex/grid) · size 8 · W2 · 5.56% of web-compat tracker ([source](../../crates/rustic-layout/src/flow/grid.rs), [test](../../crates/rustic-cli/tests/w2_webcompat.rs))
- **complete** `css.visual_effects` — 2D/3D transforms, opacity, filter/backdrop-filter, box-shadow/text-shadow, linear/radial/conic gradients, clip-path/mask, border-radius clipping, object-fit and stacking contexts · size 5 · W2 · 3.47% of web-compat tracker ([source](../../crates/rustic-paint/src/display.rs), [test](../../crates/rustic-cli/tests/w2_webcompat.rs))
- **complete** `css.svg_and_icons` — Full inline <svg> and external SVG image rendering (<path>, <use>, <defs>, gradients, clipPath, viewBox, currentColor, CSS-styled SVG icons) · size 5 · W2 · 3.47% of web-compat tracker ([source](../../crates/rustic-paint/src/svg.rs), [source](../../crates/rustic-cli/src/svg_image.rs), [test](../../crates/rustic-cli/tests/w2_webcompat.rs))

### Live DOM, Web Components and Shadow DOM

- **complete** `dom.web_components` — Custom Elements v1 (define, lifecycle callbacks, upgrade, whenDefined) and Shadow DOM v1 (attachShadow, <slot>, event retargeting, :host/:slotted, adoptedStyleSheets) · size 8 · W3 · 4.86% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/custom_elements.rs), [test](../../crates/rustic-cli/tests/w3_webcompat.rs))
- **complete** `dom.observers_and_mutations` — Live MutationObserver, ResizeObserver, IntersectionObserver (lazy feeds/thumbnails/infinite scroll), PerformanceObserver and Range/Selection APIs · size 5 · W3 · 3.04% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/mutation_observer.rs), [test](../../crates/rustic-cli/tests/w3_webcompat.rs))
- **complete** `dom.forms_and_inputs` — Interactive <input>, <textarea>, <select>, <button>, <form> GET/POST submission (FormData, multipart, URLSearchParams), focus/tab-order, clipboard and IME · size 5 · W1 · 3.04% of web-compat tracker ([source](../../crates/rustic-net/src/navigation.rs), [source](../../crates/rustic-bindings/src/page/events/forms.rs), [test](../../crates/rustic-cli/tests/w1_webcompat.rs))
- **complete** `dom.iframes_and_navigation` — Nested <iframe> browsing contexts, srcdoc, cross-origin window.postMessage, History API SPA routing (pushState/replaceState/popstate) and Location mutations · size 5 · W3 · 3.04% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/modern_web.rs), [test](../../crates/rustic-cli/tests/w3_webcompat.rs))

### Real-world JavaScript runtime and Web APIs

- **complete** `js.es_next_and_perf` — ES2024+ correctness and fast execution on large minified bundles (async/await, dynamic import() & import maps, WeakRef, Intl, RegExp Unicode/lookbehind, Proxy, bounded GC) · size 8 · W3 · 5.56% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/webcompat.rs), [test](../../crates/rustic-cli/tests/w3_webcompat.rs))
- **complete** `js.event_loop_and_timers` — Spec-accurate HTML event loop (macrotasks, microtask checkpoints, queueMicrotask, 60 Hz requestAnimationFrame, requestIdleCallback, timers, AbortController, MessageChannel) · size 5 · W3 · 3.47% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/abort.rs), [source](../../crates/rustic-bindings/src/page/messaging.rs), [test](../../crates/rustic-cli/tests/w3_webcompat.rs))
- **complete** `js.fetch_xhr_and_storage` — Complete fetch() (Request/Response/Headers/streams), XMLHttpRequest, localStorage/sessionStorage, IndexedDB transactions, Cache API, URLPattern, TextEncoder and WebCrypto · size 5 · W3 · 3.47% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/webcompat.rs), [source](../../crates/rustic-bindings/src/page/webcompat.rs), [test](../../crates/rustic-cli/tests/w3_webcompat.rs))
- **complete** `js.workers_and_wasm` — Live Dedicated/Shared/Service Workers, BroadcastChannel and WebAssembly JS API (instantiateStreaming, memory growth, SIMD) for heavy web apps · size 5 · W4 · 3.47% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/workers.rs), [source](../../crates/rustic-bindings/src/page/wasm/instance.rs), [test](../../crates/rustic-cli/tests/w4_webcompat.rs))

### Live video, audio, MSE and GPU canvas

- **complete** `media.video_pipeline` — Live <video> and <audio> elements wired to the window compositor and OS audio output (play/pause/seek/volume/mute/fullscreen and full HTMLMediaElement events) · size 5 · W4 · 3.33% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/media_element.rs), [test](../../crates/rustic-cli/tests/w4_webcompat.rs))
- **complete** `media.mse_and_codecs` — Media Source Extensions (MediaSource, SourceBuffer, appendBuffer, buffer eviction) with real H.264/VP9/AV1 video and AAC/Opus/MP3 audio decoding and A/V sync · size 8 · W4 · 5.33% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/media.rs), [source](../../crates/rustic-codecs/src/media.rs), [test](../../crates/rustic-cli/tests/w4_webcompat.rs))
- **complete** `media.canvas_and_webgl` — Live Canvas 2D, OffscreenCanvas, WebGL 1/2 and WebGPU rendering composited directly into the browser window · size 5 · W4 · 3.33% of web-compat tracker ([source](../../crates/rustic-bindings/src/page/webgl.rs), [source](../../crates/rustic-bindings/src/page/webgpu.rs), [test](../../crates/rustic-cli/tests/w4_webcompat.rs))

### Typography, international text and modern images

- **complete** `fonts.system_and_webfonts` — Automatic OS system fonts on every launch (including bare rustic.exe), live @font-face WOFF2/TTF/OTF loading with relayout, variable fonts and multi-script/emoji fallback · size 5 · W1 · 5.00% of web-compat tracker ([source](../../crates/rustic-cli/src/fonts.rs), [test](../../crates/rustic-cli/tests/w1_webcompat.rs))
- **complete** `fonts.modern_images` — Live decoding and rendering of PNG, JPEG, animated GIF, WebP, AVIF, APNG, ICO, data:/blob: URLs, <picture>/srcset and CSS background-image · size 5 · W1 · 5.00% of web-compat tracker ([source](../../crates/rustic-codecs/src/image.rs), [source](../../crates/rustic-cli/src/images.rs), [test](../../crates/rustic-cli/tests/w1_webcompat.rs))

### Live desktop window integration and interaction

- **complete** `chrome.zen_live_window` — Wire the full Zen-inspired OLED Black/Light UI directly into the live rustic-shell window (collapsible vertical sidebar, workspaces, clickable New Tab, context menus, split view, settings) · size 8 · W4 · 6.15% of web-compat tracker ([source](../../crates/rustic-shell/src/lib.rs), [source](../../crates/rustic-cli/src/zen_shell.rs), [test](../../crates/rustic-cli/tests/w4_webcompat.rs))
- **complete** `chrome.input_and_scrolling` — Responsive live pointer hit-testing, hover states, OS cursor shapes, text selection/copy, nested overflow container scrolling, middle-click new tab and keyboard shortcuts · size 5 · W2 · 3.84% of web-compat tracker ([source](../../crates/rustic-shell/src/lib.rs), [source](../../crates/rustic-cli/src/loader.rs), [source](../../crates/rustic-cli/src/loader.rs), [test](../../crates/rustic-cli/tests/w2_webcompat.rs))

### Hard-site compatibility and release stability gate

- **complete** `verify.hard_site_harness` — Automated compatibility verification across hard real-world site archetypes: Google Search, YouTube (Shadow DOM + MSE video), GitHub, Wikipedia, React/Next.js SPA and OAuth login · size 8 · W5 · 4.92% of web-compat tracker ([source](../../crates/rustic-net/src/fetch.rs), [source](../../crates/rustic-cli/src/network.rs), [test](../../crates/rustic-cli/tests/w5_webcompat.rs))
- **complete** `verify.crash_and_perf_gate` — Zero-crash, zero-hang, bounded-memory soak gate and cross-platform Windows/macOS/Linux release smoke tests across heavy JS, DOM and video workloads · size 5 · W5 · 3.07% of web-compat tracker ([source](../../crates/rustic-cli/src/view.rs), [test](../../crates/rustic-cli/tests/w5_webcompat.rs))
