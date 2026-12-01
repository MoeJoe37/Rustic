# ADR 0102 — Rustic MV2 extensions and the Rustic Block content filter

Date: 2026-11-29
Status: Accepted for M9

## Context

M9 requires a Rustic-native Manifest V2 extension platform (EXT-01–10) and
a port of the uBlock Origin filtering model (BLK-01–08), both described in
[EXTENSIONS.md](../EXTENSIONS.md). Both change authority boundaries: code
from packages and filter lists runs next to pages, sees requests in the
network broker and can change what pages load. Neither may grant SOP, CORS
or CSP authority, and filter lists are hostile data.

## Decision

**Packages and identity.** Extensions ship as signed `RPKG` packages
(Ed25519 over a context string and every byte); the extension ID is derived
from the public key, so an update signed by another key is another
extension. Manifests are `manifest_version: 2` with a required `rustic`
section (API version, minimum host version); unknown fields warn,
unsupported ones are refused, and the CSP may only tighten
(`'self'`, hashes, `'wasm-unsafe-eval'`). Updates are signed records with a
digest, refused when not newer, revoked or widening permissions without
approval. Prompts are rendered by trusted browser UI from the verified
manifest.

**Execution.** Background pages are ordinary scripted documents with string
compilation disabled and a lifecycle that suspends idle event pages and
bounds restarts. Content scripts run in *isolated worlds*: a separate JS
agent and realm over the same document tree (`IsolatedWorld`), with GC
roots shared per agent so neither collection destroys a node the other
reaches. The runtime bridge (`api.js`) holds no authority; every API call is
a message the host checks against the extension's grants under a step
budget.

**Requests.** The fetcher consults one `RequestInterceptor` on every hop
before it is sent and on every response head. Verdicts are continue,
cancel (`BlockedByClient`), internal redirect (counted toward the redirect
limit and rechecked by the client and network policies), substitution with
a packaged body (delivered through the normal CORS and resource-policy
checks) and header replacement that cannot touch protected fields. An
`InterceptorChain` puts the built-in blocker first and extensions after it:
every member observes every hop, any cancel wins, otherwise the first
redirect or substitution wins. Extensions' `!Send` agents are reached from
the broker thread through a channel with a deadline; a timeout follows the
listener's declared failure policy.

**Rustic Block.** `rustic-block` is an original implementation of the
documented uBlock Origin syntax at a pinned upstream release (1.77.4,
107ff911), with a published feature matrix; no upstream code, list or
resource is copied. Static filters are decided by one function over the
set of matching filters; a reference matcher tests every filter and the
indexed matcher tests only filters whose token occurs in the URL, and
parity is tested on generated corpora. Dynamic rules, switches and trusted
sites override static filters. Cosmetic and procedural filters are parsed
in Rust into bounded plans and evaluated by a packaged script in an
isolated world; scriptlets and redirect resources are packaged and
reviewed, and list text can only name them (arguments are JSON data).
Lists are authenticated (pinned digest or maintainer key), compiled within
budgets, published as a new immutable generation in one step, and roll
back to the last known good version.

## Alternatives considered

Running extensions in the page's agent with membranes would share one heap
and make cross-world leaks a matter of discipline. Copying uBlock Origin's
JavaScript would import GPL code into the engine and keep its matcher in
JavaScript. Letting filter lists carry scriptlet code would make list
updates code updates.

## Consequences

Remaining host work is recorded as TD-236–241, TD-245–248 and TD-250:
media/WebSocket destinations, unported filter options, page-invisible
hiding, the strict-blocking page, remaining scriptlets, native panels,
streaming HTML and response filters, document attribution for
interceptors, world timers and scriptlet timing. Mobile acceptance is M14.
