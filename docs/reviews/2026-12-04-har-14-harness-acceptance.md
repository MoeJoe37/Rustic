# HAR-14 harness acceptance review (2026-12-04)

Scope: the browser harness of M13 (HAR-01 to HAR-13, [HARNESS.md](../HARNESS.md))
as it stands on `feature` after the HAR-02 to HAR-13 work of 2026-12-04.
HAR-14 asks for keyboard-only and screen-reader runs on Windows, macOS and
Linux and a review; this document is the review and records which of those
runs exist. It is not a sign-off: the screen-reader runs need people with
assistive technology on each platform.

## What was verified

| Area | Evidence | Result |
| --- | --- | --- |
| Keyboard only | `crates/rustic-cli/tests/view.rs` `the_browser_works_from_the_keyboard_alone`: find, zoom, settings, history, downloads, bookmarks, pin, reader mode, view source, closing and reopening a tab, tab search, full screen and Escape, all by shortcuts, in a real window | Passes on Linux locally; the same test runs on the Windows and macOS CI runners |
| Strip exposed to assistive technology | `rustic-shell` puts the strip in the AccessKit tree as a toolbar before the page (tabs with their selection, buttons, switches, text fields with values and the focused field); clicks from assistive technology reach the strip. Tests: `the_strip_is_a_toolbar_read_before_the_page`, `every_strip_control_is_named_for_assistive_technology` | Every control has a role and a non-empty name |
| Contrast | `every_theme_meets_its_contrast_thresholds` (all text pairs 4.5:1, 7:1 in high contrast; boundary and focus 3:1); private windows use the whole dark theme rather than mixing palettes | Passes |
| Minimum target size | Strip controls are at least 24 by 24 CSS pixels (`tokens::metrics::MIN_TARGET`, used by the strip layout) | Passes |
| Reduced motion | No strip animation; loading is a static progress line | Passes |
| Right to left | Arabic and Hebrew interfaces mirror the strip; addresses stay left to right (`an_arabic_interface_mirrors_the_strip_and_translates_it`, strip reftests per theme and scale in both directions) | Passes |
| Parsers | `harness-parsers` fuzz target over every harness file format and the address field; three round-trip bugs found and fixed | Clean over 10 million mutations on three seeds |
| Budgets | `harness_bench` (HAR-13) | Four of five budgets met; the strip redraw is over budget (TD-306) |

## What is not done

- **Screen-reader runs** with NVDA and Narrator (Windows), VoiceOver (macOS)
  and Orca (Linux): reading the strip, moving through tabs, editing the
  address, answering a permission prompt and using each panel. None has
  been run. The AccessKit tree is in place for them.
- **Browser pages** (`rustic://settings`, history, bookmarks, downloads,
  Shields, extensions, reader and source views) are drawn as trusted images
  and are not in the accessibility tree; their controls are reached by
  pointer only. This blocks acceptance (keyboard focus and screen-reader
  access to the pages are needed).
- The open debts of the harness: TD-298 (text fitting, appearance from the
  OS), TD-299 (policy sources), TD-300 (history titles), TD-301 (download
  folder and progress), TD-302 (one window per process), TD-303 (page tools
  fetch again), TD-304 (Shields persistence, extension popups,
  notifications), TD-305 (translation coverage), TD-306 (strip redraw
  budget, Performance workflow).

## Verdict

The harness meets its design, keyboard, contrast, direction and parser
requirements as tested here, but **HAR-14 is not accepted**: the browser
pages are not accessible, and no screen-reader run has been made on any
platform. `harness.acceptance` stays in progress.
