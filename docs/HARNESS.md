# Browser harness

The harness is everything that makes the Rustic engine a browser: windows
and tabs, the address field, settings, history, bookmarks, downloads,
permissions, Shields, internal pages, keyboard commands, theming and the
accessibility of all of it. This document is its architecture and its
M13 plan. [ADR 0095](adr/0095-browser-harness-crate.md) records the crate
boundary; [ADR 0074](adr/0074-browser-shell-and-native-hosts.md) the M8
shell it grows out of.

## Live workspace controls

The five workspace buttons select a set of tabs within one window. They
share the profile and its cookies, storage and permissions. A workspace
is a way of organizing tabs and provides no security isolation. The three
essential shortcuts are global. User-pinned tabs stay in their workspace.

| Action | Pointer | Keyboard |
| --- | --- | --- |
| Switch workspace | Choose a badge, or cycle with the narrow badge | Ctrl+Shift+1 through 5 |
| Switch tab | Click a row | Ctrl+Tab, Ctrl+Shift+Tab or Ctrl+1 through 9 |
| Move tab | Drag onto a peer with the same pin state | Ctrl+Shift+Up or Down |
| Close | Middle-click a row | Ctrl+W |
| Reopen a closed page | | Ctrl+Shift+T |
| Reveal more tabs | Scroll over the sidebar | Switch to the tab to reveal it |

Use Command for the workspace and reorder shortcuts on macOS. A first
visit to an empty workspace creates a blank tab if capacity permits.
Closing its last tab returns to a remaining tab. Workspace selection
uses the live tab ID. Session files store membership, order, selected
rows and collapse state, with fresh IDs allocated on restore. Old files
without workspace flags open in Personal. The tab search can cross
workspaces. The horizontal strip still mirrors the current workspace.

The sidebar caches its surface by visible rows, state, theme, viewport and
scale. Its accessible controls use window bounds. A page's accessibility
root is offset by both the toolbar height and the sidebar width.

Status 2026-11-28: HAR-01 is done. The `rustic-harness` crate exists with
the design tokens, the settings schema, the keymap and address-field
interpretation (§13). The M8 browser model (`rustic-cli/src/browser.rs`)
and trusted strip (`chrome.rs`) still drive `rustic view`; HAR-02 moves
them onto the harness.

## 1. Scope

