# ADR 0110 — Default privacy defenses, anti-fingerprinting and `[SecureContext]` enforcement

Date: 2026-12-01
Status: Accepted for M10

## Context

Rustic's product target requires Brave-comparable privacy by default
([PRODUCT.md](../PRODUCT.md#brave-level-security-and-privacy-target),
`security.privacy`). By M9, Rustic had established `StorageKey` partitioning
across cookies, HTTP/2 and HTTP/3 pools, IndexedDB, Cache API, and Service
Workers (`ADR 0054`, `0098`, `0106`, `0107`, `0109`), as well as broker-enforced
Rustic Block content filtering (`ADR 0102`).

M10 closes the remaining default-on network, DOM, and fingerprinting privacy
surfaces while paying down `TD-263` (exposing `isSecureContext`, gating
`[SecureContext]` members, and unifying Service Worker loopback parsing onto
`rustic-url`).

## Decision

1. **Default-on network privacy policy (`rustic-net::privacy`):**
   - `PrivacyPolicy::default()` enables five protections out of the box:
     `strip_tracking_params`, `bounce_tracking_mitigation`,
     `global_privacy_control`, `cross_site_referrer_trimming`, and
     `farbling_enabled`. `PrivacyPolicy::disabled()` exists strictly for
     diagnostic or compatibility comparisons.
   - **Tracking parameter stripping**: `strip_tracking_parameters` strips 20
     well-known cross-site click/campaign query parameters (`fbclid`, `gclid`,
     `dclid`, `msclkid`, `mc_eid`, `yclid`, `igshid`, `mkt_tok`, `_hsenc`,
     `_hsmi`, `vero_id`, `oly_enc_id`, `oly_anon_id`, `rb_clickid`, `s_cid`,
     `wickedid`, `twclid`, `ttclid`, `gbraid`, `wbraid`; ASCII case-insensitive)
     from `http:`/`https:` URLs while preserving non-tracking parameters,
     parameter order, fragments, and URL validity. Non-HTTP(S) URLs are
     untouched.
   - **Bounce-tracking mitigation**: `BounceTracker` (PrivacyCG Bounce Tracking
     Mitigations) tracks bounded redirect chains (`MAX_REDIRECT_CHAIN_HOPS = 64`,
     `MAX_TRACKED_ORIGINS = 4096`), flags stateful intermediate origins lacking
     prior user interaction, exempts origins with `record_user_interaction`
     (canceling any pending flag on subsequent interaction), and yields origins
     due for ephemeral storage/cookie clearance after `DEFAULT_BOUNCE_GRACE_PERIOD`
     (1 hour).
   - **Global Privacy Control**: `apply_default_privacy_headers` emits
     `Sec-GPC: 1` without duplication (W3C Global Privacy Control §3).
   - **Cross-site referrer trimming**: `trim_cross_site_referrer` enforces
     `strict-origin-when-cross-origin` (W3C Referrer Policy §3, §8.3–§8.4):
     full path same-origin (without credentials or fragment), origin-only
     cross-origin, and stripped on HTTPS-to-HTTP downgrades.

2. **Deterministic anti-fingerprinting (`rustic-bindings::page::privacy`):**
   - **Canvas farbling**: `PrivacySettings::standard_privacy(session_seed, top_level_site)`
     derives a domain-separated SHA-256 per-session-per-site seed
     (`derive_site_farble_seed`) and applies deterministic sparse ±1 LSB RGBA
     perturbation (`farble_rgba`, leaving alpha and transparent pixels
     untouched) on canvas readback surfaces (`getImageData`, `toDataURL`,
     `toBlob`, `OffscreenCanvas.convertToBlob`). `PrivacySettings::default()`
     keeps `farbling: false` so pixel-exact unit and reftest harnesses remain
     deterministic without opt-out boilerplate; browser sessions opt into
     `standard_privacy`.
   - **Navigator surface reduction**: `Navigator.prototype` exposes
     `globalPrivacyControl` (`true` by default, W3C GPC §4), bucketed
     `hardwareConcurrency` (`4`) and `deviceMemory` (`4.0` GiB), and empty
     `plugins` (`PluginArray`) / `mimeTypes` (`MimeTypeArray`).

3. **`[SecureContext]` enforcement and URL-Standard loopback (`TD-263`):**
   - `window.isSecureContext` and `self.isSecureContext` (Window and Worker
     realms) are backed by `rustic_net::mixed_content::is_secure_context` (W3C
     Secure Contexts §3), with ancestor secure-context propagation via
     `page::set_document_url_with_parent`.
   - `[SecureContext]` members (`navigator.serviceWorker`, `navigator.storage`,
     `window.caches`) return `undefined` when a document URL is attached on an
     insecure context (preserving backwards compatibility for unit tests that
     do not attach a document URL).
   - `rustic-storage::sw` delegates URL, origin, and loopback parsing to
     `rustic_url::Url`, so all URL-Standard loopback forms (`http://127.1`,
     `http://127.0.1:8080`, `http://[0:0:0:0:0:0:0:1]:8000`,
     `http://localhost.`) are treated identically across networking and storage.

## Alternatives considered

- **Random (non-deterministic) canvas noise per call**: breaks legitimate web
  apps that compare consecutive readbacks within the same session and makes
  farbling trivially detectable by reading the same canvas twice.
  Per-session-per-site deterministic farbling defeats cross-site and
  cross-session linkability while remaining self-consistent within one site
  session.
- **Enabling farbling in `PrivacySettings::default()`**: would perturb
  pixel-exact canvas reftests and unit tests across the workspace. Keeping
  `PrivacyPolicy::default().farbling_enabled == true` for browser sessions while
  defaulting low-level binding test fixtures to `farbling: false` preserves
  reftest determinism without weakening browser defaults.
- **Keeping hand-rolled loopback parsing in `rustic-storage::sw`**: risked
  origin/secure-context divergence between `rustic-net` and `rustic-storage`
  (`TD-263`).

## Consequences

- Browser sessions ship with default-on tracking-parameter stripping,
  bounce-tracking clearance, `Sec-GPC: 1`, cross-site referrer trimming,
  canvas farbling, reduced navigator entropy, and spec-compliant
  `[SecureContext]` gating with zero new external dependencies and
  `#![forbid(unsafe_code)]`.
- `TD-263` is paid.
- Additional fingerprinting surfaces (WebGL, WebAudio, local font enumeration)
  will reuse `derive_site_farble_seed` when those APIs land in M11.

## Validation

- `crates/rustic-net/tests/privacy.rs`: default policy, 20-param stripping,
  bounce-tracker flagging/exemption/cancellation, `Sec-GPC: 1`, and referrer
  trimming.
- `crates/rustic-bindings/tests/privacy.rs`: deterministic bounded per-site
  canvas farbling, navigator GPC/bucketing/empty plugins, and `isSecureContext`
  gating matrix.
- `crates/rustic-storage/tests/cache_and_sw.rs`: URL-Standard loopback forms in
  Service Worker scope normalization.
- `crates/rustic-cli/tests/security_matrix.rs`: end-to-end M10 security &
  privacy matrix gate.

## Revisit trigger

Revisit when adding per-site user exception UI for Shields/privacy toggles in
the desktop shell, when extending farbling to WebGL/WebAudio/fonts in M11, or
when shipping cross-process bounce-tracker state persistence.
