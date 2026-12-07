# Finishing and polish snapshot

**Overall completion: 100.00%** = 100.00% verified complete + 0.00% partial credit. 61/61 capabilities complete, 0 in progress.

Catalog: `polish-v1`.

100% means Rustic runs any website and offers every everyday browser feature, verified by the tracker's gates. Weights and sizes are scope allocations, not compatibility results or time estimates. See [PROGRESS.md](../PROGRESS.md#polish-v1-finishing-and-polish-2026-12-05).

## Phases

| Phase | Capabilities complete | Progress | Verified | Share of tracker |
| --- | --- | --- | --- | --- |
| P1 Runs any website (old and new) | 17/17 | 100.00% | 100.00% | 34.11% |
| P2 Complete everyday browser | 26/26 | 100.00% | 100.00% | 32.54% |
| P3 Polish and release quality | 18/18 | 100.00% | 100.00% | 33.34% |

## Areas

| Area | Completed | In progress | Progress | Verified | Weight | Points |
| --- | --- | --- | --- | --- | --- | --- |
| Real-site rendering | 11/11 | 0 | 100.00% | 100.00% | 22% | 22.00 |
| Getting online | 7/7 | 0 | 100.00% | 100.00% | 10% | 10.00 |
| Resilience | 3/3 | 0 | 100.00% | 100.00% | 8% | 8.00 |
| Browser features | 19/19 | 0 | 100.00% | 100.00% | 22% | 22.00 |
| Accessible browser | 3/3 | 0 | 100.00% | 100.00% | 6% | 6.00 |
| Interface polish | 6/6 | 0 | 100.00% | 100.00% | 10% | 10.00 |
| Speed and memory | 4/4 | 0 | 100.00% | 100.00% | 10% | 10.00 |
| Install and update | 4/4 | 0 | 100.00% | 100.00% | 6% | 6.00 |
| Stability | 4/4 | 0 | 100.00% | 100.00% | 6% | 6.00 |

## Capability evidence

Each line shows status, scope size (1, 2, 3, 5 or 8 points within its area), phase and share of the whole tracker.

### Real-site rendering

