# ADR 0118 — Loading pipeline: preload scanner, request priorities and back/forward cache

Date: 2026-12-04
Status: Accepted for M12 (PERF-09, catalog `perf.loading`)

## Context

PERF-09 ([ROADMAP.md §15](../ROADMAP.md#15-m12--performance-leadership))
asks for the loading pipeline other engines have: a streaming parse, a
speculative preload scanner, request priorities, prerender / speculation
rules and a back/forward cache. Before this record:

- The network document body already streamed into the parser
  (TD-165, paid): `crate::network::NetworkSession::read_document_chunk`
  hands the parser each body piece as it arrives, with the HTML encoding
  sniffing rules (BOM, transport charset, `<meta>` prescan over a bounded
  prefix, locale fallback, "change the encoding" reload).
- Subresources found by the engine started side by side
  (`Session::prefetch`), but only once the parser had reached them: a
  parser-blocking script hid every resource after it until it had run.
- Every request had the same turn and no priority signal reached the
  server.
- Leaving a page in `rustic view` killed its renderer; back and forward
  loaded the page again.

The pieces touch authority boundaries: speculative requests must not
bypass the document's policies (CSP, mixed content, referrer policy,
Rustic Block, extension `webRequest` hooks), the renderer must not gain a
way to make the broker fetch what the page could not, and keeping pages
alive after navigation keeps renderer processes (and their memory) alive.

## Decision

### 1. Preload scanner in the renderer, requests decided by the broker

`rustic_html::PreloadScanner` is a second `HtmlTokenizer` over the bytes
that have arrived. It switches text modes the way the tree builder does
for raw-text elements (`script`, `style`, `textarea`, `title`, `xmp`,
`iframe`, `noembed`, `noframes`, `noscript` with scripting on,
`plaintext`), ignores `<template>` contents and SVG/MathML foreign content,
remembers the first `<base href>`, and reports scripts (classic and
module; not `nomodule`, data blocks or inline), stylesheets (not
alternate, disabled or non-CSS), images with their `srcset`, `sizes` and
`<picture>` `<source>` list (not `loading=lazy`), and `<link rel=preload
| modulepreload | preconnect | dns-prefetch>`. It stops at the first
`<meta http-equiv=content-security-policy>` or `<meta name=referrer>`:
a policy declared in the document applies to later requests, so nothing
after it is fetched speculatively. It is bounded (512 candidates, the
document byte limit) and a limit stops the scan, never the load.

`crate::speculation::Speculation` turns a candidate into exactly the
request the parser will make (same URL resolution, same destination,
same nonce, `picture`/`srcset` choice for the view through the same
selection code as `<img>`) and hands it to `Session::prefetch`. What it
cannot reproduce exactly is skipped, never approximated: elements with
their own `referrerpolicy`, module scripts with
`crossorigin=use-credentials`, `as=font` preloads without `crossorigin`,
`as=fetch`, and `preconnect`/`dns-prefetch` (recognized, no connection is
warmed; TD-288).

The scanner runs while the parser waits for a script: the loader takes
the body pieces that already arrived without waiting
(`RendererMessage::DocumentChunk { wait: false }`) and scans them. It
does not run for local files, nor with `--no-speculative-loading`.

The broker stays the authority. A preload is an ordinary subresource
request of the renderer's own document: `NetworkSession::resource_request`
applies the document CSP (with the scanned nonce and parser-inserted
state), mixed-content blocking or upgrading, the referrer policy and the
document's partition, and every hop passes Rustic Block and the extension
interceptor chain. A refused preload is not sent and not reported; if the
page asks for it, its own request is refused again and reported then. The
response is kept under a key of URL, destination and (for scripts)
module-or-classic; when the page's own request has the same key, it takes
the preload's response instead of fetching again. A script preload whose
CSP check used another nonce or parser state than the page's request is
checked again with the page's own before it is used.

### 2. Request priorities

`rustic_net::loading` maps what a request does for the page
(`LoadRole`: render-blocking style, parser-blocking script, deferred and
module scripts, async scripts, fonts, images likely in the first
viewport, other images, fetches, speculative navigations) and the
author's hint (`fetchpriority`, `RequestInit.priority`) to an RFC 9218
priority (`u=0..7`, `i`). The priority is sent as the `Priority` header
field, which carries the same signal over HTTP/1.1, HTTP/2 and HTTP/3.
The same priority orders the session's `LoadScheduler`: waiting requests
start most urgent first, and delayable ones (urgency 4 and above) are
held to two in flight while a render- or parser-blocking request is
(Chromium's "delayable request" rule). A request the page needs now is
started at once whatever its turn.

Without layout, the scanner takes the first five images in document
order as in the first viewport. Priorities from the renderer travel as a
byte (urgency in the low bits, `0x80` for `i`) that the IPC decoder
range-checks; the broker treats them as hints that only order the
renderer's own document's requests.

### 3. Back/forward cache in the window host

`rustic view` keeps a live renderer per tab page (ADR 0069). When a tab
navigates away from a live page (address entry, link, back or forward),
the host sends `PageInput::Hide` instead of closing it. The broker first
refuses a document served with `Cache-Control: no-store` without asking
the renderer. The renderer reports what blocks caching
(`ScriptedDocument::bfcache_blockers`: an `unload` listener on the Window,
a connecting/open/closing `WebSocket`, an open `IDBDatabase`); a blocked
page fires nothing and is closed, exactly as before. An eligible page
fires `pagehide` with `persisted` true and answers
`RendererMessage::PageHidden { blockers: 0 }`.

Freezing needs no new engine hook: a live page's clock (`ManualClock`)
only advances with frame requests, and the host asks a cached page for
no frames and sends it no input, so its timers, animation callbacks and
tasks stay where they were; its network session stays with its broker.
When the user goes back or forward to the same tab's same history entry,
the page gets `PageInput::Show`, fires `pageshow` with `persisted` true
and becomes the tab's page again, with no request to the server.
Scroll position and DOM state are those it had.

The cache is keyed by tab and history entry id, so a page is only ever
restored into the tab and entry it left: no page, cookie jar, storage
partition or network session crosses tabs. It keeps at most three pages
across the window (each is a renderer process) and evicts the oldest;
pages whose entry left the history (navigating after going back) are
dropped. A page still deciding whether it may be cached when the user
returns is closed and the entry loads again. `--no-bfcache` turns it
off.

Not covered (TD-289): dedicated workers are not suspended explicitly
(their messages queue, since the page runs no tasks while frozen);
`--single-process` and the dump commands have no session history; a
frozen page's open fetches finish into the broker's memory.

### 4. Speculation rules

Navigation prefetch lives in the broker, which relays every byte of a
navigated document to the renderer anyway. In the window host
(`rustic view`), the broker runs a second `PreloadScanner` over those
bytes that only collects inline `<script type=speculationrules>` texts
(at most 8 sets of 64 KiB per document); a document with any CSP is not
scanned, since its policy could forbid the rules. `list` rules of
`prefetch` (and of `prerender`, which is not implemented and degrades to
a prefetch) name URLs resolved against the document URL; rules with
`where` (document rules) or `requires` are skipped. Each same-origin
`http(s)` URL other than the document itself is fetched once, on its own
thread, as a top-level navigation with its own fetcher and the profile's
saved cookies and `Sec-Purpose: prefetch`. A successful, same-origin
(after redirects), storable (`no-store` refused) HTML response within the
document size limit is kept in a process-wide cache of at most four
entries for five minutes. A later navigation to exactly that URL (no
fragment) takes the response instead of fetching, waiting for a prefetch
still in flight; each entry answers one navigation. Only same-origin
URLs are prefetched, so a prefetch never sends one site's cookies on
another site's behalf, and the cached response is only ever committed
as the document of its own origin.

Not covered (TD-289): prerendering, document rules, external rule sets
(`src` and the `Speculation-Rules` header), `<base>` for rule URLs, and
cookies set by a prefetch response (its fetcher is discarded).

## Alternatives considered

- **Scanner in the broker.** The broker sees the bytes first, but would
  have to tokenize untrusted HTML in the trusted process. Rejected: the
  renderer scans, the broker checks.
- **Speculative tree building (Gecko's speculative parser).** Builds the
  tree ahead and throws it away on `document.write`. More complete, much
  more code and memory; the tokenizer-only scan finds the resources that
  matter.
- **HTTP/2 PRIORITY frames.** Deprecated by RFC 9113 and absent in
  HTTP/3; the header field is understood by both.

## Consequences

- A page whose resources hide behind blocking scripts loads them while
  the script does; the parser's own requests never double-fetch.
- A preload the page never uses costs one request (the server sees it).
  Its response is dropped with the session.
- `--no-speculative-loading` keeps the old behavior as the baseline for
  measurements and for comparison when a page breaks.

## Validation

- `crates/rustic-html/src/preload.rs` unit tests: raw text, comments,
  templates and foreign content hide markup; one-byte chunking finds the
  same candidates; meta policies stop the scan; limits; legacy encodings.
- `crates/rustic-net/src/loading.rs` unit tests: role and hint mapping,
  header replacement, scheduler order, delayable holding, bounds.
- `crates/rustic-cli/src/speculation.rs` unit test: candidates become the
  parser's requests with priorities.
- `crates/rustic-cli/tests/loading.rs` over the HTTP fixture server, in
  `--single-process` and split runs: one request per resource, `picture`
  source choice, the stylesheet behind a 1.5 s script loads during it,
  RFC 9218 headers per role and hint, CSP-blocked and Rustic
  Block-filtered preloads never reach the server, and a nonce mismatch is
  checked again.

- `crates/rustic-engine/tests/page_transitions.rs`: `pagehide`/`pageshow`
  reach Window listeners trusted, not bubbling, with `persisted` and a
  microtask checkpoint; the `PageTransitionEvent` constructor; `unload`
  listeners block the cache and removing them unblocks it.
- `crates/rustic-cli/tests/view.rs` (real window, HTTP fixture server):
  back restores the frozen page with one server request, `pageshow`
  persisted and timers frozen while away and running after;
  an `unload` listener or `Cache-Control: no-store` keeps the page out
  and back loads it again. `src/view.rs` unit test: the cache is keyed
  by tab and entry and bounded.

## Revisit when

- Layout-informed viewport detection is cheap enough to run before
  first paint, or
- a page corpus shows a preload skipped by the exactness rules mattering
  (TD-288), or
- a broker navigation-response cache makes speculation-rules prefetch
  possible (TD-289).
