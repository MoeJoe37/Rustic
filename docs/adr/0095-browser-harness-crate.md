# ADR 0095 — A separate browser harness crate

Date: 2026-11-28
Status: Accepted for M13 (HAR-01 delivered; HAR-02 onward planned in [HARNESS.md](../HARNESS.md#13-m13-plan))

## Context

M13 ships the desktop engine 1.0. That means a complete browser around the
engine: settings, history, bookmarks, downloads, permissions, Shields,
sessions, internal pages, theming, keyboard commands and the accessibility
of all of them. The M8 shell ([ADR 0074](0074-browser-shell-and-native-hosts.md))
put the browser model in `rustic-cli` (`browser.rs`, `chrome.rs`) next to
the broker, network, loader and renderer entry points. There it depends on
`rustic_shell::Input` key types and shares a crate with process
management. Growing a full browser there would mix product rules with
process authority, tie the model to winit's input vocabulary, and make
the M14 mobile hosts copy or re-derive it.

## Decision

1. **New crate `rustic-harness`.** It holds the browser's application
   model: state, rules, settings, commands, design tokens and
   internal-page content. It is a workspace member with an empty
   `[dependencies]` table. It depends on `std` only: no workspace crate,
   no external crate.
2. **Direction.** `rustic-cli` (and later the mobile hosts) depend on
   `rustic-harness`; it depends on none of them. `rustic-shell` stays the
   platform window and never learns browser policy. The engine crates
   never depend on the harness.
3. **Decide, don't do.** Harness operations take state and an intent and
   return state and effects. The broker performs every effect (pages,
   network, files, OS calls) and reports outcomes back as intents. URLs
   are parsed, paths checked and files written by the caller. The harness
   produces and consumes text.
4. **First slice (HAR-01).** `tokens` (themes checked against WCAG 2.2
   contrast, the 4 px metrics grid, reduced motion), `settings` (one
   schema; default, user and policy layers; total line-by-line recovery),
   `keymap` (32 commands, per-platform defaults that keep every M8
   shortcut, reserved chords a page never receives), `omnibox` (address
   text → navigation, search, internal page, local path or refusal).
5. **Migration.** HAR-02 moves `browser.rs`'s model onto the harness with
   the `view.rs` window tests unchanged as evidence; until then the M8
   code keeps driving `rustic view` and the new crate is not yet wired
   in.

## Alternatives considered

- **Keep growing `rustic-cli`.** Rejected: product rules would sit next
  to process authority, and mobile hosts could not reuse them without
  pulling in the broker.
- **Put the model in `rustic-shell`.** Rejected: the shell is
  desktop-only (winit, softbuffer, AccessKit are target-gated), and ADR
  0074 deliberately keeps browser policy out of it.
- **Let the harness depend on `rustic-url` and `rustic-storage`.**
  Rejected for now. The harness only needs shape classification and text
  formats; the broker already holds both crates. A dependency can be added
  by revisiting this ADR when a concrete need outweighs the boundary.
- **An HTML/JS browser UI in a privileged renderer.** Rejected again (as
  in ADR 0074) for the strip. For internal pages see HARNESS.md §8.12:
  broker-rendered and script-free.

## Consequences

The browser's rules become testable without windows, processes or disk,
and compile on every target, including the mobile cross-checks. Until
HAR-02, two keymaps exist (`browser.rs::shortcut` and
`rustic_harness::keymap`). `defaults_keep_the_m8_browser_shortcuts` holds
them to the same answers for every M8 chord, so they cannot drift before
the old one is removed. Progress counts it as the `harness`
subsystem of catalog `engine-v5` (2% of the engine, one capability per HAR
task; [PROGRESS.md](../PROGRESS.md#engine-v5-browser-harness-2026-11-28)).

## Validation

`cargo test -p rustic-harness`: contrast of every theme, metrics on the
grid, settings schema consistency, validation, policy locks, recovery and
round trips, keymap defaults per platform, reserved chords, override
round trips, address interpretation including refusal of `javascript:` and
`data:`, loopback and IDN hosts, and the search-engine table matching the
`search.engine` choices. The manifest's empty dependency table is checked
by `tools/check_repository.py`'s dependency review (any external crate
would need an entry).

## Revisit

When HAR-02 lands (remove the M8 keymap), when the harness needs a
workspace or external dependency, when internal pages need script, or
when the M14 mobile hosts adopt it.