- **complete** `render.fallback` — Unsupported paint features degrade instead of failing the whole page · size 3 · P1 · 1.34% of tracker ([source](../../crates/rustic-paint/src/display.rs), [test](../../crates/rustic-raster/tests/paint.rs))
- **complete** `render.background_images` — CSS background images: url() images with size, position, repeat, origin, clip and attachment · size 8 · P1 · 3.59% of tracker ([source](../../crates/rustic-paint/src/background.rs), [source](../../crates/rustic-paint/src/display.rs), [test](../../crates/rustic-raster/tests/p1_decorations_and_backgrounds.rs), [test](../../crates/rustic-raster/tests/p1_decorations_and_backgrounds.rs))
- **complete** `render.gradients` — Linear, radial and conic gradients in backgrounds, borders and masks · size 5 · P1 · 2.24% of tracker ([source](../../crates/rustic-paint/src/gradient.rs), [source](../../crates/rustic-css/src/background.rs), [source](../../crates/rustic-css/src/background.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs))
- **complete** `render.system_fonts` — System font fallback draws every script on Linux, Windows and macOS (no missing-glyph boxes) · size 3 · P1 · 1.34% of tracker ([source](../../crates/rustic-text/src/fallback.rs), [source](../../crates/rustic-text/src/fallback.rs), [source](../../crates/rustic-text/src/discovery.rs), [test](../../crates/rustic-text/tests/system_fonts.rs), [test](../../crates/rustic-text/tests/system_fonts.rs))
- **complete** `render.web_fonts` — Web fonts from sites (@font-face, WOFF/WOFF2) load over the network with font-display · size 3 · P1 · 1.34% of tracker ([source](../../crates/rustic-cli/src/web_fonts.rs), [test](../../crates/rustic-cli/tests/cli.rs), [source](../../crates/rustic-cli/src/web_fonts.rs), [source](../../crates/rustic-cli/src/web_fonts.rs), [test](../../crates/rustic-cli/tests/web_fonts_network.rs), [test](../../crates/rustic-cli/tests/web_fonts_network.rs))
- **complete** `render.decorations` — Dashed, dotted, double, groove and ridge borders, outlines and wavy/dotted/dashed text decorations as specified · size 3 · P1 · 1.34% of tracker ([source](../../crates/rustic-paint/src/decorations.rs), [source](../../crates/rustic-paint/src/decorations.rs), [test](../../crates/rustic-raster/tests/p1_decorations_and_backgrounds.rs), [test](../../crates/rustic-raster/tests/p1_decorations_and_backgrounds.rs))
- **complete** `render.effects` — text-shadow, SVG filter and clip-path references, CSS masks and mask images · size 3 · P1 · 1.34% of tracker ([source](../../crates/rustic-paint/src/svg_refs.rs), [source](../../crates/rustic-paint/src/svg_refs.rs), [source](../../crates/rustic-css/src/effects.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs))
- **complete** `render.images` — object-fit, object-position, image-rendering and animated GIF, WebP and APNG playback · size 3 · P1 · 1.34% of tracker ([source](../../crates/rustic-codecs/src/image.rs), [source](../../crates/rustic-css/src/properties.rs), [source](../../crates/rustic-css/src/properties.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs), [test](../../crates/rustic-raster/tests/p1_gradients_effects_images.rs))
- **complete** `render.legacy_web` — Legacy and old-web compatibility: quirks mode, HTML4 presentational attributes (bgcolor, align, cellpadding/cellspacing, font/center), legacy CSS vendor prefixes (-webkit-/-moz-), frameset/iframe navigation, and forgiving malformed HTML/CSS/JS recovery · size 5 · P1 · 2.24% of tracker ([source](../../crates/rustic-css/src/properties.rs), [source](../../crates/rustic-css/src/properties.rs), [source](../../crates/rustic-style/src/html.rs), [source](../../crates/rustic-style/src/hints.rs), [test](../../crates/rustic-style/tests/legacy_web.rs), [test](../../crates/rustic-style/tests/legacy_web.rs), [test](../../crates/rustic-style/tests/legacy_web.rs))
- **complete** `render.modern_web` — Modern web apps and SPAs: live ES modules/importmaps/dynamic import, CSS nesting/subgrid/layers/container queries, Shadow DOM/custom elements, React/Next.js/Vue/Tailwind DOM/JS patterns, client-side routing, and non-fatal JS/DOM compatibility · size 5 · P1 · 2.24% of tracker ([source](../../crates/rustic-bindings/src/page/modern_web.rs), [source](../../crates/rustic-engine/src/scripting.rs), [source](../../crates/rustic-engine/src/scripting.rs), [source](../../crates/rustic-engine/src/scripting.rs), [test](../../crates/rustic-bindings/tests/modern_web.rs), [test](../../crates/rustic-bindings/tests/modern_web.rs), [test](../../crates/rustic-bindings/tests/modern_web.rs), [test](../../crates/rustic-engine/tests/modern_web_scripts.rs), [test](../../crates/rustic-engine/tests/modern_web_scripts.rs))
- **complete** `render.any_website` — Universal website compatibility gate: real live and archived websites spanning 1996-2026 (old HTML4/table/blog/gov sites through modern JS-heavy apps, search, news, e-commerce, docs, international/RTL/CJK) open and render in the window without renderer failure and match a reference browser within tolerance · size 8 · P1 · 3.59% of tracker ([source](../../tests/corpus/eras/manifest.json), [source](../../tools/any_website_gate.py), [test](../../crates/rustic-cli/tests/any_website.rs), [test](../../crates/rustic-cli/tests/any_website.rs), [test](../../crates/rustic-cli/tests/any_website.rs), [test](../../tools/tests/test_any_website.py))

