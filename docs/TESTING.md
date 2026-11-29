# Testing strategy

## Current and planned coverage

The required suite covers the completed M1–M8 contracts and implemented M9
features. It includes focused and negative tests, seeded model checks,
checked rendering references, GC stress, scripted turns on a manual clock,
network/profile integration, hostile-peer isolation tests, GPU recovery and
native accessibility probes. The [evidence table](README.md#evidence-at-a-glance)
links to coverage and pinned sources. The [platform matrix](PLATFORMS.md)
shows which checks run natively, under emulation and at compile time.

Linux CI drives the [pinned Window WPT selection](SCRIPTING.md#pinned-window-web-platform-tests)
through `rustic automate`. This covers selected DOM, CSSOM, encoding, URL,
Fetch and Wasm behavior. The broader browser WPT matrix, a hosted sanitizer
job and real-device testing remain future work.

Test262 is not vendored, so its gates are `#[ignore]` tests that need a pinned
checkout ([JS.md](JS.md#conformance)). They are not part of `cargo test` or the
hosted CI jobs: run them for every change to `rustic-js`, and record the counts
when a passing list changes.

| Layer | What it proves | First milestone / execution |
| --- | --- | --- |
| Unit tests | State machines, arithmetic, object semantics, negative cases | M0 onward; every PR |
| Properties/invariants | Tree ownership, serializer stability, chunking, stale handles | M1; every relevant PR |
| Pinned upstream parser data | Token/tree recovery against known fixtures | M1; selected required corpus |
| Style/layout structural dumps | Cascade and box/fragment correctness | M2/M3; every relevant PR |
| CPU image/reftests | Paint order, text, clips, geometry, resize | M3; small required suite plus scheduled broad suite |
| Test262 | Language semantics and host-independent runtime behavior | M4; parse, execution, module and Intl gates with exact passing lists (manual, pinned checkout) |
| JS heap and benchmarks | Bytes per value kind, GC pause and throughput regressions | M4 (JS-09); see [PERFORMANCE.md](PERFORMANCE.md#javascript-runtime) |
| Scripted document fixtures | Bindings, GC edges, tasks/events, reentry and invalidation | M5 onward. Engine and bindings tests plus pinned Window WPT for selected APIs |
| Network/profile integration | Redirects, policy, cancellation, partitioning and persistence | M6; loopback servers in PR jobs |
| Hostile-peer/isolation tests | Broker and OS restrictions, process recovery | M7; supported-platform required gates |
| WPT testharness/reftests | Exposed platform behavior through a real host/adapter | Static reftests and headless Window selection through the M8 automation protocol |
| Wasm core and JS | Decoding/validation, traps, interpreter state, linking and Window API behavior | M9. Focused crate tests, recorded core replays, `wasm-binary` fuzzing and pinned Window WPT |
| Fuzzing/sanitizers | Crashes, hangs, memory errors and hostile boundary input | M1 targets, expanded M4/M7; bounded smoke + scheduled campaigns |
| Performance corpus | Time, memory and responsiveness regressions | M3 onward; stable controlled runners |
| Manual/accessibility checks | Assistive technology, IME, permission and chrome flows | M8; release checklist |

## Deterministic harness contracts

Use an injected monotonic clock and explicit task pump; avoid sleeps as a promise
that an asynchronous operation completed. Fix random seeds, locale/time zone,
viewport/scale, fonts, color space and network fixtures. Test pending work after
close, navigation supersession, timeout, cancellation, and service death. Record
all reproduction inputs. Normal tests require no public internet and never use a
real user profile. Fetching a pinned upstream suite is a separate setup step.

Test parsing at arbitrary chunk boundaries, including inside encodings/entities
and script text. Test tree cycles, adoption between documents, destruction,
detached nodes and generation reuse. For incremental style/layout, compare results
with full recomputation under randomized mutation sequences. A fast path is not
correct merely because its own golden file changed with it.

For GC, collect at frequent allocation points, preserve rooted values through
reentry, reclaim unreachable JS/DOM listener cycles, and ensure weak caches do not
resurrect objects. Use negative syntax and runtime tests, exception propagation,
UTF-16/lone-surrogate cases, coercions, and abrupt completion. Native integrations
need ownership and shutdown tests in addition to happy-path output.

## Conformance runners

Start with data-driven URL/HTML corpora independently of a browser host. Pin suite
SHAs and retain their notices. M4's Test262 runner reads flags, features, includes,
negative phases/types, module/raw/strict execution and asynchronous completion;
enforce per-test time/memory limits. Separate unsupported features from unexpected
semantic failures. Never run every file as a plain non-strict script and call the
result Test262 conformance.

The [CSS parsing gate](CSS.md#conformance-gate) extracts literal helper calls
from a pinned WPT checkout and compares them against the reasoned ratchet.
The [layout guide](LAYOUT.md) records the static flexbox selection. The
[text guide](TEXT.md#wpt-reftests) records the css-text/css-fonts reftest
comparison (`crates/rustic-cli/tests/wpt_text.rs`, TD-258). For
hosted JavaScript behavior, use the [Window runner](SCRIPTING.md#pinned-window-web-platform-tests).
Wasm core replay evidence is recorded by feature in the
[implementation ledger](IMPLEMENTATION.md#wasm-0102--module-decoding-and-core-validation).
Add broader WPT suites when their facilities (test servers, certificates,
automation and screenshot or testharness reporting) are available. See
[WPT test types](https://web-platform-tests.org/writing-tests/index.html).

Expected failures carry a reduced explanation, tracking task, platform condition
and suite revision. Unexpected failures and crashes block the declared required
subset; unexpected passes prompt expectation cleanup. Timeouts are not skips.
Keep reports with selected/run/pass/fail/skip/crash/timeout totals and test/subtest
denominators as described in [standards reporting](STANDARDS.md).

## Rendering tests

Bundle redistributable test fonts with license notices. Reference pages should
express the same result through a different construction where possible. Use
exact CPU pixels for deterministic primitives. If antialiasing/font behavior
needs tolerance, specify the maximum channel difference and count of differing
pixels per test with a reason; do not raise global thresholds to hide failures.
Store actual/expected/diff images, layout dump, display list, font hashes, scale
and backend. A reviewer inspects baseline updates. GPU tests compare against the
reference backend and exercise device loss/CPU fallback separately.

## Fuzzing, corpus and failure triage

Targets: URL/HTML/CSS/JS parsers, DOM mutation sequences, image/font adapters,
serialization/IPC, and storage recovery. Add grammar-aware generation and seeded
malformed cases. Enforce budgets inside targets; use timeouts outside them. Keep
small minimized regressions in source and large corpora in external test storage.
`rustic-fuzz` (DOC-08) lists the active targets with
`cargo run --locked -p rustic-fuzz -- list`. The required smoke job replays
all registered targets with fixed seeds. A scheduled campaign uses fresh
seeds over the separate matrix in [fuzz.yml](../.github/workflows/fuzz.yml).
The [M7 security review](reviews/2026-11-20-m7-security-review.md) records the
manual AddressSanitizer run. Coverage-guided fuzzing and a hosted sanitizer
workflow remain future tools.

The `wasm-binary` target mutates version 1 module seeds and their prefixes.
It checks section and function spans against the original input, confirms
instruction offsets and final control delimiters, and checks error offsets
against their enclosing input bounds.

Triage order: reproducible crash/security issue, unexpected conformance regression,
deterministic functional failure, flaky result, performance regression. Minimize
the input, identify the violated contract/spec, add a failing regression test, fix
the shared behavior, then rerun the affected suites. Quarantine a flaky test only
with a reason and owner; never relabel a security failure as harmless flakiness.

## Site corpus and regression triage

`tests/corpus/manifest.json` is Rustic's versioned representative site
corpus (`sites-v1`, M9 site compatibility): twelve pages, each a common
site pattern (article, blog, landing page, gallery, documentation,
single-page app, keyboard app, animation, international text, rich-text
editor, data table, printable document) that checks itself and turns its
`#status` square green. The manifest gives each page a kind (static or
dynamic), its pattern and its scope: nine run headless through
`rustic dump-dom --run-scripts` with their inputs, three need real window
input and run in the desktop window test
(`crates/rustic-cli/tests/view.rs`).

`python3 tools/site_corpus.py --rustic target/debug/rustic` replays the
headless pages, hashes each page's `dump-layout` output and compares both
with the reviewed `tests/corpus/expectations.json`. It prints a Markdown
report with the denominators and a triage class per page, worst first:
`regression` (an expected pass that now fails, errors or times out),
`changed` (same outcome, new layout digest), `new`, `improvement` and
`unchanged`. Regressions, changes and new pages fail the run (CI runs it on
Linux) until a reviewer records the new state with `--record`. A new corpus
version bumps `version` in both files.

## CI growth

Keep required PR runs short and deterministic: compile/lint/unit tests plus a
small reliable conformance set. Add heavy conformance/fuzz/sanitizer jobs on a
schedule when their harnesses exist. Artifacts need bounded sizes/retention and
must not include profiles or credentials. A green initial CI means the scaffold
works; it says nothing about browser compatibility or sandbox correctness.


## M3 text completion evidence

Font tests cover CFF/CFF2/WOFF equivalence, GSUB/GPOS, Arabic/Indic, source
clusters, bounds, cancellation, discovery atomicity and hostile inputs. Ten
layout policy tests exercise CJK distinctions, bidi scopes, emergency intrinsic
sizes, selected hyphens, language inheritance, cross-node Arabic and absolute
mark positions. CLI tests compare CFF/WOFF2 rendered PNG bytes and computed ex.
Thirty committed native HarfBuzz 10.2.0 glyph/position cases run offline in Rust;
regenerate or independently verify with `tools/compare_shaping.py` after building
`shape_font`. Native HarfBuzz is not a runtime dependency. Unicode 17 tests and
source pins remain unchanged apart from adding the ambiguous-width table.

The 17th mutation target, `text-shaping`, checks contiguous source/grapheme
partitions, valid face/glyph IDs and finite positions. `text-sfnt` also mutates
CFF/web wrappers and invokes shaping on accepted mutated layout tables. Required
local checks include `cargo deny --locked check advisories licenses bans sources`.
Native platform runtime acceptance and complete CSS Text WPT remain open gates.

The 18th target, `js-parse`, parses each input as a script, a module and a
strict script, checking error spans, deterministic dumps and that strict-valid
source is sloppy-valid; deep nesting must fail with `TooDeep`, never overflow.
The JavaScript parser's Test262 parse-phase gate is described in [JS.md](JS.md).

The 19th target, `js-heap`, turns each input into allocations, property
writes and deletes, links, host roots and collections on a small agent, and
compares every surviving object with a shadow model; the live object count
must match the model and the byte budget must return to the bare-agent
baseline.

The 20th target, `js-run`, runs each input as a script three times on small
agents with a step budget: with inline caches, without them, and with a
collection at every safe point. The outcomes must agree (out-of-memory
excepted for the collecting run) and each agent must still evaluate script
afterwards.

The 21st target, `js-regexp`, reads a flags byte, a pattern and a subject.
`Regex::validate` must accept exactly the patterns `Regex::new` compiles or
reports as unsupported, every capture must lie inside the subject, and the
subject must match the same way stored as Latin-1 and as UTF-16. A poll
budget cancels exponential patterns.

Four targets cover the M6 network code, which M7 treats as fed by a
hostile peer (`crates/rustic-fuzz/src/net.rs`). `net-http-response` runs
`rustic_net::parse_response`, the transport's framing without a socket:
the head, body or error must not depend on how the bytes are split, and
the body never passes `max_body_bytes`. `net-cookie` stores any
`Set-Cookie` sequence and checks the size, prefix and jar limits and that
`Cookie` headers have no line breaks. `net-csp` runs every CSP check:
deterministic, and report-only policies never block. `net-cors` runs the
CORS check and preflight validation: a credentialed success needs the
exact origin and `Access-Control-Allow-Credentials: true`, and grants are
never cached longer than two hours. Their first campaigns found a panic
on non-ASCII CSP tokens and a split-dependent result for leading
blank-line bytes; both reproducers are regression seeds.