The [architecture](ARCHITECTURE.md#1-mission-and-constraints) splits
responsibilities: the engine interprets documents and runs web code;
browser chrome owns tabs, address entry, profiles, permission UI,
downloads and OS integration, and is never controlled by page DOM or CSS.
The harness is that chrome's *application model and design*. Three
crates share the work:

| Crate | Owns | Must not |
| --- | --- | --- |
| `rustic-harness` (new) | What the browser is: state, rules, settings, commands, tokens, internal-page content. Pure functions and state machines | Depend on any other workspace crate or external crate; open files, windows or sockets; parse HTML; run page code |
| `rustic-shell` | The platform window: event loop, surfaces, input/IME, AccessKit transport | Know about tabs, settings or browser policy |
| `rustic-cli` (broker) | Integration: platform input → harness chords and intents, harness effects → engine, network, storage and renderer processes; draws the strip from harness view models | Hold browser rules of its own once HAR-02 lands; let a renderer report anything the harness shows as trusted |

The harness is not an embedding API ([`release.embedding`](ROADMAP.md#13-m10--embedding-releases-and-maintenance)
is M10's), not a UI toolkit and not a web-page chrome: ADR 0074 already
rejected drawing the strip with a scriptable page.

## 2. Principles

1. **The strip is the line of trust.** Everything above the boundary line
   is drawn by the broker from harness state. A page cannot draw there,
   cover it, focus it, or learn what it shows. Prompts that speak for the
   browser (permissions, downloads, HTTPS-only) hang from the strip, never
   float over page content where a page could imitate them.
2. **Private by default.** Nothing the user types leaves the device until
   they choose otherwise: remote search suggestions are off, there is no
   telemetry, crash reports are written locally and sent only by the user.
   Defaults follow [PRODUCT.md](PRODUCT.md)'s Brave-comparable goals.
3. **Keyboard first, assistive technology always.** Every command has a
   default chord on every platform (a test enforces it), every region is
   reachable with F6, and every control has an accessible name and role in
   the AccessKit tree before it ships.
4. **Native feel, one identity.** Platform fonts, platform shortcut
   conventions and platform window controls; one Rustic palette and
   spacing system across all three desktops.
5. **Model without I/O.** The harness decides; the broker does. Every
   harness operation is `state + intent → state + effects`, so it is
   tested without a window, a network or a disk, and replayed in fuzzing.
6. **Damage is recoverable.** Persisted harness state is versioned text
   written atomically through `rustic-storage`. Loading never fails:
   damaged entries fall back to defaults and are reported, never trusted.
7. **Failure gives direction.** Error states say what happened and what to
   do, in the browser's voice, without apology or vagueness.

## 3. Structure and data flow

```mermaid
flowchart LR
    subgraph OS[Platform]
        W[winit window\nkeys, IME, pointer]
        AT[Screen reader]
    end
    subgraph Broker[Broker process]
        SH[rustic-shell\nInput, Lifecycle]
        CLI[rustic-cli\nintegration]
        H[rustic-harness\nmodel + rules]
        ST[rustic-storage\nprofile files]
    end
    R[Renderer processes\none per page]
    N[Network process]
    W -->|platform events| SH
    SH -->|Input| CLI
    CLI -->|Chord / Intent| H
    H -->|state + Effects| CLI
    CLI -->|navigate, frame asks, input| R
    R -->|frames, a11y tree, editing box| CLI
    CLI -->|exchanges| N
    CLI -->|bytes| ST
    ST -->|bytes| CLI
    CLI -->|strip view model drawn by broker| SH
    SH -->|AccessKit tree| AT
```

The dependency graph points one way: `rustic-cli` depends on
`rustic-harness`, `rustic-shell` and the engine crates. `rustic-harness`
depends on nothing. Keeping it std-only means the harness compiles for
every target in the [platform matrix](PLATFORMS.md), including the
Android and iOS cross-checks, with no window stack; the M14 mobile hosts
reuse it unchanged.

**One turn of the loop.** A key press arrives in `rustic-shell` as
`Input::Key`. The broker converts it to a harness `keymap::Chord`. If a
page field has focus and the chord is not [reserved](#6-commands-and-keyboard),
the key goes to the page. Otherwise the harness keymap names a `Command`.
The harness applies it to its state (for example a new tab entry) and
returns effects (start a page, draw the strip, write the session). The
broker carries out the effects and reports their outcomes back as intents
("load committed with URL X", "download finished"). Renderer reports are
never taken at their word: the committed URL comes from the broker's own
navigation (`broker::committed_url`), as it does today.

**Processes.** The harness runs in the broker process, the only one with
the user's authority. Internal pages (§8.12) are trusted documents the
broker renders without scripts, as the M8 error and new-tab pages are.
Extension popups and options pages are extension pages in their own
renderer ([EXTENSIONS.md](EXTENSIONS.md)) and are anchored to the strip.

## 4. Visual design system

`rustic_harness::tokens` holds every colour and size; drawing code asks for
roles, never hex values.

**Identity: verdigris on mineral.** Rust's metal, cared for, turns
verdigris. The chrome is cool grey-green mineral with a patina accent.
Rust orange is deliberately absent: warm red means danger and nothing
else, so it keeps its force on "Not secure" and dangerous downloads.

| Role | Light | Dark | High contrast | Used for |
| --- | --- | --- | --- | --- |
| Surface | `#F3F5F4` | `#1B1F21` | `#000000` | Strip and panel background |
| Raised | `#FFFFFF` | `#262B2E` | `#000000` | Active tab, address field, menus, prompts |
| Sunken | `#E3E8E6` | `#131618` | `#000000` | Inactive tabs, wells |
| Ink | `#1C2124` | `#E6EAE8` | `#FFFFFF` | Primary text, icons |
| Ink muted | `#4F585D` | `#A6AFAC` | `#D6D6D6` | Path after the host, inactive titles |
| Accent (verdigris) | `#2F6F66` | `#73BDB1` | `#7FE0D2` | Active tab mark, primary buttons, links |
| Accent ink | `#FFFFFF` | `#0E1A18` | `#000000` | Text on accent |
| Boundary | `#6B7A75` | `#7C8A86` | `#FFFFFF` | The line of trust under the strip |
| Focus | `#1D5C8F` | `#8CC4F2` | `#FFFF00` | Focus rings |
| Danger | `#B3261E` | `#F2B8B5` | `#FF9C94` | Not secure, dangerous files, destructive actions |
| Warning | `#7A4F00` | `#E8C06A` | `#FFD75E` | Mixed content, prompts needing attention |

`Theme::violations` checks every pair in every theme against WCAG 2.2:
text roles at least 4.5:1 on every surface (7:1 in high contrast), the
boundary and focus ring at least 3:1. The lowest light-theme pair is the
accent on sunken, 4.73:1. A theme that fails cannot be built
(`every_theme_meets_its_contrast_thresholds`). The theme follows the
`appearance.theme` setting. An OS high-contrast or increased-contrast mode
overrides a chosen light or dark theme (`tokens::resolve`), because it is
an accessibility need, not a preference.

**Type.** The chrome uses the platform UI face through the native font
path of ADR 0074 (Segoe UI Variable on Windows, SF Pro on macOS, the
fontconfig `system-ui` match on Linux). 13 px body, 12 px for crowded tab
titles and badges, 20 px internal-page headings. Tabular numerals for
zoom, download sizes and counts. Sentence case everywhere: no all-caps
labels.

**Space and shape.** A 4 px grid; every metric in `tokens::metrics` is a
multiple (tested). Tab row 36, toolbar 40, address field 32, buttons 32
square, minimum hit target 24 (WCAG 2.5.8), tabs 72–240 wide, pinned tabs
40. Controls have 8 px corners, floating surfaces 12 px. The boundary is
1 px. The strip is 77 px tall, 113 px with the find bar.

**The memorable element: the origin plate.** The address field shows the
*registrable domain* in Ink at medium weight, subdomains and path in Ink
muted, and nothing else. There is no lock icon: secure is the normal state
and says nothing. "Not secure" is a Danger word before the plate. While the
field is focused it shows the full URL for editing. Hosts are always shown
in their ASCII form when they mix scripts, as the M8 strip does, so
look-alike Unicode never reaches the plate.

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ ▣ Rustic docs  ×  │ ▢ Example        ×  │ ▢ Search…   ×  │  +        – ▢ ✕ │  tab row 36
├──────────────────────────────────────────────────────────────────────────┤
│  ‹  ›  ⟳   ┌───────────────────────────────────────────────┐  ◈  ⧉  ⤓  ≡  │  toolbar 40
│            │ docs.rustic.dev/handbook/harness               │              │
│            └───────────────────────────────────────────────┘              │
╞══════════════════════════════════════════════════════════════════════════╡  boundary
│                                                                          │
│                         page content (renderer)                          │
│                                                                          │
└──────────────────────────────────────────────────────────────────────────┘
  ◈ Shields (blocked count badge)   ⧉ extensions   ⤓ downloads   ≡ menu
```

Prompts hang from the plate, so their origin is always visibly the one in
the address field and a page cannot draw a convincing copy below the
boundary:

```text
│  ‹  ›  ⟳   │ maps.example                                     │  ◈  ≡   │
╞════════════╤════════════════════════════════════════════╤══════════════╡
│            │ maps.example wants to know your location   │              │
│            │  [ Block ]  [ Allow this time ]  [ Allow ] │  page dimmed │
│            └────────────────────────────────────────────┘              │
```

Buttons ignore clicks for 500 ms after a prompt appears (the existing
`INPUT_PROTECTION`), so a page cannot time a click onto them.

**Other window states.** A private window draws its strip in the dark
theme (a light-theme user sees the change at once; dark and high contrast
stay) and labels the tab row "Private". Using a whole checked theme keeps
every colour pair at its WCAG contrast, which mixing one dark surface into
the light palette would not. Fullscreen hides the strip and shows "Press Esc to
exit full screen" with the origin plate for four seconds. Esc is reserved
while fullscreen (§6). The side panel (bookmarks, history, reading list)
opens at 320 px on the inline-start side and never overlaps the boundary.

**Icons** are drawn as vector paths from a harness table (HAR-03), not an
icon font, so they scale with UI scale and recolour by role. The table
holds back, forward, reload, stop, close, new tab, Shields, extensions,
downloads, menu, bookmark, find and zoom. Each icon has a label used as
its accessible name and tooltip.

**Motion.** Only motion that answers an action: tab open/close (120 ms),
panel slide (150 ms), prompt drop (120 ms). Everything is opacity and
transform. With reduced motion (OS or `accessibility.reduced_motion`) every
duration is zero (`tokens::duration_ms`). Loading is shown by a thin
progress line on the boundary, not a spinner, and it is static under
reduced motion.

**Right-to-left.** With an RTL interface language the strip mirrors (tabs
run right to left, back points right), except media-style and directional
icons that must not flip. URLs keep left-to-right order inside the plate.

## 5. Settings

`rustic_harness::settings` is the only place a setting exists. Each
`Definition` gives a dotted key, section, kind (bool, choice, integer
range, bounded text), default, a sentence-case label and one plain help
sentence. A schema test checks that keys are unique, prefixed by their
section and in section order, that defaults are valid, and that choice
lists have no duplicates. Duplicated settings with two defaults
([TECH_DEBT.md](TECH_DEBT.md)'s "bad debt") are therefore impossible.

**Layers.** Effective value = policy, else user, else default. Policy
(`rustic-policy 1` files installed by an administrator; HAR-04 adds the
Windows registry, macOS profile and `/etc/rustic/policy` locations)
locks a key. The settings page shows it as "Managed by your organization",
and `Settings::set` refuses it. A user choice equal to the default is not
stored, so a changed default reaches everyone who never touched it.

**Format and recovery.** `rustic-settings 1` header, then `key = value`
lines. Text values cannot contain control characters or surrounding
spaces, so the format needs no escaping. Loading is total. A wrong header
gives defaults plus a recovery entry. A malformed line, unknown key,
invalid value or duplicate key is dropped, and its line number and reason
are reported. The broker shows a one-time "Some settings were reset" notice
listing them. Files go through `rustic-storage`'s checksummed atomic
writes in the profile directory.

**Sections and the first schema** (33 settings): appearance (theme,
interface size, bookmarks bar, home button), startup, search (engine,
remote suggestions off, local suggestions on), privacy (HTTPS-only on,
third-party cookies blocked, fingerprinting standard, Global Privacy
Control on, clear on exit), Shields (blocking level, block scripts),
permissions (camera, microphone, location ask; notifications quiet;
auto-revoke after 90 days), downloads, tabs (live pages 6, matching ADR
0074), accessibility (reduced motion, always show focus, minimum font size,
caret browsing), languages, advanced (GPU, developer tools).

**Settings page.** `rustic://settings` lists sections in schema order
with a search box (`settings::search`, every word must match key, section,
label or help). Each row is label, help, control and, if changed, a
"Reset" action. Validation messages come from `Invalid`'s `Display`. They
say what to do ("enter a number from 50 to 300"), and appear next to the
control.

## 6. Commands and keyboard

`rustic_harness::keymap` defines 32 commands (31 plus `SelectTab(0..9)`),
chords independent of winit, per-platform defaults and user overrides.

- **Primary modifier:** Cmd on macOS, Ctrl elsewhere. Defaults keep
  every M8 shortcut of `browser.rs` (a test lists them), then add reopen
  closed tab, tab search, windows, private window, hard reload, bookmarks,
  history, downloads, settings, developer tools, view source, fullscreen,
  print and save. macOS uses its conventions (Cmd+Y history, Option+Cmd+I
  developer tools, Ctrl+Cmd+F fullscreen).
- **Reserved chords** close or open tabs and windows, open a private
  window, quit, and on Windows/Linux Alt+F4. A page never receives them,
  even through Keyboard Lock, and they cannot be rebound to another
  command or unbound. This is what stops a page from trapping the user.
  Esc while fullscreen or while a prompt is open is handled by the broker
  before the page, for the same reason.
- **User overrides** are stored as `chord = command-id` lines, only where
  they differ from the defaults (`chord = none` removes one). Lines that do
  not parse or bind are skipped and reported. Binding a bare printable key
  is refused because it would stop typing.
- **Regions and F6.** F6 and Shift+F6 cycle focus: tab row → toolbar →
  bookmarks bar (if shown) → side panel (if open) → page. Within the tab
  row arrows move between tabs and Ctrl+Shift+Page Up/Down reorders them.
  Ctrl+L/F6 keep focusing the address field as in M8.
- **Menus** show each command's first chord using platform names
  (`Chord::label`: "Option+Cmd+I", "Super+L").

## 7. Address field

`rustic_harness::omnibox::interpret` decides what typed text means. It
classifies the text's shape only: the broker parses URLs with
`rustic-url`, checks local paths exist, and applies HTTPS-only.

1. Tabs and line breaks are removed (as the URL parser does), so pasted
   multi-line URLs work; surrounding spaces are trimmed.
2. A leading `?` forces a search.
3. `rustic:` opens an internal page (`rustic://settings/privacy` opens the
   privacy section). Unknown names are refused with a message.
4. Drive (`C:\`), UNC (`\\server`), absolute (`/`) and home (`~/`) paths
   are local paths. If the path doesn't exist, the broker searches the text.
5. `javascript:` and `data:` are refused, also after removing pasted line
   breaks: typed script URLs are a self-XSS vector and top-level `data:`
   navigation is blocked.
6. A host with optional port and path gets `https://`. Loopback
   (`localhost`, `*.localhost`) and IP literals get `http://`; HTTPS-only
   still upgrades or interstitials them. A host needs at least two labels
   with an alphabetic or IDN top-level label, or a port. `intranet` alone is
   a search, `intranet:8080` a host.
7. `scheme://…` URLs and `about:`, `mailto:`, `tel:`, `view-source:`
   navigate as typed.
8. Everything else is a search. That includes text with a space, an `@`
   (an email address, or a userinfo spoof), or a `word:rest` without `//`.

**Search engines.** A built-in table (DuckDuckGo, Brave Search,
Startpage, Mojeek, Ecosia, Google, Bing) whose keys are exactly the
`search.engine` choices (tested in both directions). First run asks the
user to choose, with DuckDuckGo preselected. Queries are
`application/x-www-form-urlencoded` into the engine's template.

**Suggestions (HAR-06).** Providers run in order of cost: open tabs,
bookmarks, history (frecency: visit count weighted by recency buckets,
typed visits counted double), then the search engine's suggestion
endpoint only when `search.remote_suggestions` is on. Local providers
answer within the keystroke (budget 2 ms for 10 000 history entries).
Remote suggestions are cancelled by the next keystroke and never block
the dropdown. Inline completion completes only hosts the user has typed
before, never a history path, so a visited URL cannot hijack a short
typed host.

## 8. Features

Each feature names the harness model that owns it, what it persists, and
the effects it asks of the broker. Every model is a state machine in
`rustic-harness` with its own tests; the broker only executes effects.

### 8.1 Windows, tabs and sessions

Model: `Session { windows: [Window { tabs, active, private }], closed }`.
Tabs carry their session history (50 entries, as in M8), load state, zoom,
pinned, muted, group (named, coloured from the accent family) and live or
discarded. The newest 25 closed tabs and their windows are kept for reopen
closed tab. Tab search (Ctrl+Shift+A) searches titles and URLs of open
tabs, closed tabs and history. Effects: start or discard a live page
(ADR 0074's limit of live pages becomes `tabs.live_pages`), focus,
close window. Persisted as `session` after every committed navigation and
tab change, coalesced to at most one write per second, with the previous
copy kept. After a crash, startup offers "Restore tabs" instead of
silently reopening pages that might have crashed the browser.

### 8.2 Navigation

The M8 rules stay: generations drop stale results, stop cancels, the
committed URL comes from the broker. HAR-02 moves the tab entry model of
`browser.rs` (`Tab`, `Entry`, `Load`, `Find`, `LineEdit`) into the harness
without behaviour change, and the `view.rs` window tests keep passing
unchanged as the evidence.

### 8.3 History

Model: visits (URL, title, time, transition: typed, link, reload,
redirect) and per-URL aggregates for frecency. Private windows record
nothing. Clear browsing data takes a time range (last hour, day, week, all)
and kinds (history, cookies and site data, cache, downloads list,
permissions). The broker applies the non-history kinds through
`rustic-net` and `rustic-storage`. The history page groups by day, searches
locally and deletes single visits.

### 8.4 Bookmarks

Model: a tree of folders and bookmarks with stable IDs, a bar folder and an
other-bookmarks folder. Moves are validated before change (no cycles), as
the DOM's tree mutations are. Import and export use the Netscape bookmark
HTML format that every browser reads. Import parses with `rustic-html` in
the broker and hands the harness a flat list, so the harness never parses
HTML.

### 8.5 Downloads

Model: `Requested → InProgress { received, total } → Complete | Failed |
Cancelled`, with paused and resumable states when the server supports
ranges. Dangerous types (executables, scripts, installers; a harness
table per platform) need an explicit "Keep" from the downloads panel.
The broker marks completed files the platform's way (Windows Mark of the
Web, macOS `com.apple.quarantine`, Linux `user.xdg.origin.url`). The M7
brokered download path remains the only writer; the harness decides the
file name (sanitized, de-duplicated) and the folder (`downloads.*`).

### 8.6 Permissions and site information

Model: per-site decisions (allow, block, allow this time) with last-use
time for auto-revoke, the embargo after three dismissals and the
one-prompt-at-a-time queue. These rules come from `chrome.rs` and move
into the harness in HAR-05. Prompts are anchored to the origin plate
(§4). Clicking the plate opens site information: connection state,
certificate summary, cookies and site data in use, permissions with
per-site controls, Shields state.

### 8.7 Shields

The surface of the uBO port ([EXTENSIONS.md](EXTENSIONS.md),
`filtering.*` capabilities): a toolbar button with the blocked count for
the page, a panel with per-site blocking level, script blocking,
fingerprinting level and "Shields down for this site". `rustic://shields`
lists filter lists, their update state and per-site overrides. The
harness holds the per-site overrides and counts; the filter engine stays
in the filtering crates.

### 8.8 Privacy

Private windows use an ephemeral `rustic-storage` profile per private
session, record no history, keep no downloads list and drop everything
when their last window closes. HTTPS-only shows a trusted interstitial
("This site doesn't support a secure connection") with "Continue to site"
for this visit. Clear-on-exit runs the clear-data effects before the
profile closes.

### 8.9 Profiles

A profile picker at startup when more than one profile exists. Each
profile has its own lock (M6's `ProfileLock`), settings, keymap, session,
history, bookmarks and permissions. Profiles are separate data, not
separate security boundaries; site isolation still applies inside each.

### 8.10 Page tools

Find (M8 behaviour; the find bar row from tokens), zoom per site with
Ctrl+0 reset, view source (a trusted internal rendering of the fetched
bytes, never re-fetched), print and save page (broker effects), reader
mode (HAR-10: a harness article extractor over the renderer's
accessibility tree, rendered as an internal page), developer tools
(`rustic-devtools`, gated by `advanced.devtools`; remote debugging stays
off).

### 8.11 Extensions UI

Toolbar actions with badges, popups anchored to their button, options pages
in a tab, an extensions menu (⧉) to pin actions, and `rustic://extensions`
to enable, disable, inspect permissions and remove. Popups render in the
extension's renderer. The harness owns only the toolbar order, pins and
badges.

### 8.12 Internal pages

`rustic://newtab`, `settings`, `history`, `bookmarks`, `downloads`,
`extensions`, `shields`, `about` (`omnibox::InternalPage`). The harness
produces each page as an HTML+CSS string from its state and the tokens.
Every untrusted string (titles, URLs, file names) is escaped. The broker
renders it with scripts off, as M8's trusted new-tab and error pages are
rendered. Interaction is by hit testing: controls are forms and links
whose targets the broker maps back to harness intents. There is no
privileged JavaScript, so there is no privileged script API to attack.
Web content cannot navigate, frame, fetch or open a `rustic:` URL; only
the address field, the menus and other internal pages can.

### 8.13 Fullscreen, notifications and other OS integration

Fullscreen (see §4), system notifications through the platform center for
sites the user allowed, default-browser registration and protocol
handlers (HAR-11), jump lists or dock menus with new window and new
private window.

### 8.14 Updates and crash reports

The updater surface for `security.updates` (M10): "Restart to update" in
the menu, never a forced restart with unsaved form data. Crash reports are
written to the profile; the user can review and send them. Nothing is sent
automatically.

### 8.15 Accessibility

The strip and internal pages publish their own AccessKit nodes beside the
page tree of ADR 0073: tab list and tabs (selected, closable), toolbar
buttons with names from the icon table, the address field as a combobox
with its suggestion listbox, prompts as alert dialogs that take focus and
return it. Focus rings use the Focus role at 2 px with a 2 px offset and
show for keyboard focus (or always, by setting). UI scale 50–300% scales
the whole strip; page zoom is separate.

### 8.16 Languages

Strings live in per-language message tables in the harness
(`key = text` files embedded at build time, English complete first).
Plurals use CLDR plural categories. Numbers, dates and sizes are
formatted with the `rustic-js` Intl data through the broker, so the
harness stays std-only. The interface language follows the OS unless
`languages.interface` names one; RTL languages mirror the strip.

## 9. Persistence

All files live in the profile directory and are written through
`rustic-storage` (versioned, checksummed, atomic, quarantined on damage).
The harness only produces and consumes text.

| File | Owner | Written |
| --- | --- | --- |
| `settings` | `settings::Settings::to_text` | On change |
| `keymap` | `keymap::Keymap::overrides_text` | On change |
| `session` | session model (HAR-02) | Coalesced, ≤ 1/s |
| `history` | history store (HAR-06) | Batched every 5 s and at exit |
| `bookmarks` | bookmark tree (HAR-07) | On change |
| `permissions` | site decisions (HAR-05) | On change |
| `downloads` | downloads list (HAR-08) | On state change |

Private profiles write none of these.

## 10. Security of the harness

- Only the broker draws the strip; renderers never report what it shows.
- Hosts in the plate are ASCII when scripts are mixed. The registrable
  domain is computed with the vendored Public Suffix List (ADR 0054) and
  passed in.
- Prompts are anchored, input-protected, queue one at a time, die with
  their document, and name the origin that asked.
- Reserved chords and Esc-while-fullscreen never reach a page.
- `rustic:` pages have no script and cannot be reached from web content.
- `javascript:` and `data:` cannot be typed or pasted into the address
  field.
- Extension popups are clipped to their anchor and cannot cover the
  plate.
- Every harness parser (settings, policy, keymap overrides, session, the
  bookmark list) is total, bounded and fuzzed in `rustic-fuzz` (HAR-12).

## 11. Testing

| Layer | Evidence |
| --- | --- |
| Model | Unit tests per harness module. A model-based test for the session and tab state machines compares against a naive reference model under random intents |
| Design | Contrast for every theme, grid alignment, minimum target size, reduced motion (in `tokens` today) |
| Persistence | Round trips and line-by-line recovery for every file format |
| Parsers | `rustic-fuzz` targets for settings, policy, keymap and omnibox input |
| Integration | `crates/rustic-cli/tests/view.rs` window scripts: every M8 test stays green across HAR-02, then new scripts for each feature |
| Pixels | Strip reftests per theme and platform at 1×, 1.5× and 2× scale (HAR-03) |
| Accessibility | AccessKit tree snapshots for the strip, prompts and internal pages; keyboard-only scripts that reach every command |

## 12. Budgets

| Path | Budget |
| --- | --- |
| Address classification per keystroke | < 50 µs for 2 KiB input (linear) |
| Local suggestions, 10 000 history entries | < 2 ms |
| Strip redraw after a state change | < 4 ms at 2× on the reference laptop |
| Cold start to first strip frame | < 150 ms before any page loads |
| Harness memory, 100 tabs, 10 000 history entries | < 8 MiB |

These join the [performance gates](PERFORMANCE.md) when their benchmarks
land (HAR-13).

## 13. M13 plan

Tasks run in order unless marked parallel. Each one ends with its tests,
the ledger entry and this document updated.

| Task | Scope | Completion test | Depends on |
| --- | --- | --- | --- |
| **HAR-01** | `rustic-harness` crate: tokens, settings schema and layers, keymap, address interpretation | Unit tests in the crate (32), workspace gates | — |
| **HAR-02** | Move `browser.rs`'s tab, entry, load, find and line-edit model and the shortcut table onto the harness; the broker translates `rustic_shell::Input` to harness chords. Done 2026-12-04: `rustic_harness::session` (history, load, find, line edit, zoom); shortcuts are the harness keymap's defaults | Every `view.rs` and `browser.rs` test passes unchanged; `browser.rs` keeps only integration | HAR-01 |
| **HAR-03** | Strip drawn from tokens: themes, icons table, origin plate, progress line, RTL mirroring, UI scale. Done 2026-12-04: `chrome::document_in` lays out from `tokens::metrics` (36 + 40 + 1 px), colours from theme roles, `rustic_harness::icons` vector icons, origin plate with the PSL registrable domain, prompts hung from the plate, mirrored layout for RTL, `RUSTIC_UI_SCALE`; limits TD-298 | Strip reftests per theme and scale; contrast tests | HAR-02 |
| **HAR-04** | Settings in the profile, the policy locations, `rustic://settings` page with search and reset. Done 2026-12-04: `settings` profile record, policy from `RUSTIC_POLICY_FILE`, `/etc/rustic/policy`, `/Library/Application Support/Rustic/policy` or `%ProgramData%\\Rustic\\policy`, broker-drawn `settings_page` (switches, steppers, text fields, search, Reset, managed rows); theme and interface size take effect; limits TD-299 | Window script changes a setting, restarts, sees it; managed key shown locked | HAR-03 |
| **HAR-05** | Permissions model out of `chrome.rs`, anchored prompts, site information panel, auto-revoke. Done 2026-12-04: `rustic_harness::permissions` (rules from settings, embargo, input protection, `auto_revoke`, `rustic-permissions 1` text kept in the profile), prompts and the site panel hang from the plate, the site button opens it and Reset forgets a decision | Existing prompt tests plus anchoring, embargo and revoke tests | HAR-03 |
| **HAR-06** | History store, frecency, suggestions dropdown, inline completion, clear browsing data. Done 2026-12-04: `rustic_harness::history` (frecency buckets, word and host-prefix matching, inline completion, `rustic-history 1` in the profile), suggestions hanging from the plate with arrow-key selection, `rustic://history` with remove and "Clear browsing data"; limits TD-300 | Suggestion ranking fixtures; 2 ms budget test | HAR-04 |
| **HAR-07** | Bookmarks tree, bar, manager page, Netscape HTML import and export. Done 2026-12-04: `rustic_harness::bookmarks` (bar and other roots, folders, cycle-safe moves, lenient total Netscape parser, export), the star on the plate and Ctrl/Cmd+D, the bar under the toolbar when `appearance.bookmarks_bar` is on, `rustic://bookmarks` with remove and file import/export; the profile keeps the Netscape file | Round trip with exported files from other browsers (fixtures) | HAR-04 |
| **HAR-08** | Downloads panel and page, dangerous types, platform quarantine marks. Done 2026-12-04: `rustic_harness::downloads` (list, dangerous extensions), the toolbar downloads button and its panel, `rustic://downloads`, and the Mark of the Web (`Zone.Identifier`), `com.apple.quarantine` or `user.xdg.origin.url` on every saved file (`quarantine.rs`, no `unsafe`); limits TD-301 | Window scripts per platform; mark present on the file | HAR-04 |
| **HAR-09** | Sessions: windows, pinned tabs, groups, closed-tab stack, crash-safe restore, tab search; private windows. Done 2026-12-04: `SavedSession` (`rustic-session 1`) written after every change and restored when `startup.open` is `restore`, pinned tabs (Ctrl/Cmd+Alt+P), reopen closed tab (Ctrl/Cmd+Shift+T, 25 kept), tab search (Ctrl/Cmd+Shift+A) in the address field, group colour bars, private windows as their own process with a dark strip and nothing written; limits TD-302 | Kill-and-restart restores the session; private window writes nothing | HAR-02 |
| **HAR-10** | Page tools: per-site zoom, view source, reader mode, print and save. Done 2026-12-04: `SiteZoom` (`rustic-zoom 1`) applied on commit, `view-source:` and `reader:` pages drawn by the broker (`reader.rs`: article scoring, serif reading column; numbered source), source from files or the hidden `rustic page-source` child with the window's grants, Ctrl/Cmd+P prints to PDF and Ctrl/Cmd+S saves the source into the download folder; limits TD-303 | Reader fixtures from the site corpus | HAR-03 |
| **HAR-11** | Shields panel and page, extensions toolbar and page, fullscreen, notifications, default browser and protocol handlers. Done 2026-12-04: Shields button with the engine's blocked count, a panel that turns Shields down per site (trusted sites) and `rustic://shields`; extensions button, panel (actions run) and `rustic://extensions`; F11 / Ctrl+Cmd+F full screen with the 4 s exit notice and Esc; "Make default browser" (Linux desktop entry for `http(s)` + `xdg-settings`, Windows and macOS default-apps settings); toolbar extras give way below a 160 px plate; limits TD-304 | Per-feature window scripts; uBO port counts match the filtering engine | HAR-05, `filtering.*`, `extensions.*` |
| **HAR-12** | Languages (message tables, plurals, RTL) and fuzz targets for every harness parser. Done 2026-12-04: `rustic_harness::i18n` (English, German, Arabic, Hebrew tables with English fallback, CLDR plural categories, direction), the strip's own words translated and mirrored for Arabic and Hebrew (`languages.interface` or the locale), `harness-parsers` fuzz target (settings, policy, keymap overrides, address input, history, bookmarks, session, permissions, downloads, zoom; fixed-point round trips) in CI's smoke run (every target), which found and fixed three round-trip bugs; limits TD-305 | RTL strip reftest; fuzz corpora in CI | HAR-03 |
| HAR-13 | Budgets of §12 as benchmarks in the performance harness. Started 2026-12-04: `rustic-cli/examples/harness_bench.rs` measures all five budgets (`--check` fails on a miss) and `tools/cross_engine_bench.py --harness` reports them per device. On the development machine: address 3.8 µs, suggestions 0.36 ms, start 20 ms and memory 2.8 MiB meet their budgets; the strip redraw took 13–22 ms against 4 ms and takes about 5.6 ms with damage repaint (`chrome::StripCache`, 2026-12-05; TD-306). Open: the Performance workflow must build and pass `harness_bench` (a workflow change), and the strip must meet its budget | Benchmarks recorded on reference devices | HAR-06, HAR-09 |
| HAR-14 | Harness acceptance: keyboard-only and screen-reader runs on Windows, macOS and Linux; review against [PRODUCT.md](PRODUCT.md). Started 2026-12-04: the strip is in the accessibility tree (a named toolbar before the page; assistive-technology clicks work), a keyboard-only window test, and the review [2026-12-04-har-14-harness-acceptance.md](reviews/2026-12-04-har-14-harness-acceptance.md). Open: the browser pages are not accessible yet, and no screen-reader run has been made | Review document; evidence for `release.complete` | All |

## 14. Decisions and open questions

- **Progress catalog** (decided 2026-11-28: it counts). The harness is the
  `harness` subsystem of catalog `engine-v5`, 2% of the engine, one
  capability per HAR task, `harness.acceptance` a mandatory gate
  ([PROGRESS.md](PROGRESS.md#engine-v5-browser-harness-2026-11-28)).
- **Default search engine** (decided 2026-11-28). DuckDuckGo: preselected in
  the first-run picker and the schema default.
- **Sync.** Not planned. Any sync would need end-to-end encryption and its
  own ADR.
- **Internal pages with scripts.** §8.12 keeps them script-free. If a page
  ever needs live updates beyond what a broker-driven re-render gives,
  that needs an ADR for a privileged renderer and its message channel.