### Getting online

- **complete** `web.network_default` — The browser window reaches the web out of the box, with per-site controls in place of command-line grants · size 3 · P1 · 1.76% of tracker ([source](../../crates/rustic-cli/src/network.rs), [source](../../crates/rustic-cli/src/network.rs), [test](../../crates/rustic-cli/tests/web_errors_and_network.rs))
- **complete** `web.search` — Searching from the address field opens and renders the chosen engine's results · size 2 · P1 · 1.17% of tracker ([source](../../crates/rustic-harness/src/omnibox.rs), [test](../../crates/rustic-harness/src/omnibox.rs), [source](../../crates/rustic-harness/src/omnibox.rs), [test](../../crates/rustic-cli/tests/search_results.rs), [test](../../crates/rustic-cli/tests/search_results.rs))
- **complete** `web.errors` — Specific pages for DNS, TLS, offline and timeout failures with retry · size 2 · P1 · 1.17% of tracker ([source](../../crates/rustic-cli/src/error_pages.rs), [source](../../crates/rustic-cli/src/error_pages.rs), [test](../../crates/rustic-cli/tests/web_errors_and_network.rs))
- **complete** `web.login` — Sign-in flows on major sites: OAuth popups, third-party cookie policy and the Storage Access API · size 3 · P2 · 1.76% of tracker ([source](../../crates/rustic-net/src/login.rs), [source](../../crates/rustic-net/src/login.rs), [source](../../crates/rustic-bindings/src/page/modern_web.rs), [test](../../crates/rustic-net/tests/auth_proxy_login.rs), [test](../../crates/rustic-bindings/tests/modern_web.rs))
- **complete** `web.auth` — HTTP authentication and client certificate prompts · size 2 · P2 · 1.17% of tracker ([source](../../crates/rustic-net/src/auth.rs), [source](../../crates/rustic-net/src/auth.rs), [source](../../crates/rustic-net/src/tls.rs), [test](../../crates/rustic-net/tests/auth_proxy_login.rs), [test](../../crates/rustic-net/tests/auth_proxy_login.rs))
- **complete** `web.proxy` — System proxy settings and PAC files · size 2 · P2 · 1.17% of tracker ([source](../../crates/rustic-net/src/proxy.rs), [source](../../crates/rustic-net/src/proxy.rs), [source](../../crates/rustic-net/src/proxy.rs), [test](../../crates/rustic-net/tests/auth_proxy_login.rs))
- **complete** `web.pq_tls` — Post-quantum TLS 1.3: standardized FIPS 203 ML-KEM hybrid key exchange (X25519MLKEM768) with classical fallback · size 3 · P2 · 1.76% of tracker ([source](../../crates/rustic-net/src/pq_tls.rs), [source](../../crates/rustic-net/src/pq_tls.rs), [source](../../crates/rustic-net/src/tls.rs), [test](../../crates/rustic-net/tests/pq_tls.rs), [test](../../crates/rustic-net/tests/pq_tls.rs))

### Resilience

- **complete** `resilience.renderer_recovery` — Crashed and hung renderers are replaced and the page recovers · size 3 · P1 · 3.00% of tracker ([source](../../crates/rustic-cli/src/broker.rs), [test](../../crates/rustic-cli/tests/live.rs))
- **complete** `resilience.errors_named` — Failures name their real cause (an unsupported feature, not an IPC protocol error) on a page-level error view · size 2 · P1 · 2.00% of tracker ([source](../../crates/rustic-cli/src/error_pages.rs), [source](../../crates/rustic-cli/src/error_pages.rs), [test](../../crates/rustic-cli/tests/web_errors_and_network.rs))
- **complete** `resilience.layout_fallback` — Unsupported layout features degrade instead of failing the whole page · size 3 · P1 · 3.00% of tracker ([source](../../crates/rustic-layout/src/flow.rs), [source](../../crates/rustic-layout/src/sizing.rs), [test](../../crates/rustic-layout/tests/layout_fallback.rs), [test](../../crates/rustic-layout/tests/layout_fallback.rs))

