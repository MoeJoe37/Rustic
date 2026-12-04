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
