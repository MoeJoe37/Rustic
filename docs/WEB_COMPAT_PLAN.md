# Real-World Web Compatibility Plan (`webcompat-v1`)

This plan tracks the concrete engine, runtime, media, networking, and live
desktop-window work required so **Rustic** accurately renders and runs **any
live website** — from `google.com`, `wikipedia.org`, and `github.com` to
complex single-page and streaming applications like `youtube.com`, modern
React/Next.js apps, WebGL/Canvas apps, and OAuth/login flows.

Progress is measured strictly by verified source and test evidence in
[`progress/webcompat.json`](../progress/webcompat.json) and published to
[`docs/progress/webcompat.md`](progress/webcompat.md).

## Why hard websites currently break

1. **Networking & Auth:** Real sites depend on transparent HTTP/1.1–2–3
   compression (`gzip`, `br`, `zstd`), persistent cookies across navigations
   and redirects (`SameSite`, `__Host-`/`__Secure-`), credentialed CORS
   `fetch()`/`XHR`, streaming `ReadableStream`/SSE/WebSockets, HTTP `206`
   range requests, and standard `Sec-Fetch-*` / `Accept` headers.
2. **Modern CSS & SVG:** Modern pages rely heavily on CSS Grid/Subgrid,
   Flexbox intrinsic sizing, `@layer`, `:has()`/`:is()`/`:where()`, custom
   properties, `calc()`/`clamp()`, 2D/3D transforms, gradients, shadows,
   clipping, and inline/external `<svg>` icons.
3. **Web Components, Shadow DOM & Forms:** Sites like `youtube.com` are built
   on Custom Elements v1 (`ytd-*`) and Shadow DOM v1 (`attachShadow`,
   `<slot>`, `adoptedStyleSheets`), alongside `IntersectionObserver`,
   `ResizeObserver`, `MutationObserver`, interactive forms/inputs, `<iframe>`
   messaging, and History API SPA routing.
4. **Heavy JavaScript Bundles:** Real minified bundles (5–20 MB) require
   spec-accurate ES2024+ semantics, microtask/rAF event-loop timing, full
   `fetch`/`XHR`/`IndexedDB`/`WebCrypto`, `Worker`/`ServiceWorker`, and
   fast execution without hanging or running out of memory.
5. **Live Video, Audio & GPU Canvas:** `youtube.com` and streaming sites
   require live `<video>`/`<audio>` wired to the compositor and OS audio,
   **Media Source Extensions (MSE)** (`MediaSource` / `SourceBuffer`), and
   real H.264/VP9/AV1 + AAC/Opus decoding with A/V sync, plus live Canvas 2D
   and WebGL/WebGPU compositing.
6. **System Fonts, Web Fonts & Modern Images:** Bare desktop launches must
   always load OS system fonts (DirectWrite / CoreText / fontconfig), download
   `@font-face` WOFF2/TTF fonts with live relayout, and decode PNG/JPEG/GIF/
   WebP/AVIF/APNG/`data:`/`blob:` images.
7. **Live Desktop Window Integration:** The completed Zen-inspired OLED Black
   / Light UI (`docs/UI_UX_SPEC.md`) and full interactive pointer/scroll/
   selection/cursor behavior must run directly inside the live `rustic-shell`
   window.

## Delivery waves (W1–W5)

| Wave | Goal | Target milestone experience |
| --- | --- | --- |
| **W1** | Networking, fonts, images & interactive forms | `google.com`, Wikipedia, news/docs, and login forms load cleanly with real fonts, images, compression, cookies, and working search/form submission |
| **W2** | Modern CSS, SVG & live input/scrolling | Grids, flexbox, gradients, transforms, SVG icons, hover/cursor/selection, and nested scrolling render accurately across modern layouts |
| **W3** | Web Components, Shadow DOM & real-world JS runtime | YouTube's `ytd-*` shell, GitHub, Reddit, and React/Next.js/Vue SPAs hydrate, route, and respond interactively without errors or hangs |
| **W4** | Live Video/Audio (MSE + codecs), Canvas/WebGL & Zen live window | `youtube.com` plays video & audio with seeking, Canvas/WebGL apps render live, and the full Zen vertical-sidebar OLED UI runs in the desktop window |
| **W5** | Hard-site acceptance gate & cross-platform release verification | Automated end-to-end verification across Google, YouTube, GitHub, Wikipedia, SPAs, and OAuth flows with crash/perf bounds on Windows, macOS, and Linux |