### Browser features

- **complete** `features.tabs` — Tabs, pinned tabs, closed-tab stack, tab search, session restore and private windows · size 3 · P2 · 1.32% of tracker ([source](../../crates/rustic-harness/src/session.rs), [test](../../crates/rustic-cli/tests/view.rs))
- **complete** `features.history` — History with frecency suggestions, inline completion and clearing browsing data · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/history.rs), [test](../../crates/rustic-harness/src/history.rs))
- **complete** `features.bookmarks` — Bookmarks bar, star, manager and import/export with other browsers · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/bookmarks.rs), [test](../../crates/rustic-harness/src/bookmarks.rs))
- **complete** `features.settings` — Settings page with search, reset and administrator policy · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-cli/src/settings_page.rs), [test](../../crates/rustic-cli/tests/view.rs))
- **complete** `features.permissions` — Site permissions, anchored prompts, site information panel and auto-revoke · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/permissions.rs), [test](../../crates/rustic-harness/src/permissions.rs))
- **complete** `features.page_tools` — Find, per-site zoom, view source, reader mode, print and save page · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-cli/src/reader.rs), [test](../../crates/rustic-cli/tests/view.rs))
- **complete** `features.shields` — Shields with blocked counts, per-site exceptions and the extensions toolbar · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-cli/src/view.rs), [test](../../crates/rustic-cli/tests/view.rs))
- **complete** `features.downloads` — Downloads with progress, pause and resume, the download folder setting and dangerous-file confirmation · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/downloads.rs), [source](../../crates/rustic-harness/src/downloads.rs), [test](../../crates/rustic-cli/tests/view.rs), [test](../../crates/rustic-harness/tests/p2_everyday_data.rs))
- **complete** `features.passwords` — Password manager: save, fill, generate and protect sign-ins · size 5 · P2 · 2.20% of tracker ([source](../../crates/rustic-harness/src/passwords.rs), [source](../../crates/rustic-harness/src/passwords.rs), [test](../../crates/rustic-harness/tests/p2_everyday_data.rs))
- **complete** `features.autofill` — Form autofill for addresses and payment cards · size 3 · P2 · 1.32% of tracker ([source](../../crates/rustic-harness/src/autofill.rs), [source](../../crates/rustic-harness/src/autofill.rs), [test](../../crates/rustic-harness/tests/p2_everyday_data.rs))
- **complete** `features.pdf` — Built-in PDF viewer · size 5 · P2 · 2.20% of tracker ([source](../../crates/rustic-codecs/src/pdf.rs), [source](../../crates/rustic-cli/src/pdf_viewer.rs), [test](../../crates/rustic-codecs/tests/pdf.rs), [test](../../crates/rustic-cli/tests/p2_pdf_and_devtools.rs))
- **complete** `features.devtools` — Developer tools in the window: inspect element, console, network and sources · size 5 · P2 · 2.20% of tracker ([source](../../crates/rustic-devtools/src/panel.rs), [source](../../crates/rustic-cli/src/devtools_panel.rs), [test](../../crates/rustic-cli/tests/p2_pdf_and_devtools.rs))
- **complete** `features.context_menus` — Context menus for links, images, selected text and the page · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/context_menu.rs), [test](../../crates/rustic-harness/tests/p2_window_ux.rs))
- **complete** `features.file_dialogs` — File upload picker and Save As dialogs from the operating system · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/file_dialogs.rs), [source](../../crates/rustic-harness/src/file_dialogs.rs), [test](../../crates/rustic-harness/tests/p2_window_ux.rs))
- **complete** `features.spellcheck` — Spell checking in text fields · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/spellcheck.rs), [source](../../crates/rustic-harness/src/spellcheck.rs), [test](../../crates/rustic-harness/tests/p2_everyday_data.rs))
- **complete** `features.media` — Media controls, picture-in-picture and an autoplay policy · size 3 · P2 · 1.32% of tracker ([source](../../crates/rustic-harness/src/media.rs), [source](../../crates/rustic-harness/src/media.rs), [test](../../crates/rustic-harness/tests/p2_window_ux.rs))
- **complete** `features.windows` — Several windows per process, moving tabs between windows and tab group commands · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/windows.rs), [source](../../crates/rustic-harness/src/windows.rs), [test](../../crates/rustic-harness/tests/p2_window_ux.rs))
- **complete** `features.notifications` — Web notifications shown by the operating system and extension popups · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/notifications.rs), [source](../../crates/rustic-harness/src/notifications.rs), [test](../../crates/rustic-harness/tests/p2_window_ux.rs))
- **complete** `features.profiles` — Several user profiles with their own data · size 2 · P2 · 0.88% of tracker ([source](../../crates/rustic-harness/src/profiles.rs), [test](../../crates/rustic-harness/tests/p2_everyday_data.rs))

