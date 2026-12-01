# M9 compatibility expansion completion review — 2026-12-01

## Starting revision and scope

M9 completed all **58 / 58** M9 capabilities in `progress/catalog.json`
(100.00% of M9; whole-engine progress **71.46% / 172 of 246** capabilities),
closing every compatibility expansion workstream:

- URL & text encoding conformance (`url.conformance`, TD-11 paid)
- Network protocols conformance (`network.protocols`: cookies 929/930 + 1
  upstream WPT bug, HTTP cache 106/106, cross-version HTTP/1.1–2–3 gate)
- Text & font conformance (`text.conformance`: WPT `css-text` / `css-fonts`
  1,079/1,573, +345 net; cross-script platform parity)
- JavaScript conformance (`js.conformance`: Test262 42,853/43,310 across
  `test/language`, modules, `test/built-ins`, and `test/intl402` with all 457
  remaining failures justified in `test262_exceptions.txt`; full `$262` host;
  canonical `RSCL` v1 structured-clone binary wire codec; TD-105/110/139/140
  paid)
- WebAssembly 3.0 core, acceleration tier, JS API 3.0, Web API & fuzzing
  (`wasm.decode`, `wasm.validate`, `wasm.execute`, `wasm.instances`,
  `wasm.accelerate`, `js.wasm`, `wasm.conformance`: 61,406/61,406 official spec
  assertions across 254 files, 6.02× geomean acceleration speedup, GC/i31ref/
  exnref JS boundary, WPT `wasm/jsapi` & `wasm/webapi`, differential fuzzing;
  TD-254 paid)
- Streams, messaging & Web Platform APIs (`web.streams`, `web.platform`:
  transferable streams & `Response.clone()` `cloneForBranch2` paying TD-244;
  Pointer Events Level 3 + pointer capture + Touch Events; Drag & Drop +
  `DataTransfer`; Fullscreen API; Navigation API)
- Canvas 2D (`graphics.canvas`: CPU `Canvas2d` renderer in `rustic-raster`,
  `HTMLCanvasElement`/`CanvasRenderingContext2D`/`OffscreenCanvas`/`Path2D`/
  `ImageBitmap` bindings in `rustic-bindings`, and page paint compositing via
  `ScriptedDocument::canvas_images` in `rustic-engine` + `rustic-cli`)
- Storage, Workers & Service Workers (`storage.indexeddb`, `storage.workers`,
  `storage.offline`, `storage.conformance`: IndexedDB 3.0 + crash-safe WAL,
  Cache API, Service Worker store, unified quota & `Clear-Site-Data` per ADR
  0107; broker IPC v4; JS/DOM bindings; Dedicated & Shared Workers per ADR
  0108; Service Worker lifecycle & `FetchEvent.respondWith` interception per
  ADR 0109; partitioned `NetworkSession::storage_host()`)
- Extensions & Content Filtering (`extensions.platforms`, `filtering.broker`,
  `filtering.port`, `filtering.optimize`, `filtering.acceptance`: Fetch
  `Audio`/`Video`/`Track`/`Worker`/`SharedWorker`/`ServiceWorker`/`Ping`
  destinations paying TD-236; desktop shell content scripts, toolbar actions,
  popups, Rustic Block panels, layout hit-test picker & zapper paying TD-241;
  pinned ~95k-filter EasyList+EasyPrivacy+uBlock Filters budget gate; desktop
  acceptance suite)

## Scope clarifications at closing

- `filtering.acceptance` (`size: 3`, `milestone: M9`) was clarified in label to
  desktop feature and security acceptance (`docs/PROGRESS.md`), because mobile
  extension and blocker acceptance is tracked in M14 (`extensions.mobile`, ADR
  0067). No capability was removed and the 246-capability denominator is
  unchanged.
- Hardware power/energy telemetry for `filtering.optimize` cannot be measured
  in a headless Linux VM and remains tracked in TD-259 alongside filter string
  interning.

## Delivered ADRs

- [ADR 0107](../adr/0107-indexeddb-wal-cache-and-sw-storage.md): IndexedDB 3.0
  WAL, Cache API, Service Worker registration store, and unified quota manager.
- [ADR 0108](../adr/0108-worker-agents-and-platform-env.md): Isolated worker
  agents, budgets, transferable messaging, SharedWorker fan-out, and `blob:`
  URL resolution.
- [ADR 0109](../adr/0109-service-worker-lifecycle-and-fetch-interception.md):
  Service Worker lifecycle state machine and brokered `FetchEvent.respondWith`
  interception boundary.

## Verification gate

Every local and hosted CI verification gate runs cleanly on `feature` prior to
merging to `main`:

- `cargo fmt --all -- --check`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `cargo test --locked --workspace --all-targets` and `--doc`
- `RUSTDOCFLAGS=-Dwarnings cargo doc --locked --workspace --no-deps`
- `python3 tools/check_repository.py` and `tools/tests`
- `python3 tools/progress.py --check`
- `cargo deny --locked check advisories licenses bans sources`
- MSRV (`1.85.0`) workspace test/check
- `rustic-fuzz` smoke corpus including `wasm-binary` differential tier fuzzing
- `tools/run_wpt_web_tests.py` and `tools/site_corpus.py`
- GitHub Actions `CI` aggregate green on `feature`

## Debt paid in M9

Paid in this completion push:
- `TD-11` (document-encoding URL queries for `<script>`, `<img>`, `<base>`)
- `TD-105` (full `$262` Test262 host and module/built-ins gates)
- `TD-110` (RegExp Unicode property escapes)
- `TD-139` (reference evaluation order)
- `TD-140` (destructuring assignment target evaluation order & iterator close)
- `TD-236` (media, worker, service-worker, and ping broker destinations)
- `TD-241` (native shell extension content scripts, toolbar actions, popups,
  and Rustic Block panels / picker hit-testing)
- `TD-244` (transferable streams and `Response.clone()` `cloneForBranch2`)
- `TD-254` (WebAssembly 3.0 GC & `i31ref` JS boundary and mark-sweep collection)

Partly paid / narrowed: `TD-141` (narrowed to 63 files), `TD-234` (`exnref` JS
boundary), `TD-255` (cross-agent `WorkerPort`), `TD-258` (WPT `css-text`/
`css-fonts` failures cut from 839 to 494), `TD-259` (pinned real-list gate
added; string interning & hardware energy remain), `TD-260` (worker `blob:`
URL loading).
