# Rustic

[![CI](https://github.com/moejoe37/Rustic/actions/workflows/ci.yml/badge.svg)](https://github.com/moejoe37/Rustic/actions/workflows/ci.yml)

Rustic is an independent browser engine being built from scratch in Rust. The
goal is a standards-oriented, embeddable engine with its own HTML/CSS pipeline,
DOM, layout, painting, JavaScript runtime, and web platform integration.

Rustic must run on **any device that can run a browser**. The release platforms
are **Windows, macOS, Linux, Android, and iOS/iPadOS** on every CPU they ship
on: x86-64, ARM64, 32-bit ARM and 32-bit x86, with RISC-V, big-endian and other
architectures kept working too. CI runs the full test suite natively on x64 and
ARM64 Linux, Windows and macOS, under emulation on 32-bit ARM, 32-bit x86,
RISC-V and big-endian s390x, and compile-checks Android, iOS and further targets.
Android and iOS hosts, on-device rendering, input and runtime validation are
still planned; a first desktop window host exists (`rustic view`). See
[platform support](docs/PLATFORMS.md) and the [mobile plan](docs/MOBILE.md).

**Current stage: M11 web platform parity complete (next: M12 performance leadership).**
M1–M11 are complete for their declared scope. Rustic's own pipeline turns HTML
into pixels through parsing, the CSS cascade, block/inline/flex/grid/table
layout, incremental relayout and containment, OpenType/variable/color text
shaping, image/media decoding, Canvas 2D, WebGL 1/2, WebGPU/WGSL, wide-gamut/HDR
color management, and both CPU and GPU compositors, with resize/zoom, hit
testing, and printing.

- **M1–M4 (Core, Layout, Text, Paint, JavaScript):** Arena-owned DOM, HTML5
  tokenizer/tree builder, CSS cascade and layout, OpenType shaping, image
  codecs, and Rustic's own ECMAScript engine (parser, tracing GC heap, bytecode
  VM, modules, BigInt, Proxy, TypedArrays/Atomics, and ECMA-402 Intl over
  pinned CLDR/TZ data; see [JS.md](docs/JS.md)).
- **M5–M6 (Scripted Documents & Networking):** Live `window`/`document`
  bindings, events, timers, `MutationObserver`/`ResizeObserver`, forms,
  HTTP/1.1–2–3 with TLS, Fetch, CORS, cookies, HTTP cache, CSP, mixed content,
  profiles, Web Storage, and all 40 [Encoding Standard](docs/ENCODING.md)
  encodings ([SCRIPTING.md](docs/SCRIPTING.md)).
- **M7–M8 (Process Isolation & Desktop Alpha):** Multi-process broker,
  confined renderer (bubblewrap+seccomp on Linux, AppContainer on Windows,
  Seatbelt on macOS), confined network process, confined wgpu GPU compositor
  process with byte-exact CPU parity and crash recovery, native desktop shell
  (`rustic view`) on Linux/Windows/macOS, AccessKit accessibility bridges,
  DevTools/automation (`rustic automate`), and cross-engine performance harness
  ([M7 review](docs/reviews/2026-11-22-m7-completion.md),
  [M8 review](docs/reviews/2026-11-23-m8-completion.md)).
- **M9 (Compatibility Expansion — 58/58 capabilities):** WPT URL/encoding,
  cookies (929/930), HTTP cache (106/106), `css-text`/`css-fonts` reftests
  (1,079/1,573) and platform parity, Test262 (42,853/43,310 with reviewed
  exceptions manifest and full `$262` host), WebAssembly 3.0 core
  (61,406/61,406 spec assertions, 6.02× safe-Rust acceleration tier, GC/
  `i31ref`/`exnref` JS boundary, differential fuzzing), Canvas 2D +
  `OffscreenCanvas` + `ImageBitmap`, transferable streams and `Response.clone()`,
  Pointer/Touch/Drag&Drop/Fullscreen/Navigation APIs, IndexedDB 3.0 + WAL,
  Cache API, Dedicated/Shared/Service Workers (ADRs 0107–0109), and Rustic MV2
  extensions + Rustic Block content filtering
  ([M9 review](docs/reviews/2026-12-01-m9-completion.md),
  [independent audit](docs/reviews/2026-12-01-m9-review.md)).
- **M10 (Reference Desktop Beta):** Default privacy & anti-fingerprinting
  defenses (tracking-parameter stripping, bounce-tracking mitigation,
  `Sec-GPC: 1`, cross-site referrer trimming, deterministic Canvas 2D farbling,
  bucketed navigator surfaces, `isSecureContext` + `[SecureContext]` gating;
  [ADR 0110](docs/adr/0110-default-privacy-and-antifingerprinting.md)),
  Ed25519-authenticated updates & atomic rollback ([SECURITY.md](SECURITY.md)),
  versioned Rust embedding contract exercised by two hosts
  ([EMBEDDING.md](docs/EMBEDDING.md), [ADR 0111](docs/adr/0111-embedding-api-contract.md)),
  expanded 15-site compatibility corpus & unified conformance gate, beta
  performance/reliability budgets, versioned Brave security comparison &
  refreshed external security review packet, and bit-for-bit reproducible
  desktop bundles with CycloneDX 1.5 SBOMs ([RELEASING.md](docs/RELEASING.md),
  [M10 review](docs/reviews/2026-12-01-m10-completion.md)).
- **M11 (Web Platform Parity — 30/30 capabilities):** Performance Timeline,
  Navigation/Resource Timing and `ReportingObserver`; Origin-Private File System
  (OPFS), File System Access and Storage Buckets; WebTransport over HTTP/3,
  RFC 9218 fetch priorities and `103 Early Hints`; color management (sRGB /
  Display-P3 / Rec.2020 / PQ / HLG, ICC v2/v4, HDR tone mapping), APNG, AVIF
  and reviewed HEIF/JPEG XL policy ([ADR 0113](docs/adr/0113-image-codecs-avif-apng-heif-jxl.md));
  WebGL 1 & 2 with GLSL ES → WGSL translation and WebGPU/WGSL inside the
  sandboxed GPU process ([ADR 0114](docs/adr/0114-webgl-webgpu-gpu-process-isolation.md));
  media pipeline/demuxers/codecs, MSE, Clear Key EME with vendor-gated CDM
  decision ([ADR 0112](docs/adr/0112-eme-clearkey-and-cdm-decision.md)), Web
  Audio + `AudioWorklet` DSP, WebCodecs, trusted-prompt capture, and WebRTC
  (SDP/ICE/DTLS-SRTP/SCTP); WebAuthn/passkeys (CBOR/COSE ES256 & Ed25519),
  Payment Request, Notifications/Push/Badging, Geolocation & Sensors (60 Hz
  privacy clamp), Gamepad/Locks, Clipboard/Share, Web Speech, installable Web
  App Manifests, and default-off hardware API privacy policy
  ([ADR 0115](docs/adr/0115-hardware-device-apis-privacy.md)); plus the pinned
  BCD parity inventory (116 mapped features, 0 unmapped) and WPT cross-engine
  parity gate (98.60% across 11/11 directories;
  [M11 review](docs/reviews/2026-12-02-m11-completion.md)).
- **Mobile platforms (M14):** **Android and iOS are deferred to the last
  milestone (M14)**, not dropped — every Android and iOS target is
  compile-checked in CI and the Android isolated renderer service runs on an
  emulator there ([ADR 0067](docs/adr/0067-mobile-devices-last.md)).

See the [implementation ledger](docs/IMPLEMENTATION.md) for tested contracts.

<!-- rustic-progress:start -->

## Engine progress

[![Rustic engine progress map](docs/progress/engine.svg)](docs/progress/summary.md)

**Overall engine completion: 95.67%** (94.44% verified complete + 1.23% partial credit) — 229/246 capabilities complete and 6 in progress across 26 subsystems. Current milestone: **M12 Performance leadership**, 89.50% done.

100% requires the full capability catalog and final engine acceptance on Windows, macOS, Linux, Android and iOS. This is weighted delivery progress; see [measurement and automatic updates](docs/PROGRESS.md).

<!-- rustic-progress:end -->

<!-- rustic-debt:start -->

## Technical debt payoff

[![Rustic technical debt payoff map](docs/progress/debt.svg)](docs/progress/debt.md)

**Technical debt payoff: 0.00%** (0.00% verified paid + 0.00% partial credit) — 0/155 technical-debt items paid and 0 in progress across 8 areas. Current wave: **D1 Bad debt, host and network core**, 0.00% done.

This tracker measures paying down every open `TD-NN` row in [docs/TECH_DEBT.md](docs/TECH_DEBT.md) with regression tests.

<!-- rustic-debt:end -->

<!-- rustic-webcompat:start -->

## Real-world web compatibility

[![Rustic real-world web compatibility map](docs/progress/webcompat.svg)](docs/progress/webcompat.md)

**Real-world web compatibility: 70.36%** (70.36% verified complete + 0.00% partial credit) — 18/25 capabilities complete and 0 in progress across 8 areas. Current wave: **W4 Live video/audio (MSE), Canvas/WebGL and Zen live window**, 0.00% done.

This tracker measures making Rustic accurately render and run any live website — including hard modern apps like google.com and youtube.com — as planned in [docs/WEB_COMPAT_PLAN.md](docs/WEB_COMPAT_PLAN.md).

<!-- rustic-webcompat:end -->

## Start here

| Document | Purpose |
| --- | --- |
| [Documentation index](docs/README.md) | Reading order and current implementation inventory |
| [Security policy & incident response](SECURITY.md) | Vulnerability reporting, triage SLAs, update signing and incident response |
| [Embedding contract](docs/EMBEDDING.md) | Versioned Rust host embedding API, thread affinity, cancellation and shutdown |
| [Releasing & reproducible builds](docs/RELEASING.md) | Reproducible desktop bundles, CycloneDX 1.5 SBOMs and signed update manifests |
| [Full-engine product requirements](docs/PRODUCT.md) | Brave-level security/privacy, broad site/CSS/JS compatibility, competitive targets, GPU and Wasm |
| [Rustic extensions and uBO port](docs/EXTENSIONS.md) | Rustic-only Manifest V2 ecosystem, blocking APIs and the planned uBlock Origin port |
| [Implementation progress](docs/IMPLEMENTATION.md) | Completed tasks, tested contracts, and the next implementation work |
| [Progress graph methodology](docs/PROGRESS.md) | Whole-engine completion criteria, weights, evidence and automatic commit updates |
| [URLs and origins](docs/URL.md) | Parser scope, identity rules, limits and pinned upstream test evidence |
| [HTML](docs/HTML.md) and [tree construction](docs/HTML_TREE.md) | Tokenizer, tree builder, fragments and `dump-dom` |
| [DOM](docs/DOM.md) | Node storage, mutation, adoption and the tracing prototype |
| [CSS](docs/CSS.md) | Syntax, selectors, values, cascade, queries, invalidation and computed style |
| [Layout](docs/LAYOUT.md), [text](docs/TEXT.md) and [paint](docs/PAINT.md) | The M3 static renderer |
| [JavaScript](docs/JS.md) | The M4 engine: parser, heap, interpreter, standard library, Intl and its Test262 results |
| [Scripted documents](docs/SCRIPTING.md) | The M5 integration: script turns, bindings, events, observers, forms and what is still open |
| [Accessibility](docs/ACCESSIBILITY.md) | The accessibility tree, platform bridges (UI Automation, NSAccessibility, AT-SPI), editing and IME |
| [Technical debt](docs/TECH_DEBT.md) | Known shortcuts and the rules that keep them safe |
| [Platform and device support](docs/PLATFORMS.md) | Any device that can run a browser: portability rules and the CI target matrix |
| [Mobile support](docs/MOBILE.md) | Android/iOS architecture, compile checks and device milestones |
| [Architecture](docs/ARCHITECTURE.md) | Components, ownership, execution, IPC, embedding, and data flow |
| [Roadmap](docs/ROADMAP.md) | Dependency-ordered milestones, acceptance gates, first tasks, and risks |
| [Standards and compatibility](docs/STANDARDS.md) | Feature scope, authoritative references, and conformance reporting |
| [Security model](docs/SECURITY.md) | Trust boundaries, origin policy, isolation, and browsing gates |
| [Testing strategy](docs/TESTING.md) | Unit tests, conformance, rendering, fuzzing, and regression policy |
| [Performance plan](docs/PERFORMANCE.md) | Benchmarks, budgets, profiling, and optimization order |
| [Development and CI](docs/DEVELOPMENT.md) | Build instructions and exact automation coverage |
| [Dependencies and platforms](docs/DEPENDENCIES.md) | Meaning of “from scratch,” dependency policy, and platform rollout |
| [Architecture decisions](docs/adr/README.md) | Decisions, alternatives, and review triggers |

## Try it

Install Rust through [rustup](https://rustup.rs/), then:

```sh
git clone https://github.com/moejoe37/Rustic.git
cd Rustic
cargo run --locked -p rustic-cli -- --help
cargo run --locked -p rustic-cli -- dump-dom crates/rustic-cli/tests/fixtures/styled.html
cargo run --locked -p rustic-cli -- dump-style crates/rustic-cli/tests/fixtures/styled.html
cargo run --locked -p rustic-cli -- dump-layout crates/rustic-cli/tests/fixtures/layout.html
cargo run --locked -p rustic-cli -- render --output out.png crates/rustic-cli/tests/fixtures/m3/article.html
cargo run --locked -p rustic-js --example parse -- -e 'let f = (a, b) => a ?? b;'
cargo test --locked --workspace --all-targets
```

The toolchain file pins Rust **1.99.1**; the minimum supported Rust version is
**1.85.0** and the workspace uses the 2024 edition. `rustic` is a development
tool, not a browser: every command reads one local file, or an `http(s)` URL
whose origins are granted with `--allow-origin`/`--allow-remote`, runs the page
in a sandboxed renderer process and prints a deterministic result (`--help`
lists every option).

| Command | Output |
| --- | --- |
| `dump-dom` | The parsed DOM tree, within byte, token, node and output budgets |
| `dump-style` | Each element's computed style, including local `<link>`/`@import` sheets |
| `dump-boxes`, `dump-formatting` | The box tree before layout, with anonymous boxes |
| `dump-layout` | Used geometry, line boxes and text fragments |
| `dump-paint` | The display list in paint order |
| `render --output out.png` | A CPU-rasterized PNG; `--viewport WxH` and `--zoom` relayout |
| `reftest` | Compares a page with its `rel=match`/`rel=mismatch` references |
| `hit-test --at X,Y` | The topmost box at each point |
| `view` | The page in a native window (Wayland/X11 on Linux), scrollable, under a trusted address strip |
| `info` | A summary of what this build implements |

Text uses OpenType shaping with bidi and CSS line breaking; `--font FILE` grants
local TTF/OTF/WOFF/WOFF2 fonts, otherwise bundled test fonts keep output
reproducible (they cover only a few characters). Local PNG/JPEG/GIF/WebP images
next to the document paint. See [DEVELOPMENT.md](docs/DEVELOPMENT.md) for every
check CI runs and [TEXT.md](docs/TEXT.md) for font limits.

### Crates

| Crate | Role |
| --- | --- |
| `rustic-base` | IDs, budgets, cancellation, source spans, clocks, geometry, redacted diagnostics |
| `rustic-url` | URL parsing, origins, IDNA |
| `rustic-html` | Streaming tokenizer and full WHATWG tree construction |
| `rustic-dom` | Bounded node storage, checked mutation, UTF-16 text, tracing prototype |
| `rustic-css` | CSS syntax, selectors and typed property values |
| `rustic-style` | Selector matching, cascade, computed style and invalidation |
| `rustic-text` | Fonts, shaping (reviewed adapters), Unicode segmentation and bidi |
| `rustic-layout` | Box tree, block/inline/flex layout, fragments |
| `rustic-paint` | Display lists and paint order |
| `rustic-raster` | CPU rasterizer and PNG output |
| `rustic-codecs` | Bounded inflate, PNG, JPEG, GIF and WebP decoders |
| `rustic-js` | ECMAScript parser, garbage-collected heap, bytecode interpreter, standard library and Intl |
| `rustic-bindings` | Web IDL conversions, `Window`/`Document`/node wrappers, events, and the shared DOM/JS garbage collection |
| `rustic-encoding` | All 40 Encoding Standard decoders and encoders |
| `rustic-net` | HTTP/1.1 transport and TLS, Fetch, CORS, cookies, HTTP cache, CSP, navigation, address policy |
| `rustic-storage` | Profiles, partitioned storage keys, quotas and Web Storage |
| `rustic-ipc` | Bounded, versioned broker/renderer/network-process IPC |
| `rustic-sandbox` | OS confinement: Linux seccomp filters, Windows AppContainers, macOS Seatbelt profiles |
| `rustic-engine` | Document lifecycle, script, input, timer and rendering turns, viewport configuration |
| `rustic-shell` | Desktop window host (winit and softbuffer) |
| `rustic-android` | JNI entry points for the Android isolated renderer service (ADR 0059) |
| `rustic-cli` | The `rustic` development tool: broker, renderer and network processes |
| `rustic-fuzz` | Deterministic mutation fuzzing (31 targets) |

Future crates in the [architecture](docs/ARCHITECTURE.md) are created only when
their milestone needs them. All packages are unpublished. The third-party
crates (font adapters, TLS, content decoding, the desktop window) are reviewed
and pinned in [DEPENDENCIES.md](docs/DEPENDENCIES.md).

## Development direction

The complete product targets security/privacy at least as strong as Brave, broad
standards-complete website/CSS/JavaScript support with the functionality of the
other engines (Blink, Gecko and WebKit), and measured performance better than all
three. GPU acceleration, WebAssembly, **Rustic-only Manifest V2
extensions**, and a rebuilt/ported **uBlock Origin for Rustic** are required parts
of the plan. These are future acceptance targets, not current support or measured
superiority. See [product requirements](docs/PRODUCT.md) for exact gates and scope.

1. Establish deterministic infrastructure and parser tests.
2. Render local static documents with an original HTML/CSS/layout pipeline.
3. Build the original JavaScript interpreter and connect it to DOM/event loops.
4. Add controlled networking, browser policy, storage, and platform integration.
5. Establish process isolation and security gates before general web browsing.
6. Expand modern platform compatibility, accessibility, performance, and embedding.
7. Close the remaining feature gap with Blink, Gecko and WebKit (M11).
8. Beat all three on pinned benchmarks, memory and energy on every reference device (M12).
9. Ship the desktop engine 1.0 once every gate passes on Windows, macOS and Linux (M13).
10. Bring Android and iOS onto real devices and pass the same gates on all five platform families (M14, last).

Rustic is not based on **Mozilla, Firefox, Gecko, or SpiderMonkey**. No Chromium,
Blink, WebKit, Servo, or existing JavaScript engine is embedded as its implementation.
That rule applies to desktop and mobile hosts alike. Reviewed low-level libraries
for TLS, fonts, Unicode, image codecs,
graphics APIs, and operating system integration are allowed. See
[dependency boundaries](docs/DEPENDENCIES.md) for the precise policy.

## Contributing and license

Read [CONTRIBUTING.md](CONTRIBUTING.md) before making a change. Everyone taking
part follows the [code of conduct](CODE_OF_CONDUCT.md). Security reports
follow [SECURITY.md](SECURITY.md). The existing [GNU Affero General Public License
version 3](LICENSE) is preserved; workspace metadata uses `AGPL-3.0-only`.