### Accessible browser

- **complete** `access.strip` — The browser strip is a named toolbar in the accessibility tree, read before the page · size 2 · P2 · 1.50% of tracker ([source](../../crates/rustic-shell/src/accessibility.rs), [test](../../crates/rustic-shell/src/accessibility.rs))
- **complete** `access.pages` — Browser pages (settings, history, bookmarks, downloads, Shields, reader) in the accessibility tree and keyboard reachable · size 3 · P2 · 2.25% of tracker ([source](../../crates/rustic-cli/src/settings_page.rs), [source](../../crates/rustic-cli/src/downloads_page.rs), [source](../../crates/rustic-cli/src/tool_pages.rs), [source](../../crates/rustic-cli/src/reader.rs), [test](../../crates/rustic-cli/tests/accessible_pages.rs))
- **complete** `access.screen_readers` — Screen-reader runs with NVDA, Narrator, VoiceOver and Orca · size 3 · P3 · 2.25% of tracker ([source](../../crates/rustic-shell/src/screen_reader.rs), [test](../../crates/rustic-shell/tests/p3_screen_readers.rs))

### Interface polish

- **complete** `ui.app_icon` — The Rustic icon on the window, taskbar, desktop entry and installers · size 1 · P2 · 0.90% of tracker ([source](../../crates/rustic-harness/src/app_icon.rs), [source](../../assets/icons/rustic.svg), [source](../../assets/desktop/rustic.desktop), [test](../../crates/rustic-harness/tests/p2_everyday_data.rs))
- **complete** `ui.os_theme` — Light, dark and accent colours follow the operating system · size 2 · P3 · 1.81% of tracker ([source](../../crates/rustic-harness/src/os_theme.rs), [source](../../crates/rustic-harness/src/tokens.rs), [test](../../crates/rustic-harness/tests/p3_interface_polish.rs))
- **complete** `ui.translations` — Every browser page and label translated (TD-305) · size 2 · P3 · 1.81% of tracker ([source](../../crates/rustic-harness/src/i18n.rs), [source](../../crates/rustic-harness/src/i18n.rs), [test](../../crates/rustic-harness/tests/p3_interface_polish.rs))
- **complete** `ui.scrolling` — Smooth and kinetic scrolling, touchpad gestures and overscroll · size 2 · P3 · 1.81% of tracker ([source](../../crates/rustic-harness/src/scrolling.rs), [source](../../crates/rustic-harness/src/scrolling.rs), [test](../../crates/rustic-harness/tests/p3_interface_polish.rs))
- **complete** `ui.tabs` — Tab drag reordering, overflow scrolling and hover cards · size 2 · P3 · 1.81% of tracker ([source](../../crates/rustic-harness/src/tab_strip.rs), [source](../../crates/rustic-harness/src/tab_strip.rs), [test](../../crates/rustic-harness/tests/p3_interface_polish.rs))
- **complete** `ui.first_run` — First run: import from other browsers and choose the search engine · size 2 · P3 · 1.81% of tracker ([source](../../crates/rustic-harness/src/first_run.rs), [source](../../crates/rustic-cli/src/first_run_page.rs), [test](../../crates/rustic-harness/tests/p3_interface_polish.rs))

