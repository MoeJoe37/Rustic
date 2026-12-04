# ADR 0119 — Tab lifecycle: compact data, throttling, discarding and memory pressure

Date: 2026-12-04
Status: Accepted for M12 (PERF-10 `perf.memory`, PERF-11 `perf.energy`)

## Context

PERF-10 asks for compact DOM/style data, tab discarding and memory-pressure
handling on every platform; PERF-11 for timer coalescing, background
throttling, idle power and GPU power states
([ROADMAP §15](../ROADMAP.md)). Rustic's window keeps each recently shown
tab's page alive in its own renderer (ADR 0069, ADR 0074, TD-196), so the
cost of a background tab is a whole renderer: its DOM, styles, scripts and
timers. This record fixes how those costs are bounded.

## Decision

### 1. Compact data (measured first)

The `memory_workload` example (ten tabs, [PERFORMANCE](../PERFORMANCE.md#memory-and-energy-perf-10-perf-11))
showed that computed styles dominated: every specified and computed style
held 214 longhand values of 200 bytes. Styles now keep their values in
Arc-shared, copy-on-write groups of 16 longhands (inherited groups first),
shared with the parent, the specified style, the initial values or a small
per-thread sharing cache ([CSS](../CSS.md#shared-value-groups-perf-10-adr-0119)).
DOM nodes shrink through a packed `NodeId`, interned well-known names and
boxed rare element data ([DOM](../DOM.md#compact-node-representation-perf-10-adr-0119)).
Both changes are storage-local: every value reads back exactly, and every
dump test is unchanged.

### 2. Visibility and background throttling (PERF-11)

`ScriptedDocument::set_visibility` is HTML "update the visibility state":
`document.visibilityState`/`hidden` follow, and `visibilitychange` fires
at the document (bubbling, its own task with a microtask checkpoint). A
hidden document:

- gets no animation frames (`wants_animation_frame` is false), so
  `requestAnimationFrame` callbacks and CSS animations wait until shown;
- has every timer deadline aligned up to a whole second of the document
  clock (`TimerPolicy::background_alignment`), and after five minutes
  hidden, chained timers (nesting level above 5) to a whole minute;
- draws its timer tasks' measured CPU time from a budget refilling at 1%
  of wall time (at most 100 ms banked, at most 600 ms overdrawn); while
  overdrawn, none of its timers run.

HTML allows running a timer later than its timeout as long as timers of a
global with no larger timeout started earlier run first. Alignment is a
non-decreasing map and the queue orders by (aligned deadline, due time,
sequence), so that ordering and the nested-timer 4 ms clamp (applied before
alignment) are unchanged. Showing a document restores on-time deadlines and
refills its budget. Policy lives in `rustic_engine::TimerPolicy`
(`crates/rustic-engine/src/throttle.rs`).

### 3. Discard blockers

`ScriptedDocument::discard_blockers` reports what discarding would lose or
interrupt: a running realtime `AudioContext`, an open or connecting
WebSocket, or form input the user typed and has not submitted. A tab with
any blocker is never discarded.

### 4. The window host drives the lifecycle

`rustic view` keeps a live renderer per recently shown tab. The host tells
each live page whether it is shown with `PageInput::Lifecycle { hidden,
purge }` (answered by `Handled`): only the active tab's page of a shown
window is visible; switching tabs or minimizing the window hides the
others, and the renderer calls `ScriptedDocument::set_visibility`. Every
frame a page paints carries its discard blockers as `BLOCK_*` bits in
`Painted::blockers`; the decoder refuses unknown bits, and the bits can
only make the sending renderer's own tab harder to discard. When more
than six pages are live (ADR 0069), the least recently shown page that
nothing blocks goes first; a blocked page goes only when every candidate
is blocked.

### 5. Memory pressure

`rustic_base::PressureMonitor` turns the platform's signal into one level
(`Normal`, `Moderate`, `Critical`): Linux pressure stall information and
cgroup v2 `memory.events`, the macOS `kern.memorystatus_vm_pressure_level`,
Android `onTrimMemory` levels and the iOS memory warning (mapped by the
mobile hosts). The window host samples it at most every five seconds, and
only when its event loop runs anyway, so it adds no idle wakeups. A new
level sends `Lifecycle` with `PURGE_MODERATE` or `PURGE_CRITICAL` to every
background page, which empties its style sharing cache
(`rustic_style::purge_style_sharing_cache`); at critical it also collects
garbage at its next safe point (`ScriptedDocument::purge_memory`). While the level stays
critical, background pages that nothing blocks are discarded (their tabs
load again from their history entry when shown) and the back/forward cache
(ADR 0118) is emptied. `RUSTIC_TEST_MEMORY_PRESSURE=moderate|critical`
fixes the level for tests.

## Consequences

- A background tab costs a renderer whose timers wake at most once a
  second (once a minute for chained timers after five minutes) and run
  within a 1% CPU budget, and that paints nothing; under critical pressure
  it costs nothing unless it plays audio, holds a WebSocket or unsaved
  form input.
- Idle power follows from the same rules: a shown page that wants no
  animation frame and has no due timer asks for no frame, and the host
  draws only on damage. GPU power states are the platform's: the host
  never keeps the GPU busy for hidden or idle pages (TD-291).
- Not covered: discarded tabs keep only their history entry and scroll
  position, not DOM or form state, and pages cannot see that they were
  discarded (`document.wasDiscarded`, TD-290); hidden pages' workers,
  WebSockets and media are not throttled (TD-292); pressure purges only the style
  sharing cache and the JS heap (TD-293); the multi-tab resident
  set of `rustic view` is not yet measured on reference devices (TD-294);
  Windows reports no pressure and macOS is polled through `sysctl` (TD-295).
