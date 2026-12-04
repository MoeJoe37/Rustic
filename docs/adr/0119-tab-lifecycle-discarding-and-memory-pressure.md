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
