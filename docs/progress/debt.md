# Technical debt payoff snapshot

**Overall completion: 0.00%** = 0.00% verified complete + 0.00% partial credit. 0/155 capabilities complete, 0 in progress.

Catalog: `debt-v1`.

100% means every open technical-debt row in [TECH_DEBT.md](../TECH_DEBT.md) is paid and verified by regression tests. Weights and sizes are scope allocations, not time estimates.

## Waves

| Wave | Capabilities complete | Progress | Verified | Share of debt tracker |
| --- | --- | --- | --- | --- |
| D1 Bad debt, host and network core | 0/25 | 0.00% | 0.00% | 21.57% |
| D2 Standards, JS, layout and Web APIs | 0/84 | 0.00% | 0.00% | 48.39% |
| D3 Performance, GPU, filtering and extensions | 0/43 | 0.00% | 0.00% | 27.90% |
| D4 Hosted CI and device-external debt | 0/3 | 0.00% | 0.00% | 2.12% |

## Areas

| Area | Completed | In progress | Progress | Verified | Weight | Points |
| --- | --- | --- | --- | --- | --- | --- |
| JavaScript and WebAssembly | 0/37 | 0 | 0.00% | 0.00% | 20% | 0.00 |
| Layout, text and editing | 0/26 | 0 | 0.00% | 0.00% | 14% | 0.00 |
| Paint, SVG, codecs and GPU | 0/20 | 0 | 0.00% | 0.00% | 12% | 0.00 |
| HTML, DOM, CSS and style | 0/18 | 0 | 0.00% | 0.00% | 12% | 0.00 |
| Web APIs and storage | 0/16 | 0 | 0.00% | 0.00% | 10% | 0.00 |
| Network and loading | 0/10 | 0 | 0.00% | 0.00% | 10% | 0.00 |
| Desktop host, shell and a11y | 0/13 | 0 | 0.00% | 0.00% | 10% | 0.00 |
| Security, isolation, filtering and extensions | 0/15 | 0 | 0.00% | 0.00% | 12% | 0.00 |

## Capability evidence

Each line shows status, scope size (1, 2, 3, 5 or 8 points within its area), wave and share of the debt tracker.

### JavaScript and WebAssembly

