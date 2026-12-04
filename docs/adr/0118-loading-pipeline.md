# ADR 0118 — Loading pipeline: preload scanner, request priorities, speculation rules and back/forward cache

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

## Revisit when

- Layout-informed viewport detection is cheap enough to run before
  first paint, or
- a page corpus shows a preload skipped by the exactness rules mattering
  (TD-288).
