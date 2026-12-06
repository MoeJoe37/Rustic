# Engine progress reporting

The README's progress map is inspired visually by
[AnyPS5's progress map](https://github.com/boykopovar/AnyPS5). Rustic's generator
and measurement model are original. The figure is a native SVG stored in the
repository, so private repositories do not need public Pages hosting or an
external badge service to display it.

## What the number means

[progress/catalog.json](../progress/catalog.json) defines `engine-v4`: 25 weighted
subsystems and 226 concrete capabilities covering the whole engine plan, up to
feature parity with Blink, Gecko and WebKit and measured performance leadership
over all three. Subsystem
weights sum to 100. Inside a subsystem each capability has a **size** of 1, 2, 3,
5 or 8 points describing its relative scope, so finishing the CSS property
catalog (8) moves the bar more than finishing the CSS tokenizer (3). Each
capability also names the [roadmap](ROADMAP.md) **milestone** (M1–M14) that
delivers it.

A capability earns **credit** of 1 when complete, a verified step fraction when
in progress (see below), and 0 otherwise. Then:

- subsystem progress = Σ(size × credit) / Σ size;
- overall progress = Σ(subsystem weight × subsystem progress);
- a capability's engine share = subsystem weight × size / Σ size, and a
  milestone's progress is the share-weighted credit of its capabilities.

Every report states the overall figure as **verified complete + partial
credit**, so in-progress work can never hide inside the headline number. Use the
[generated tables and evidence](progress/summary.md) to inspect every capability,
including unfinished libraries which have no crate yet.

**100% means all catalog capabilities and final full-engine acceptance are
complete**, including JavaScript/GC, rendering/layout, standards and site gates,
network/storage/security, accessibility, performance/reliability, embedding,
GPU/Wasm, Rustic MV2 extensions, the uBlock Origin port, media/graphics/device
APIs, the parity inventory and WPT parity gate, the performance-leadership gate
against Blink, Gecko and WebKit, comparative security evidence, signed artifacts and runtime acceptance on Windows, macOS, Linux, Android and
iOS/iPadOS (the Android and iOS device work is the last milestone, M14). It cannot be reached by completing just the currently existing crates
or the first milestone. The final acceptance gate remains open until the actual
engine and required platform evidence are ready.

This is a weighted delivery model, not a measured percentage of all web standards,
code lines, elapsed effort, or time remaining. Weights and sizes are engineering
scope allocations documented in the catalog. The living web evolves; a scope change
requires a reviewed catalog version update and an explanation of denominator/
weight changes. Do not remove unfinished work, shrink sizes or rename partial
implementations to raise the number.

## Reading the chart

- **Header:** the overall percentage and one stacked bar: green is verified
  complete, blue is partial credit, gray is remaining.
- **Scope map:** one block per subsystem, its width equal to the subsystem's
  engine weight and its fill equal to that subsystem's progress. The total filled
  area is exactly the overall percentage, so a large unfinished area such as
  JavaScript is visible at a glance.
- **Roadmap milestones:** progress per milestone and the share of the engine
  scheduled in it. The README names the earliest unfinished milestone.
- **Subsystems:** weight, progress bar, percentage, a cell per capability whose
  width is its size, and engine points (weight × progress; all points add up to
  the overall percentage). An outlined cell is in progress; its blue fill is its
  verified step fraction.

## polish-v1 finishing and polish (2026-12-05)

`engine-v6` measures the engine plan and stands at 95.67%: what is left
there are external reviews, reference hardware and mobile devices. That
number does not say whether Rustic can be used as a browser today, and it
cannot yet: pages with a background image failed outright, system fonts
draw missing-glyph boxes on some Linux machines, the window reaches the
web only with `--allow-remote`, and everyday features such as a password
manager or a PDF viewer are absent. The maintainer asked for a second
tracker for that finishing and polishing work, so the README now shows two
maps.

[progress/polish.json](../progress/polish.json) defines `polish-v1`. It uses
the same rules as the engine catalog (sizes 1, 2, 3, 5 or 8, credit only
from source and test evidence, verified steps for partial credit, weights
summing to 100), with its own areas, three phases and its own acceptance
gates, so neither number can raise the other:

| Area | Weight | Covers |
| --- | --- | --- |
| Real-site rendering | 22 | Background images, gradients, fonts, decorations, effects, images, legacy/old-web compatibility, modern SPA compatibility, and the universal website compatibility gate (`render.any_website`) |
| Getting online | 10 | Network out of the box, search, error pages, sign-in flows, HTTP auth, proxies, and standardized post-quantum TLS 1.3 (`web.pq_tls`, FIPS 203 ML-KEM / `X25519MLKEM768`) |
| Resilience | 8 | Graceful degradation, renderer recovery, honest error reporting |
| Browser features | 22 | Tabs, history, bookmarks, settings, permissions, page tools, Shields, downloads, passwords, autofill, PDF, developer tools, context menus, file dialogs, spell checking, media, windows, notifications, profiles |
| Accessible browser | 6 | The strip, the browser pages and screen-reader runs |
| Interface polish | 10 | App icon, OS theme, translations, scrolling, tab handling, first run |
| Speed and memory | 10 | Strip redraw, page load, scrolling and memory budgets |
| Install and update | 6 | Linux packages, Windows installer, macOS bundle, automatic updates |
| Stability | 6 | Fuzzing, crash reports, desktop 1.0 debt, soak runs |

Phases: **P1 Runs any website (old and new)**, **P2 Complete everyday browser** and
**P3 Polish and release quality**. The gates are `render.any_website` (real live
and archived websites spanning 1996–2026 — both old HTML4/table/quirks-mode
pages and modern JS-heavy SPAs — open and render in the window without renderer
failure and match a reference browser within tolerance, never synthetic
template fixtures), `web.network_default`, `access.pages` and `stability.soak`.
Capabilities the harness and engine work already deliver are marked
complete with their existing evidence; the first measurement was
**17.35%** (11/58 complete, 4 in progress). `tools/progress.py` writes
`docs/progress/polish.svg`, `polish-data.json` and `polish.md` and the
README block between the `rustic-polish` markers; the polish outputs are
not part of the source fingerprint.

## engine-v6 M9 usability and site compatibility (2026-11-29)

ROADMAP §12 lists two M9 workstreams that had no capability of their own:
**Usability** (full editing and contenteditable, IME, accessibility parity,
printing) and **Site compatibility** (a versioned representative site
corpus and regression triage). Printing was already `layout.fragmentation`.
Every engine-v5 capability ID, size, step and evidence entry is kept. The
change adds four M9 capabilities, all complete with source and test
evidence:

- `dom.parsing` (size 2): HTML fragment serialization and parsing
  (`innerHTML`, `outerHTML`, `insertAdjacentHTML`, `getHTML`,
  `setHTMLUnsafe`, `createContextualFragment`, `DOMParser`);
- `web.editing` (size 5): the Selection API, `contenteditable` and
  `designMode` editing hosts with keyboard editing, `execCommand`, undo and
  redo, and IME composition into editing hosts;
- `a11y.parity` (size 3): editing hosts exposed as multiline text boxes with
  their text, selection and assistive set-value and set-selection actions;
- `release.sites` (size 3): the `sites-v1` corpus in `tests/corpus` and
  `tools/site_corpus.py` triage, run in CI.

The same work also completes `layout.fragmentation` (CSS Fragmentation
properties, pagination, `rustic print` to PDF and `window.print()`; scope
limits are TD-249). Subsystem weights are unchanged. On the same tree,
engine-v5 measures **57.10%** (127/242) and engine-v6 **58.10%** (132/246);
M9 moves from 13/54 (37.08%) to 18/58 (42.88%).

## engine-v5 browser harness (2026-11-28)

[ADR 0095](adr/0095-browser-harness-crate.md) and [HARNESS.md](HARNESS.md)
plan the complete browser around the engine for M13 (HAR-01–HAR-14). The
maintainer decided that this work counts toward progress. Every engine-v4
capability ID, size, status, step and evidence entry is kept. The change
adds:

- the subsystem **Browser harness** (`harness`, 14 capabilities, sizes summing
  to 33, all M13): `harness.foundation` (HAR-01, complete with source and
  test evidence in `crates/rustic-harness`), then `model`, `strip`,
  `settings`, `permissions`, `history`, `bookmarks`, `downloads`,
  `sessions`, `tools`, `integration`, `languages`, `performance` and
  `acceptance`, one per HAR task;
- `harness.acceptance` joins the mandatory gates the generator requires.

The harness gets 2% of the engine: 1 point from **Platform hosts** (4% → 3%),
whose UI-01 shell scope the harness now carries to a full browser, and
1 point from **Embedding & release** (3% → 2%), whose `release.complete`
browser acceptance is now measured by `harness.acceptance`. Both points
come from existing scope, so the new subsystem cannot raise the total on
its own. With the same work, engine-v4 measured **56.41%** (125/228)
and engine-v5 measures **55.86%** (126/242). The drop is the larger target:
Platform hosts was two-thirds done, and the harness is 6.06% done. M13 moves
from 0/1 to 1/15 (5.26%). Other milestones' shares shift with the weights
(M8 7.00% → 6.38% of the engine, M10 18.40% → 20.80% progress, M14
7.09% → 8.14%); no capability's status changed.

## engine-v4 mobile deferral (2026-11-22)

[ADR 0067](adr/0067-mobile-devices-last.md) puts Android and iOS device work
last. Overall progress moved from 42.96% to 43.12% and M7 from 86.14% to
100%; no completed step lost credit and no unfinished step was deleted:

- new last milestone **M14 Mobile devices & 1.0** (the final five-platform acceptance); M8 is now
  "Desktop alpha" and M13 "Desktop engine 1.0";
- moved to M14 unchanged: `security.mobile` (its design and emulator steps
  keep their credit), `platform.android`, `platform.ios` and
  `platform.device` (relabelled to signed mobile artifacts and store policy);
- mixed capabilities split, keeping each subsystem's total:
  `compositor.backend` 5 → 3 (desktop) + `compositor.mobile` 2,
  `a11y.bridges` 5 → 3 (desktop) + `a11y.mobile` 2, `extensions.platforms`
  3 → 2 (desktop) + `extensions.mobile` 1;
- new scope: `perf.mobile` (2; the `perf.harness` device step now covers the
  three desktop families) and `release.mobile` (3, the final five-platform
  acceptance; `release.complete` is the desktop 1.0 acceptance).
  `release.mobile` joins the mandatory gates with `platform.android` and
  `platform.ios`;
- `security.recovery` is complete: its GPU-process step moved into the label
  of `compositor.recovery` (M8), which builds the GPU process;
- `security.audit` is complete for its internal gate: its independent-review
  step was already the scope of `security.brave` ("independent review",
  M10), which now carries an **external dependency** note. The generator
  accepts an optional `external` description on an unfinished capability and
  prints it in the summary and the chart tooltip.

## engine-v4 milestone correction (2026-11-19)

`perf.harness` moved from M5 to M8. The roadmap already scheduled the
capability to stay open until reference devices exist on all five platform
families (M8) and asked M5 only for the first cross-engine report. The
capability keeps its subsystem, size and weight, so the engine total does
not change; it is in progress with the first report as its completed step
([M5 completion review](reviews/2026-11-19-m5-completion.md)).

## engine-v4 scope change (2026-11-11)

[ADR 0018](adr/0018-parity-and-performance-leadership.md) extends the plan to a
full engine with the functionality of Blink, Gecko and WebKit and performance
better than all three. Every engine-v3 capability ID, size, status, step and
evidence entry is kept. The change adds:

- milestones **M11 Web platform parity**, **M12 Performance leadership** and
  **M13 Full engine 1.0**; M10 is renamed "Embedding & beta release";
- four subsystems: **Media & real-time** (9 capabilities: media pipeline,
  codecs, MSE, EME, Web Audio, WebCodecs, capture, WebRTC, conformance),
  **Graphics web APIs** (6: Canvas 2D, WebGL, WebGPU, color/HDR, image formats,
  CTS gate), **Devices & OS integration** (10: WebAuthn, payments,
  notifications/push, sensors, input devices, clipboard/share, hardware APIs,
  speech, installable apps, conformance) and **Performance leadership** (13:
  benchmark harness, interpreter fast paths, baseline and optimizing JIT,
  concurrent GC, parallel style and layout, GPU raster, loading, memory, energy,
  startup, leadership gate);
- eleven capabilities in existing subsystems: `html.elements`,
  `css.animations`, `css.modern`, `text.color`, `layout.formats`,
  `web.platform`, `web.performance`, `network.webtransport`,
  `storage.filesystem`, `release.inventory` and `release.interop`;
- moved milestones: `release.comparison` to M12 and `release.complete` to M13.
  `paint.formats` now covers SVG/MathML painting only, since Canvas 2D moved to
  `graphics.canvas`.

`perf.gate`, `release.inventory`, `release.interop` and the media, graphics and
device conformance gates join the mandatory gates the generator requires.

Weights are re-allocated so the new subsystems get 21% of the engine:

| Subsystem | engine-v3 | engine-v4 |
| --- | --- | --- |
| Foundation | 2% | 1% |
| URLs & encoding | 3% | 2% |
| DOM | 6% | 4% |
| HTML | 6% | 5% |
| CSS & style | 9% | 6% |
| Text & fonts | 4% | 3% |
| Layout | 9% | 6% |
| Paint & raster | 6% | 4% |
| JavaScript & GC | 12% | 10% |
| WebAssembly | 4% | 3% |
| Bindings & web APIs | 6% | 5% |
| Media & real-time | — | 5% |
| Graphics web APIs | — | 4% |
| Devices & OS integration | — | 4% |
| Network & navigation | 4% | 4% |
| Storage & workers | 3% | 3% |
| Security & IPC | 6% | 5% |
| Compositor & GPU | 4% | 3% |
| Platform hosts | 4% | 4% |
| Accessibility | 2% | 2% |
| DevTools | 1% | 1% |
| Extensions (MV2) | 4% | 3% |
| uBO port & filtering | 3% | 2% |
| Performance leadership | — | 8% |
| Embedding & release | 2% | 3% |

With the same 54 completed and 6 in-progress capabilities, engine-v3 measured
**36.99%** and engine-v4 measures **23.51%** (20.90% verified + 2.61% partial).
The drop is the larger target, not lost work: M1–M3 stay 100%, and the share of
the engine those milestones cover falls from 32.49% to 19.79% because parity
and leadership add work the earlier plan did not count. Do not compare
percentages across catalog versions without their weights and scope.

## engine-v3 measurement change (2026-11-08)

engine-v3 keeps every capability ID, subsystem and weight from engine-v2. It adds
capability sizes, milestone assignments and evidence-backed partial credit; the
scope did not change. With the same 20 completed capabilities, engine-v2 measured
**9.04%** and engine-v3 measures **8.03% verified**: early work finished many
small foundation, URL and DOM items, which equal weighting overstated, while large
items such as the JS heap and CSS property catalog remain open. `html.conformance`
is the first in-progress capability, with three of five verified steps (pinned
tokenizer corpora at every split, the html5lib document tree corpus at every split,
and exact node/depth/payload limits), adding **0.37%** partial credit for an
**8.40%** total. Fragment-parsing records and fuzz targets remain open. The DOC-08
fuzz step later completed with its own evidence (four of five steps, 0.50%
partial credit), and DOC-06c's fragment records completed the last step, so
`html.conformance` is now complete (8.65%).

## REN-02a checkpoint (2026-11-08)

The same `engine-v3` denominator, weights, sizes and step definitions are kept.
`layout.block` advances from one of four steps (widths) to three of four
(widths, normal vertical block flow and adjoining/parent-child margin collapse).
Source and test markers cover used geometry, an independent sibling adjacency
model and boundary/empty/min-height regressions. Mixed inline/block anonymous
flow remains planned; no whole block, fragment or M3 capability is marked done.
As in the prior M3 commits, run `tools/progress.py --write` to regenerate the
README block and SVG/JSON/Markdown outputs, then validate with `--check`.

## REN-03a checkpoint (2026-11-09)

The `engine-v3` denominator, weights and sizes are unchanged. `text.fonts`
moves from planned to in progress with three of four verified steps: the
bounds-checked TrueType parser, CSS face matching, and computed `ex`/`ch`/
`cap`/`ic` from loaded metrics, each with source and test markers. System font
discovery and CFF/WOFF formats stay planned, so the capability is not complete.

## engine-v2 scope change (2026-11-07)

[ADR 0007](adr/0007-product-scope.md) adds required WebAssembly, Rustic-only
Manifest V2 extensions, the uBO port and comparative security/privacy/performance
acceptance. All 142 earlier capability IDs are retained; 30 planned capabilities
are added, giving 172 across 21 subsystems. The existing JS/Wasm integration gate
remains separate from the new runtime's decoder/validator/execution work.

Weights remain a 100% scope allocation. Dedicated Wasm/extension/filtering tracks
receive weight and security/GPU receive more, with explicit reductions elsewhere:

| Subsystem | engine-v1 | engine-v2 |
| --- | --- | --- |
| Foundation | 2% | 2% |
| URLs & encoding | 4% | 3% |
| DOM | 7% | 6% |
| HTML | 7% | 6% |
| CSS & style | 10% | 9% |
| Text & fonts | 5% | 4% |
| Layout | 10% | 9% |
| Paint & raster | 7% | 6% |
| JavaScript & GC | 15% | 12% |
| WebAssembly | 0% | 4% |
| Bindings & web APIs | 7% | 6% |
| Network & navigation | 5% | 4% |
| Storage & workers | 4% | 3% |
| Security & IPC | 5% | 6% |
| Compositor & GPU | 3% | 4% |
| Platform hosts | 4% | 4% |
| Accessibility | 2% | 2% |
| DevTools | 1% | 1% |
| Extensions (MV2) | 0% | 4% |
| uBO port & filtering | 0% | 3% |
| Embedding & release | 2% | 2% |

At migration the same 15 completed capabilities measure **6.04%**, versus 6.89%
under engine-v1. That change represents a larger accepted product scope, not lost
implementation or new completion credit. Later source commits add credit only
when their declared gates pass. Historical snapshots remain reproducible in Git;
do not compare percentages across catalog versions without their weights/scope.

## Evidence and status

- **Green / complete:** the declared behavior exists, focused tests cover it, and
  the catalog points to source and test files with checked markers. Required CI
  must pass before the automation publishes a changed chart.
- **Blue / partial:** an `in_progress` capability may list two or more `steps`.
  Each complete step needs its own source and test evidence with checked markers,
  exactly like a complete capability. Credit is the fraction of complete steps.
  An in-progress capability without steps earns nothing, and one whose steps are
  all complete must be marked complete instead.
- **Gray / planned:** the capability is unfinished and contributes no credit.

The generator validates schema, all 25 subsystem identities, positive weights,
capability sizes and milestones, step rules, unique capability IDs, mandatory final/platform/conformance gates, and complete
items' evidence paths/markers. It does not prove semantics by reading source.
Maintainers must review the exact claim and tests; an empty function or placeholder
never qualifies. Full correctness cannot be inferred from a grep match. Evidence
markers detect deleted/moved evidence and prevent stale completion claims from
silently remaining green. Existing Rust tests, upstream selections and platform
checks provide the execution evidence in CI.

Percentages are calculated with exact rational arithmetic and truncated to two
decimals, so an incomplete engine cannot round up to 100%. The number of green
cells is not itself the overall percentage: subsystem weights and capability
sizes differ. Displayed verified and partial values are truncated so they add
up exactly to the shown total. Mobile
cross-compilation completes only its small build-check capability; native mobile
runtime acceptance remains separately pending.

## Updates on commits

Every CI run for a push or pull request regenerates and validates the report and
adds its table to the job summary. After successful CI on the default branch,
the `Publish progress` job refreshes the README block, SVG, JSON snapshot and
evidence summary. If they changed, it pushes a generated-only bot commit and
dispatches ordinary CI for that commit. The bot uses no personal token or secret
setup: its job alone receives contents/actions write permissions. Build/test and
pull-request jobs keep read-only permissions. Pull requests never publish with
that write token.

Deterministic source fingerprints exclude generated outputs and the README's
generated block, so the follow-up run sees identical output and stops. A source
or documentation commit updates the fingerprint; the percentage changes when
completed capabilities change. Superseded runs cannot overwrite newer source
heads, and pushes never force history. Push and dispatch concurrency groups are
separate so the follow-up validation does not cancel its source run.

The default branch publishes the README and its companion assets. On `feature`,
regenerate those assets before committing and use the CI summary for the exact
revision. Review the generated [milestone table](progress/summary.md#milestones)
for current counts and percentages. Repository rules also apply to bot writes,
and the publishing job reports any rejection.

## Local workflow

1. Implement a bounded capability and meaningful tests.
2. Update its catalog status and source/test references alongside the code.
3. Run the required Rust, repository and Python tooling checks.
4. Regenerate the README and assets locally, or let successful default-branch CI
   publish them automatically. Review unexpected percentage or scope changes.

```sh
python3 -m unittest discover -s tools/tests -p 'test_*.py'
python3 tools/progress.py --write
python3 tools/progress.py --check
```

Only the marked README block and `docs/progress/engine.svg`, `data.json`, and
`summary.md` are generated. Do not hand-edit them. No timestamps or self-referential
commit SHAs are embedded: the source fingerprint identifies the exact content
snapshot while avoiding an endless update loop. Publication tests exercise a
local bare Git remote to verify changed/unchanged updates, CI dispatch, exclusion
of unrelated files and protection against a newer source head.

## REN-03 completion (2026-11-10)

Four remaining M3 text capabilities complete with format/discovery,
OpenType/complex-script, scoped bidi and CSS wrapping/hyphenation evidence.
Their step evidence is retained in completed capability evidence, following prior
completion commits. The `engine-v3` scope, all 172 identities/sizes/milestones and
21 weights remain unchanged. M3 becomes **17/17, 100.00%**, and whole-engine
progress **32.72%** (32.50% verified + 0.22% partial). See the
[completion review](reviews/2026-11-10-m3-completion.md) for sandbox evidence and
TD-85/86/87. Native acceptance and broader standards conformance remain in their
existing later catalog gates. Generated outputs still come only from
`tools/progress.py --write`.

## M9 filtering.acceptance label clarification (2026-12-01)

`filtering.acceptance` (`size: 3`, `milestone: M9`) was clarified in label to
reflect desktop feature and security acceptance, because mobile extension and
blocker acceptance is already tracked separately in M14 (`extensions.mobile`,
ADR 0067). No capability was removed, no size or weight changed, and the
246-capability denominator is unchanged. Hardware power/energy telemetry for
`filtering.optimize` remains tracked in TD-259 because a headless Linux VM
cannot read hardware energy counters.

## M10 completion and external-dependency reschedule (2026-12-01)

All six engineering-complete M10 capabilities (`security.privacy`,
`security.updates`, `release.embedding`, `release.compatibility`,
`release.performance`, `release.artifacts`) completed with source and test
evidence, plus `security.brave` step 1 (versioned Brave security comparison,
automated `security_matrix` gate, and refreshed M10 external review packet).
Following the M7 and M8 completion review precedent
([2026-11-23-m8-completion.md](reviews/2026-11-23-m8-completion.md)), the three
capabilities whose final step requires outside humans or physical non-VM
hardware (`security.brave` external security auditors, `compositor.parity`
hardware GPU/power-counter machines, `a11y.acceptance` human screen-reader
acceptance sessions) move to M13 (`Desktop engine 1.0`) with all completed
steps and `external` descriptions preserved. No capability was removed, no
size or weight changed, and the 246-capability denominator is unchanged.
