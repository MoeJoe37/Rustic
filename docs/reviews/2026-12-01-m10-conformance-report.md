# M10 Conformance & Site Compatibility Report — 2026-12-01

This report records the M10 beta conformance gate (`release.compatibility`)
produced by `python3 tools/conformance_gate.py --markdown` and the expanded
versioned representative site corpus replayed by
`python3 tools/site_corpus.py --rustic target/debug/rustic`.

## Unified Conformance Gate

All seven pinned conformance suites pass structural integrity verification and
exceed their declared M10 pass floors:

| Suite | Passing | Total | Expected Failures | Floor | Status |
| --- | ---: | ---: | ---: | ---: | --- |
| WPT Window (`wpt-web`) | 8,116 subtests | 8,231 | 115 | >= 8,000 | PASS |
| WPT CSS Text & Fonts (`wpt-text`) | 1,079 reftests | 1,573 | 494 | >= 1,000 | PASS |
| WPT URL, Encoding & IDNA (`wpt-url`) | 7,669 cases | 7,671 | 2 | >= 7,500 | PASS |
| WPT Cookies & HTTP Cache (`wpt-net`) | 32 fixtures | 32 | 0 | >= 30 | PASS |
| WebAssembly 3.0 Core (`wasm-core`) | 61,406 assertions | 61,406 | 5 | >= 60,000 | PASS |
| ECMA-262 Test262 (`test262`) | 42,853 tests | 43,431 | 578 | >= 42,000 | PASS |
| Versioned Site Corpus (`site-corpus`) | 12 sites | 15 | 0 | >= 9 | PASS |

Notes on denominators and expected failures:

- Each suite's denominator is taken verbatim from its pinned manifest in the
  repository; no suite is shrunk to raise a pass percentage.
- `wasm-core` runs 61,406 core assertions from the pinned WebAssembly 3.0 spec
  fixture; the 5 skipped files are recorded in
  `crates/rustic-wasm/tests/fixtures/spec_manifest.json`.
- `wpt-web`, `wpt-text`, `wpt-url`, and `test262` expected failures are tracked
  in their respective pinned expectation manifests and audited by
  `tools/conformance_gate.py --check`.

## Expanded Representative Site Corpus (`sites-v1`)

For M10, `tests/corpus/manifest.json` was expanded from 12 to 15 representative
pages (12 headless pages replayed with `rustic dump-dom --run-scripts` and
`rustic dump-layout --run-scripts`, plus 3 desktop window pages verified by
`crates/rustic-cli/tests/view.rs`).

Three new representative site-category pages were added and recorded in
`tests/corpus/expectations.json`:

1. `article_reader.html` (`static`, `headless`) — editorial reader with sticky
   masthead, flexbox main/aside columns, blockquote typography, aligned data
   table, and five semantic ARIA landmarks (`banner`, `navigation`, `main`,
   `complementary`, `contentinfo`).
2. `ecommerce_form.html` (`dynamic`, `headless`) — storefront checkout with
   Custom Elements (`<price-badge>`), dynamic category filtering, HTML
   constraint validation (`required`, `type="email"`, `min`/`max`, `pattern`,
   `checkValidity()`), `<dialog>` (`showModal()`/`close()`/`returnValue`), and
   the Popover API (`showPopover()`/`hidePopover()`).
3. `spa_dashboard.html` (`dynamic`, `headless`) — telemetry dashboard with CSS
   Grid 3-column layout, Canvas 2D drawing and `getImageData` pixel readback,
   Navigation API (`navigation.entries()`), and a `ReadableStream.pipeTo(WritableStream)`
   pipeline.

Headless replay result (`python3 tools/site_corpus.py --rustic target/debug/rustic`):

- 15 pages: 12 headless, 3 in the desktop window test.
- Headless outcomes: 12 pass, 0 fail, 0 error, 0 timeout.
- Triage: 0 regression, 0 changed, 0 new, 0 improvement, 12 unchanged.

| Page | Kind | Pattern | Outcome | Triage |
| --- | --- | --- | --- | --- |
| `app` | dynamic | single-page app: tabs switched by click handlers | pass | unchanged |
| `article` | static | news article: centred column, figure image, wrapping lead | pass | unchanged |
| `article_reader` | static | editorial reader: sticky masthead, flexbox sidebar, blockquote typography, data table and ARIA landmarks | pass | unchanged |
| `blog` | static | blog index: floated sidebar and thumbnails beside posts | pass | unchanged |
| `docs` | dynamic | documentation: sticky header and footer, scroll handlers | window test | - |
| `ecommerce_form` | dynamic | storefront checkout: custom elements, dynamic filtering, constraint validation, modal dialog and popover | pass | unchanged |
| `editor` | dynamic | rich-text editor: contenteditable, execCommand, undo | pass | unchanged |
| `gallery` | static | image gallery: PNG, JPEG, GIF and WebP tiles in a wrapping flex grid | pass | unchanged |
| `keys` | dynamic | keyboard-driven page: key handlers | window test | - |
| `landing` | static | marketing landing page: flex navigation and centred hero | pass | unchanged |
| `motion` | dynamic | animated page: requestAnimationFrame motion | window test | - |
| `print` | dynamic | printable document: print media rules, page breaks, print events | pass | unchanged |
| `spa_dashboard` | dynamic | telemetry dashboard: CSS Grid, Canvas 2D readback, Navigation API and Streams pipeline | pass | unchanged |
| `table` | dynamic | data table: rows rendered from JSON and sorted by script | pass | unchanged |
| `world` | static | international text: Hebrew and Arabic right-to-left, UTF-8 | pass | unchanged |

## Verification Commands

```sh
python3 tools/site_corpus.py --rustic target/debug/rustic
python3 tools/conformance_gate.py --check
python3 -m unittest discover -s tools/tests -p 'test_site_corpus.py'
```