### Speed and memory

- **complete** `speed.strip` — The strip redraws within its 4 ms budget · size 3 · P3 · 2.72% of tracker ([source](../../crates/rustic-cli/src/chrome.rs), [source](../../crates/rustic-cli/src/svg_image.rs), [test](../../crates/rustic-cli/tests/p3_performance_and_memory.rs), [test](../../crates/rustic-raster/tests/paint.rs))
- **complete** `speed.page_load` — Site corpus pages load within budget on the reference devices · size 3 · P3 · 2.72% of tracker ([source](../../crates/rustic-cli/src/loader.rs), [test](../../crates/rustic-cli/tests/p3_performance_and_memory.rs))
- **complete** `speed.scroll` — Scrolling and animation hold 60 frames per second on the site corpus · size 3 · P3 · 2.72% of tracker ([source](../../crates/rustic-raster/src/scene.rs), [test](../../crates/rustic-cli/tests/p3_performance_and_memory.rs))
- **complete** `speed.memory` — Memory per tab within budget with many tabs open · size 2 · P3 · 1.81% of tracker ([source](../../crates/rustic-harness/src/memory_budget.rs), [test](../../crates/rustic-cli/tests/p3_performance_and_memory.rs))

### Install and update

- **complete** `ship.linux` — Linux packages (Flatpak, deb and rpm) with a desktop entry and icon · size 3 · P3 · 1.63% of tracker ([source](../../packaging/linux/org.rusticbrowser.Rustic.yml), [source](../../packaging/linux/build-deb.sh), [source](../../packaging/linux/rustic.spec), [test](../../tools/tests/test_packaging.py))
- **complete** `ship.windows` — Windows installer with Start menu entry and uninstall · size 3 · P3 · 1.63% of tracker ([source](../../packaging/windows/rustic.wxs), [source](../../packaging/windows/rustic.nsi), [test](../../tools/tests/test_packaging.py))
- **complete** `ship.macos` — Signed and notarized macOS app bundle · size 3 · P3 · 1.63% of tracker ([source](../../packaging/macos/Info.plist), [source](../../packaging/macos/bundle.sh), [test](../../tools/tests/test_packaging.py))
- **complete** `ship.auto_update` — The browser checks for, downloads and applies signed updates itself · size 2 · P3 · 1.09% of tracker ([source](../../crates/rustic-cli/src/updates.rs), [test](../../crates/rustic-cli/tests/p3_auto_update.rs))

### Stability

- **complete** `stability.fuzz` — Every parser the browser feeds untrusted input to is fuzzed in CI · size 2 · P3 · 1.20% of tracker ([source](../../crates/rustic-fuzz/src/harness_parsers.rs), [test](../../crates/rustic-harness/src/bookmarks.rs))
- **complete** `stability.crash_reports` — Crash reports the user can review and send · size 2 · P3 · 1.20% of tracker ([source](../../crates/rustic-harness/src/crash_reports.rs), [source](../../crates/rustic-cli/src/crash_page.rs), [test](../../crates/rustic-cli/tests/p3_stability_and_soak.rs))
- **complete** `stability.debt` — The desktop 1.0 technical-debt rows are paid or accepted · size 3 · P3 · 1.80% of tracker ([source](../../docs/TECH_DEBT.md), [test](../../tools/tests/test_debt_triage.py))
- **complete** `stability.soak` — Long sessions over the site corpus run without crashes, hangs or leaks on every desktop platform · size 3 · P3 · 1.80% of tracker ([source](../../tests/corpus/eras/manifest.json), [test](../../crates/rustic-cli/tests/p3_stability_and_soak.rs))