- **planned** `js.td_89` — TD-89: Decorators, explicit resource management and import phases are unsupported syntax · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_99` — TD-99: Annex B function-in-block semantics are missing (mapped arguments objects paid) · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_106` — TD-106: Function.prototype.toString prints every function in the native form (eval paid) · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_107` — TD-107: CLDR collation still needs full tailorings, implicit weights and conformance evidence · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_108` — TD-108: Date local time is one fixed offset: no time zone database, no daylight saving time · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_112` — TD-112: BigInt results are capped at 2²⁰ bits and multiplication and division are schoolbook (quadratic) · size 2 · D3 · 0.52% of debt tracker
- **planned** `js.td_113` — TD-113: for-in over a proxy collects every key before the loop runs, so traps fire earlier than the specification's lazy enum... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_114` — TD-114: caller and arguments of a sloppy function read as null through %ThrowTypeError% instead of throwing · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_115` — TD-115: A SharedArrayBuffer is shared within one agent only (no cross-agent byte store until workers); typed array elements a... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_117` — TD-117: Intl list formatting uses fixed templates and best fit uses likely-subtag fallback · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_118` — TD-118: A realm is never freed while its agent lives, and its intrinsics are created eagerly (about 119 KB each) · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_120` — TD-120: Intl embeds 8 MB of all-locale data packs, keeps a second copy of the plural rules and approximates ICU's range and c... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_121` — TD-121: Intl.Segmenter uses the untailored UAX #29 rules: no dictionary words for Chinese, Japanese or Thai, no sentence supp... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_122` — TD-122: DateTimeFormat uses a limited calendar set, Gregorian pattern selection and GMT fallbacks for zone names · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_124` — TD-124: DOMException has the base interface, with native stacks, derived quota exceptions and structured cloning deferred · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_137` — TD-137: Web-legacy library surface is missing: Annex B escape/unescape and String HTML methods, __defineGetter__ and its sibl... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_138` — TD-138: Some statement completion values are wrong, and parameter defaults and for-in/for-of heads miss their TDZ errors · size 3 · D1 · 0.78% of debt tracker
- **planned** `js.td_141` — TD-141: Class, function and direct-eval edge semantics: derived-constructor return override in catch/finally, inferred names... · size 3 · D1 · 0.78% of debt tracker
- **planned** `js.td_143` — TD-143: Recent-edition and stage 3 library features are missing (iterator chunking, zip, includes and join, immutable ArrayBu... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_144` — TD-144: Proper tail calls are not implemented, as in V8 and SpiderMonkey · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_145` — TD-145: The Test262 execution gates run only by hand on an x86-64 host: no hosted CI job and no 32-bit, ARM64 or big-endian run · size 2 · D4 · 0.52% of debt tracker · **external dependency:** Requires hosted CI runners or real mobile devices
- **planned** `js.td_187` — TD-187: Code from eval, new Function, class field initializers, generated constructor bodies and module scripts carries no de... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_223` — TD-223: Shared memories and atomics stay in the allocating agent: waits never wake, a matching wait times out at once or trap... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_234` — TD-234: exnref stays in the invocation that caught it (no table, global or host crossing), legacy try/catch/delegate are unsu... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_270` — TD-270: The write barrier is cell-granular: a store logs the whole cell and the collector rescans all of it, so one store int... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_271` — TD-271: Agents with an execution host (browser pages) keep the full stop-the-world joint DOM/JS collector; generational and i... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_272` — TD-272: Marking runs on the mutator thread (in slices); only the release of dead cells' storage is concurrent · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_273` — TD-273: No minor collections while a major cycle marks or sweeps: nursery garbage made during a cycle waits for the next cycle · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_275` — TD-275: The atomic finish of a major cycle rescans the roots and traced host state and runs the ephemeron fixpoint in one pau... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_276` — TD-276: The baseline and optimizing JIT tiers run only when RUSTIC_JIT or Agent::set_jit turns them on; every other agent int... · size 2 · D3 · 0.52% of debt tracker
- **planned** `js.td_280` — TD-280: Renderer sandboxes do not restrict executable memory (seccomp allows PROT_EXEC, no Windows ACG) and macOS release sig... · size 2 · D3 · 0.52% of debt tracker
- **planned** `js.td_264` — TD-264: Interpreter fast paths are narrow: quickening specializes only Number + - *, integer-literal + - &, relational jumps... · size 2 · D3 · 0.52% of debt tracker
- **planned** `js.td_265` — TD-265: The script code cache covers classic scripts run through Agent::evaluate_source only: modules, workers, event-handler... · size 2 · D3 · 0.52% of debt tracker
- **planned** `js.td_266` — TD-266: The code cache lives in memory per rustic_engine::Engine and is partitioned by document origin only: the CLI's render... · size 2 · D3 · 0.52% of debt tracker
- **planned** `js.td_292` — TD-292: Hidden pages throttle timers and animation frames only: dedicated workers, WebSocket and media work keep running at f... · size 2 · D2 · 0.52% of debt tracker
- **planned** `js.td_296` — TD-296: The optimizing JIT tier does not inline: every call leaves optimized code for the interpreter, and callee feedback is... · size 2 · D3 · 0.52% of debt tracker
- **planned** `js.td_297` — TD-297: Optimized code speculates only on Number and Boolean operands and writes every result through to the frame copy: prop... · size 2 · D3 · 0.52% of debt tracker

### Layout, text and editing

- **planned** `layout.td_39` — TD-39: Normal flow normalization before other formatting contexts and line layout · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_45` — TD-45: Spec-permitted approximations in floats, static positions and scroll geometry · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_49` — TD-49: Flex and replaced sizing approximations pending text baselines and layout WPT · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_70` — TD-70: Atomic inlines and block-in-inline splitting: baseline, relative-offset and paint-order approximations · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_71` — TD-71: Sticky positioning: no overflow adjustment, no nested sticky composition, inline sticky boxes stay static · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_72` — TD-72: css-flexbox WPT comparison: 42 of 91 static pages fail (images, orthogonal sizing, 5 undiagnosed) · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_86` — TD-86: Cross-source optional ligatures, selected-break reshaping and advanced carets · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_87` — TD-87: English-only auto resources, SA segmentation and Level 4 phrases · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_147` — TD-147: The default depth limit (256 edges) flattens deep pages earlier than Chromium's cap (514) · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_180` — TD-180: Script scrolling covers positions, the scroll methods and scroll events only: no scrollWidth/scrollHeight/clientWidth... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_192` — TD-192: Pages with form controls cannot be laid out yet (form controls are special elements the block reference does not supp... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_194` — TD-194: Text controls move the caret by code point (no grapheme or word movement, no Ctrl+Arrow), have no undo/redo or clipbo... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_251` — TD-251: Variable fonts vary glyphs and advances only: font-wide metrics (MVAR: ascent, x-height, underline) and vertical VVAR... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_252` — TD-252: Color glyphs: COLR Porter-Duff composites other than source-over paint as source-over, gradients paint as one-color b... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_258` — TD-258: 494 of the 1,573 pinned css-text/css-fonts WPT reftests still fail (down from 839; 1,079 pass): vertical writing-mode... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_209` — TD-209: Grid subset: no masonry, horizontal-tb only (inline-axis baseline alignment falls back to start), no baseline sharing... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_210` — TD-210: css-grid WPT comparison: 65 of 168 static pages fail, every one reviewed (masonry, baselines across writing modes and... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_211` — TD-211: Table subset: collapsed borders place cells by whole rather than half borders; column boxes get no geometry and table... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_212` — TD-212: Vertical writing modes lay out by transposition; no opposite-direction parallel children, cross-mode baselines, compr... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_213` — TD-213: Web fonts load before the first layout (no font-display periods or relayout on arrival); local() matches family names... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_225` — TD-225: Containment without remembered sizes (contain-intrinsic-* auto <length> is the length, a bare auto parses as none), o... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_226` — TD-226: Incremental relayout handles one changed range per update and only boundaries whose ancestors are all block container... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_230` — TD-230: Editing hosts decide blocks from element names, not computed display; without line geometry the caret moves by paragr... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_231` — TD-231: Undo restores a host from a flat snapshot, so node identity inside the host does not survive undo; the history keeps... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_232` — TD-232: execCommand formatting reads and writes elements only (styleWithCSS and computed font weights are ignored), a collaps... · size 2 · D2 · 0.53% of debt tracker
- **planned** `layout.td_249` — TD-249: Pagination breaks only between lines and leaf blocks: no break-before/after: avoid, no left/right blank pages, no @pa... · size 2 · D2 · 0.53% of debt tracker

### Paint, SVG, codecs and GPU

- **planned** `paint.td_41` — TD-41: First paint slice: gamut clipping, stored-only PNG, conflated corner joins · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_46` — TD-46: Opacity groups allocate a full surface each instead of their bounds · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_51` — TD-51: PNG ignores color management; inflate decodes Huffman codes bit by bit · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_54` — TD-54: First outline painting: solid/double only, auto as solid, per-fragment inline outlines · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_55` — TD-55: First border-radius: single-axis overflow ignores radii, per-fragment inline curves, unsnapped side joins · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_56` — TD-56: First clip-path: no url()/SVG, no evenodd, no xywh()/rect()/path()/shape(), full-surface layers · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_57` — TD-57: First transforms: preserve-3d flattened, layout unaware of transformed containing blocks, approximate projected curves · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_58` — TD-58: First shadows, blending and filters: sRGB filters, full-surface groups, no ink overflow, approximate blur under trans... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_59` — TD-59: CPU tile culling skips irrelevant commands. Filter-margin changes still repaint everything, damage uses a common-pref... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_80` — TD-80: JPEG: no arithmetic coding, lossless, hierarchical, 12-bit or DNL; color management ignored · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_81` — TD-81: WebP and PNG ignore ICC/EXIF metadata; only JPEG applies EXIF orientation · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_82` — TD-82: Animated GIF/WebP decode every frame but paint only the first · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_84` — TD-84: Decoder speed: bit-serial VP8L/JPEG slow paths, per-pixel loops; simple VP8 filter and multi-partition frames lack re... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_162` — TD-162: gzip and deflate response bodies are buffered whole (up to max_body_bytes) and inflated at the end of the body; only... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_177` — TD-177: Frames are composited by linear coverage (ADR 0062): exact under clips, opacity and overlays, approximate under non-n... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_181` — TD-181: Scenes layer the viewport, fixed/viewport-sticky boxes and top-level scroll containers only: nested containers, conta... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_184` — TD-184: The GPU process receives the page and frame pixels over its pipe and returns the composited page for every composited... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_185` — TD-185: rustic view presents frames composited in the broker; the GPU process does not own the window surface yet · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_291` — TD-291: No explicit GPU power states: hidden and idle pages simply ask for no frames, and the host never selects a low-power... · size 2 · D3 · 0.60% of debt tracker
- **planned** `paint.td_220` — TD-220: Inline and image SVG without patterns (their fallback paints), filters, luminance masks (a mask clips to its shapes),... · size 2 · D3 · 0.60% of debt tracker

### HTML, DOM, CSS and style

- **planned** `dom.td_13` — TD-13: Five spec state-machine functions exceed 100 lines · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_25` — TD-25: Layers declared in a non-matching @media still take a place in the layer order · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_27` — TD-27: white-space is a longhand instead of a shorthand for the CSS Text 4 longhands · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_36` — TD-36: Filtered :nth-child(... of S) mutations use full restyles · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_48` — TD-48: Children of a display:contents child of a flex container are not blockified · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_119` — TD-119: Scoped styles use the full-restyle path after a DOM mutation · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_127` — TD-127: Element and attribute names use scalar UTF-8 storage · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_131` — TD-131: Initial click and keyboard delivery leaves extended input events, signal-driven removal, shadow retargeting and HTML... · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_132` — TD-132: Headless timers bind at the turn boundary and frame callbacks use host time and exception counts · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_133` — TD-133: Adoption of subtrees containing retained parser or script nodes and dynamic document markup have explicit exceptions · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_135` — TD-135: Static local JavaScript modules share a map. Dynamic imports, import maps and data module types are pending. · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_154` — TD-154: Focus and validity are not style states, control values are not painted, and select, labels, selection, caret, patter... · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_282` — TD-282: The parallel style pre-pass runs only for whole-document walks without shadow roots or @container rules; restyles, sh... · size 2 · D3 · 0.66% of debt tracker
- **planned** `dom.td_214` — TD-214: element.style keeps declarations as written in the style attribute: shorthands are not expanded into longhands, value... · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_221` — TD-221: Multi-column without column-span, column rules, nested multi-column containers or fragmented box decorations; ruby as... · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_219` — TD-219: Form controls and lists by approximation: text fields and checkable inputs paint their live value and checkedness (si... · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_215` — TD-215: Partly paid 2026-11-29 (Selection added): ranges without getElementsByName or Range geometry; live-range nodes stay r... · size 2 · D2 · 0.66% of debt tracker
- **planned** `dom.td_233` — TD-233: XML documents serialize and parse as HTML, DOMParser has no XML parser (XML types return a parsererror document), set... · size 2 · D2 · 0.66% of debt tracker

### Web APIs and storage

- **planned** `web.td_126` — TD-126: The page host exposes a subset of HTML and DOM interfaces · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_129` — TD-129: Descendant and named collection reads scan live nodes and attributes · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_130` — TD-130: Window is scoped to one top-level document, with named properties, navigation and origin checks deferred · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_149` — TD-149: getComputedStyle throws a TypeError for any colon-prefixed pseudo-element argument instead of returning pseudo-elemen... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_151` — TD-151: Records for parser and host edits find interested observers when the journal is drained at the next binding call or c... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_152` — TD-152: Error reports carry no script URL or line and column, location is absent, and the console does not interpret format s... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_155` — TD-155: ResizeObserver keeps observers and targets alive while observing, uses one device pixel per CSS pixel and horizontal... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_167` — TD-167: Web Storage changes fire no storage event in other documents with the same storage key · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_168` — TD-168: The HTTP cache is in memory only: persistent profiles do not keep it, and there is no Cache-Control: immutable, stale... · size 2 · D3 · 0.62% of debt tracker
- **planned** `web.td_173` — TD-173: The browser strip (tabs, address, find, permission prompt, download notice; ADR 0074) and the permission and clipboar... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_178` — TD-178: Only render in a split run loads frames; --single-process, reftest, dump commands and hit-test show frames white or e... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_242` — TD-242: AbortSignal.any() keeps every dependent signal alive from its sources until they abort, so a long-lived source signal... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_243` — TD-243: Request bodies cannot be a ReadableStream (no duplex: "half" streaming upload), and a network Response.body buffers t... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_255` — TD-255: Messaging reaches only this page: a port object waiting for its transferred peer can be collected, BroadcastChannel s... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_257` — TD-257: Events fired from native tasks run every listener before the microtask checkpoint; HTML checks microtasks after each... · size 2 · D2 · 0.62% of debt tracker
- **planned** `web.td_260` — TD-260: Blob URLs resolve at fetch time in fetch() only: a Request does not bind its entry, the document loader, subresources... · size 2 · D2 · 0.62% of debt tracker

### Network and loading

- **planned** `network.td_163` — TD-163: CSP violation reports are returned to the caller (the console) but never sent: no report-uri or report-to delivery, n... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_189` — TD-189: network.requests lists only requests of network documents (--allow-origin); local-file loads and frames' requests are... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_198` — TD-198: Frame and popup documents are read whole in the broker before their renderer parses them; only top-level documents st... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_235` — TD-235: WebSockets offer no permessage-deflate extension, never run over HTTP/2 (RFC 8441) or proxies · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_246` — TD-246: Interceptors see the initiator's origin, not the requesting document's URL, tab, frame or profile: the blocker uses o... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_253` — TD-253: A WebSocket stays rooted until its close event whatever its listeners, MessageEvent accepts only the Window as source... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_261` — TD-261: HTTP/3 is tried before TCP instead of raced against it, so the first request to a blackholed Alt-Svc alternative wait... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_288` — TD-288: The preload scanner skips what it cannot reproduce exactly (elements with their own referrerpolicy, as=font preloads... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_289` — TD-289: Speculation rules: only inline list prefetch (prerender rules degrade to prefetch; no document rules, external rule s... · size 2 · D1 · 1.00% of debt tracker
- **planned** `network.td_224` — TD-224: HTTP/2: the HPACK encoder never indexes (larger request headers), no priority signals, simultaneous first requests to... · size 2 · D1 · 1.00% of debt tracker

### Desktop host, shell and a11y

- **planned** `host.td_188` — TD-188: Inline script lines are mapped to document lines by finding the script text in the document bytes, which works only f... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_190` — TD-190: Automation protocol 1 has no CSS matched-rule or cascade inspection, no key or pointer-move input (only clicks), no D... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_193` — TD-193: The whole tree is rebuilt, encoded and sent for every request and, while an assistive technology listens, for every r... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_195` — TD-195: Find in page searches within one text fragment (a phrase across lines or elements is not found) and estimates a match... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_199` — TD-199: The AT-SPI graph of AccessKit 0.25 carries quick-xml 0.38 (RUSTSEC-2026-0194/0195, reached only by atspi-common's own... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_290` — TD-290: A discarded tab keeps only its history entry and scroll position: DOM, form and script state are lost, and document.w... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_293` — TD-293: Memory pressure empties only the renderer's style sharing cache (and collects garbage when critical): decoded images... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_295` — TD-295: Windows reports no memory pressure (no safe wrapper for CreateMemoryResourceNotification), and macOS is polled throug... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_298` — TD-298: The strip fits text by an average character width rather than measured glyph runs, its theme, direction and UI scale... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_299` — TD-299: Policy is read from one file per platform (no Windows registry, no macOS configuration profiles), and of the 33 setti... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_300` — TD-300: History titles are the tab's host or file name (renderers do not report document titles to the strip), the whole hist... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_303` — TD-303: Page tools read the source again (a network page is fetched a second time, while the window waits), reader mode shows... · size 2 · D1 · 0.76% of debt tracker
- **planned** `host.td_304` — TD-304: Shields changes last for the run (dynamic rules are not saved), extension popups are not drawn and the extensions pag... · size 2 · D1 · 0.76% of debt tracker

### Security, isolation, filtering and extensions

- **planned** `security.td_04` — TD-04: Invariant expect/indexing in library code · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_07` — TD-07: Progress bot commits to main, so feature drifts · size 2 · D4 · 0.80% of debt tracker · **external dependency:** Requires hosted CI runners or real mobile devices
- **planned** `security.td_12` — TD-12: Hosted desktop tests run on x64 and ARM64. Android has compile checks and an isolation emulator job. iOS is compile-c... · size 2 · D4 · 0.80% of debt tracker · **external dependency:** Requires hosted CI runners or real mobile devices
- **planned** `security.td_170` — TD-170: Broker/renderer IPC copies every body through a pipe: no shared memory, one outstanding request per renderer · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_175` — TD-175: The Linux sandbox binds all of /usr read-only and needs bubblewrap on PATH · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_237` — TD-237: Rustic Block refuses filters with the upstream options cname, ipaddress=, permissions=, replace=, urlskip= and uritra... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_238` — TD-238: Procedural :xpath() and :shadow() are not ported, and hiding is visible to pages: the isolated world inserts a <style... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_240` — TD-240: Thirteen scriptlets and seven redirect resources are packaged; the rest of upstream's scriptlets (abort-current-scrip... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_245` — TD-245: ##^ HTML filters run in the isolated world when the document is handed to the blocker, not on the response stream, so... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_247` — TD-247: Isolated worlds have no timers, content-script CSS is a DOM <style>, and page MutationObservers are not told of world... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_248` — TD-248: rustic.responseFilter (StreamFilter) transforms whole bodies through filter_body; the fetcher does not stream bodies... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_250` — TD-250: Scriptlets run as one host script when the blocker receives the scripted document, after the parse, not before parser... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_294` — TD-294: The multi-tab resident set of rustic view (renderers, layout, images, fonts, scripts) is not measured on reference de... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_256` — TD-256: The webNavigation, contextMenus, notifications, dns and privacy permissions are granted but their rustic.* namespaces... · size 2 · D3 · 0.80% of debt tracker
- **planned** `security.td_259` — TD-259: A 100,000-filter list costs about 140 MiB of resident memory (each filter keeps its parsed form, raw text and compile... · size 2 · D3 · 0.80% of debt tracker
