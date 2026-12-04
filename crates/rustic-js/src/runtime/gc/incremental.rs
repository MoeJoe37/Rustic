//! Incremental major cycles and the collector's scheduler (ADR 0116).
//!
//! A major cycle starts with a minor collection (so the nursery is empty)
//! and a scan of the roots, then marks in bounded slices at later safe
//! points while script runs. Between slices the arena barrier logs every
//! cell that is allocated or changed; each slice first *shades* the logged
//! cells (marks them and queues them for a rescan) and then traces at
//! most its budget of values. That keeps the invariant the verifier
//! checks: no black (marked, scanned, unlogged) cell points to a white
//! (unmarked) one. Values that only live in registers are covered by the
//! atomic finish, which rescans the roots, shades the last logs, rescans
//! traced host states, drains the worklist with the ephemeron fixpoint and
//! fixes up weak references.
//!
//! The finish frees symbols, compiled code and shapes and rebuilds the
//! atom table at once (all small); the nursery arenas are swept lazily,
//! a bounded range of cells per step, with dead cells' storage released on
//! the background sweeper. Allocation during the lazy sweep uses only
//! slots the sweep already passed, or the end of the arena.

use super::sweeper::Garbage;
use super::{
    Gray, MarkState, Marker, Marks, NoHost, Roots, Tracer, bigint_footprint, fix_weak,
    fixed_footprint, next_threshold, object_footprint, recount_iterators, set_budget,
    string_footprint, sweep_atoms,
};
use crate::runtime::agent::Agent;
use crate::runtime::heap::{GcPauseKind, Heap, Track};
use crate::runtime::object::Closure;
use crate::runtime::value::{StringId, SymbolId, Value};

/// Allocation between minor collections.
pub(crate) const NURSERY_BYTES: u64 = 2 * 1024 * 1024;
/// Allocation between marking slices of a major cycle.
const SLICE_BYTES: u64 = 256 * 1024;
/// Allocation between lazy sweep steps.
const SWEEP_SLICE_BYTES: u64 = 128 * 1024;
/// Values a marking slice traces at least.
const MARK_SLICE_UNITS: usize = 40_000;
/// Cells a lazy sweep step visits.
const SWEEP_SLICE_CELLS: u32 = 32_768;
/// A cycle that has not converged after this many slices finishes.
const MAX_SLICES: u32 = 4096;
/// Stress mode: tiny slices so that marking spans many safe points.
const STRESS_MARK_UNITS: usize = 64;
const STRESS_SWEEP_CELLS: u32 = 256;
/// Stress mode: one major cycle per this many steps, minors otherwise.
const STRESS_MAJOR_EVERY: u64 = 8;

/// Where the incremental collector is.
#[derive(Default)]
pub(crate) enum Cycle {
    /// No major cycle: minor collections only.
    #[default]
    Idle,
    /// Marking in slices.
    Marking(Box<Marking>),
    /// Marking finished; the nursery arenas are being swept lazily.
    Sweeping(Box<Sweeping>),
}

impl std::fmt::Debug for Cycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Cycle::Idle => "Idle",
            Cycle::Marking(_) => "Marking",
            Cycle::Sweeping(_) => "Sweeping",
        })
    }
}

pub(crate) struct Marking {
    pub(crate) st: MarkState,
    slices: u32,
    /// The worklist ran dry: finish at the next step.
    ready: bool,
}

/// The lazily swept arenas, in sweep order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Swept {
    Objects = 0,
    Strings = 1,
    Envs = 2,
    Closures = 3,
    BigInts = 4,
}

const SWEPT: [Swept; 5] = [
    Swept::Objects,
    Swept::Strings,
    Swept::Envs,
    Swept::Closures,
    Swept::BigInts,
];

pub(crate) struct Sweeping {
    marks: Marks,
    cursor: [u32; 5],
    end: [u32; 5],
    /// Footprint of the live cells the sweep passed.
    live_seen: usize,
    /// Footprint outside the swept arenas at the finish.
    base: usize,
    /// Budget charged at the finish; charges since are added at the end.
    used_at_finish: usize,
}

impl Sweeping {
    /// Whether cell `index` of `arena` died in the last cycle and the lazy
    /// sweep has not freed it yet: it still occupies its slot but nothing
    /// may reach it.
    pub(crate) fn pending_dead(&self, arena: Swept, index: u32) -> bool {
        let k = arena as usize;
        let marks = match arena {
            Swept::Objects => &self.marks.objects,
            Swept::Strings => &self.marks.strings,
            Swept::Envs => &self.marks.envs,
            Swept::Closures => &self.marks.closures,
            Swept::BigInts => &self.marks.bigints,
        };
        index >= self.cursor[k] && index < self.end[k] && !marks.get(index)
    }
}

/// Every arena's barrier log, taken at once.
struct Logs {
    objects: Vec<u32>,
    envs: Vec<u32>,
    closures: Vec<u32>,
    codes: Vec<u32>,
    strings: Vec<u32>,
    symbols: Vec<u32>,
    bigints: Vec<u32>,
}

impl Logs {
    fn take(heap: &mut Heap) -> Self {
        Self {
            objects: heap.objects.take_log(),
            envs: heap.envs.take_log(),
            closures: heap.closures.take_log(),
            codes: heap.codes.take_log(),
            strings: heap.strings.take_log(),
            symbols: heap.symbols.take_log(),
            bigints: heap.bigints.take_log(),
        }
    }

    /// Shade every logged cell: mark it and queue it for a (re)scan. This
    /// is the incremental-update half of the barrier: a black cell that
    /// changed becomes gray again, and a cell allocated during the cycle
    /// is born marked.
    fn shade(&self, marker: &mut Marker<'_>) {
        let heap = marker.heap;
        for &index in &self.objects {
            if heap.objects.try_get(index).is_some() {
                marker.st.marks.objects.insert(index);
                marker.st.work.push(Gray::Object(index));
            }
        }
        for &index in &self.envs {
            if heap.envs.try_get(index).is_some() {
                marker.st.marks.envs.insert(index);
                marker.st.work.push(Gray::Env(index));
            }
        }
        for &index in &self.codes {
            if heap.codes.try_get(index).is_some() {
                marker.st.marks.codes.insert(index);
                marker.st.work.push(Gray::Code(index));
            }
        }
        for &index in &self.closures {
            if heap.closures.try_get(index).is_some() {
                marker.st.marks.closures.insert(index);
                marker.trace_closure(index);
            }
        }
        for &index in &self.strings {
            if heap.strings.try_get(index).is_some() {
                marker.string(StringId(index));
            }
        }
        for &index in &self.symbols {
            if heap.symbols.try_get(index).is_some() {
                marker.value(Value::symbol(SymbolId(index)));
            }
        }
        for &index in &self.bigints {
            if heap.bigints.try_get(index).is_some() {
                marker.st.marks.bigints.insert(index);
            }
        }
    }
}

/// Whether the heap is too close to its limit for increments: it is over
/// seven eighths full, or at the rate allocated since the last step two
/// more steps would exhaust it (a program allocating large buffers in a
/// small heap). Then the full collector runs instead.
pub(crate) fn pressed(heap: &Heap) -> bool {
    let since = heap.allocated_bytes().saturating_sub(heap.last_gc_alloc);
    let used = heap.bytes_used();
    let limit = heap.byte_limit();
    let headroom = limit.saturating_sub(used) as u64;
    heap.over_limit() || used >= limit / 8 * 7 || since.saturating_mul(2) >= headroom
}

/// Whether the generational collector wants a step at this safe point.
pub(crate) fn step_due(heap: &Heap) -> bool {
    let since = heap.allocated_bytes().saturating_sub(heap.last_gc_alloc);
    let pressed = pressed(heap);
    match &heap.cycle {
        Cycle::Idle => heap.bytes_used() >= heap.gc_threshold || since >= NURSERY_BYTES,
        Cycle::Marking(marking) => marking.ready || pressed || since >= SLICE_BYTES,
        Cycle::Sweeping(_) => pressed || since >= SWEEP_SLICE_BYTES,
    }
}

impl Heap {
    /// Drop an unfinished cycle for a full collection, which redoes its
    /// marks and sweeps every cell itself.
    pub(crate) fn abandon_cycle(&mut self) {
        if matches!(std::mem::take(&mut self.cycle), Cycle::Marking(_)) {
            self.reset_generations();
            self.set_track_all(if self.generational_active() {
                Track::Generational
            } else {
                Track::Off
            });
        }
    }

    /// Bring an unfinished cycle to rest without a collection: a lazy
    /// sweep runs to its end, marking is abandoned (its floating cells
    /// wait for the next collection).
    pub(crate) fn finish_cycle_now(&mut self) {
        match &self.cycle {
            Cycle::Idle => {}
            Cycle::Marking(_) => self.abandon_cycle(),
            Cycle::Sweeping(_) => while !self.sweep_slice(u32::MAX) {},
        }
    }

    /// Sweep up to `budget` cells of the lazily swept arenas. Returns
    /// whether the sweep is complete.
    pub(crate) fn sweep_slice(&mut self, budget: u32) -> bool {
        let Cycle::Sweeping(mut sw) = std::mem::take(&mut self.cycle) else {
            return true;
        };
        let mut left = budget;
        let mut garbage = Garbage::default();
        let mut freed = 0;
        let mut live = 0usize;
        for arena in SWEPT {
            let k = arena as usize;
            while left > 0 && sw.cursor[k] < sw.end[k] {
                let from = sw.cursor[k];
                let to = from.saturating_add(left).min(sw.end[k]);
                let marks = &sw.marks;
                freed += match arena {
                    Swept::Objects => self.objects.sweep_range(
                        from,
                        to,
                        &marks.objects,
                        |o| live += object_footprint(o),
                        |_, o| garbage.object(o),
                    ),
                    Swept::Strings => {
                        let ropes = &mut self.ropes;
                        self.strings.sweep_range(
                            from,
                            to,
                            &marks.strings,
                            |s| live += string_footprint(s),
                            |index, s| {
                                ropes.remove(&index);
                                garbage.string(s);
                            },
                        )
                    }
                    Swept::Envs => self.envs.sweep_range(
                        from,
                        to,
                        &marks.envs,
                        |e| live += e.footprint(),
                        |_, _| {},
                    ),
                    Swept::Closures => self.closures.sweep_range(
                        from,
                        to,
                        &marks.closures,
                        |_| live += std::mem::size_of::<Closure>(),
                        |_, _| {},
                    ),
                    Swept::BigInts => self.bigints.sweep_range(
                        from,
                        to,
                        &marks.bigints,
                        |b| live += bigint_footprint(b),
                        |_, b| garbage.bigint(b),
                    ),
                };
                left -= to - from;
                sw.cursor[k] = to;
            }
        }
        sw.live_seen += live;
        if freed > 0 {
            // Freed indices can be reused: what inline caches learned
            // about object ids holds no longer.
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
        self.background_freed = self
            .background_freed
            .saturating_add(garbage.dispose() as u64);
        if SWEPT
            .iter()
            .any(|&a| sw.cursor[a as usize] < sw.end[a as usize])
        {
            self.cycle = Cycle::Sweeping(sw);
            return false;
        }
        self.objects.end_lazy_sweep();
        self.strings.end_lazy_sweep();
        self.envs.end_lazy_sweep();
        self.closures.end_lazy_sweep();
        self.bigints.end_lazy_sweep();
        // Ropes that were flattened no longer need their halves.
        let strings = &self.strings;
        self.ropes.retain(|&index, _| {
            strings
                .try_get(index)
                .is_some_and(|cell| cell.get().is_none())
        });
        if self.ropes.capacity() > 2 * self.ropes.len() + 64 {
            self.ropes.shrink_to_fit();
        }
        // The live footprint as of the finish, plus what was charged (and
        // released by minor collections) since: estimates since the finish
        // are settled by the next major cycle.
        let used = self.budget.used();
        let target = (sw.base + sw.live_seen + used).saturating_sub(sw.used_at_finish);
        set_budget(self, target);
        self.gc_threshold = next_threshold(self.bytes_used(), self.byte_limit());
        self.major_cycles += 1;
        true
    }

    /// The lazy sweep in progress, for the verifier.
    pub(crate) fn sweeping(&self) -> Option<&Sweeping> {
        match &self.cycle {
            Cycle::Sweeping(sw) => Some(sw),
            _ => None,
        }
    }

    /// The marking in progress, for the verifier.
    pub(crate) fn marking(&self) -> Option<&MarkState> {
        match &self.cycle {
            Cycle::Marking(marking) => Some(&marking.st),
            _ => None,
        }
    }
}

impl Agent {
    /// One step of the generational collector at a safe point: a minor
    /// collection, a marking slice, the finish of a cycle or a lazy sweep
    /// step. Under memory pressure it runs the full collector instead.
    pub(crate) fn gc_step(&mut self, roots: Roots<'_>) {
        if pressed(&self.heap) {
            // Out of room: no time for increments.
            self.collect_garbage(roots);
        } else {
            let started = self.heap.gc_clock.map(|clock| clock());
            let kind = if self.heap.gc_stress {
                self.stress_step(roots)
            } else {
                match &self.heap.cycle {
                    Cycle::Marking(_) => self.marking_step(roots, self.slice_units()),
                    Cycle::Sweeping(_) => {
                        self.heap.sweep_slice(SWEEP_SLICE_CELLS);
                        GcPauseKind::Slice
                    }
                    // A minor collection first: the major trigger counts
                    // what survives the nursery, not the nursery itself,
                    // which with a small live heap is as large as the
                    // trigger's headroom.
                    Cycle::Idle => {
                        self.collect_minor(roots);
                        if self.heap.bytes_used() >= self.heap.gc_threshold {
                            self.heap.record_pause(GcPauseKind::Minor, started);
                            let started = self.heap.gc_clock.map(|clock| clock());
                            self.begin_marking(roots);
                            let kind = self.marking_step(roots, MARK_SLICE_UNITS);
                            self.heap.record_pause(kind, started);
                            self.heap.last_gc_alloc = self.heap.allocated_bytes();
                            self.verify_step();
                            return;
                        }
                        GcPauseKind::Minor
                    }
                }
            };
            self.heap.record_pause(kind, started);
        }
        self.heap.last_gc_alloc = self.heap.allocated_bytes();
        self.verify_step();
    }

    /// Work collection does while the host is idle (between tasks, before
    /// a frame deadline): up to `units` of marking or sweeping, starting a
    /// major cycle early once the heap is half way to its trigger. `roots`
    /// are what the caller holds, as for [`Agent::collect_garbage`].
    /// Returns whether a cycle is still in progress. Does nothing with
    /// the reference collector or an execution host attached.
    pub fn collect_idle(&mut self, roots: Roots<'_>, units: usize) -> bool {
        if !self.heap.generational_active() {
            return false;
        }
        let started = self.heap.gc_clock.map(|clock| clock());
        let units = units.max(1);
        let kind = match &self.heap.cycle {
            Cycle::Marking(_) => self.marking_step(roots, units),
            Cycle::Sweeping(_) => {
                self.heap
                    .sweep_slice(u32::try_from(units).unwrap_or(u32::MAX));
                GcPauseKind::Slice
            }
            Cycle::Idle if self.heap.bytes_used() >= self.heap.gc_threshold / 2 => {
                self.begin_major(roots);
                self.marking_step(roots, units)
            }
            Cycle::Idle => return false,
        };
        self.heap.record_pause(kind, started);
        self.verify_step();
        self.heap.gc_cycle_active()
    }

    /// A marking slice's budget: at least the fixed slice, more when the
    /// program allocated more than a slice's worth since the last one, so
    /// that marking outpaces allocation.
    fn slice_units(&self) -> usize {
        let since = self
            .heap
            .allocated_bytes()
            .saturating_sub(self.heap.last_gc_alloc);
        MARK_SLICE_UNITS.max(usize::try_from(since / 4).unwrap_or(usize::MAX))
    }

    fn stress_step(&mut self, roots: Roots<'_>) -> GcPauseKind {
        self.heap.stress_tick = self.heap.stress_tick.wrapping_add(1);
        match &self.heap.cycle {
            Cycle::Marking(_) => self.marking_step(roots, STRESS_MARK_UNITS),
            Cycle::Sweeping(_) => {
                self.heap.sweep_slice(STRESS_SWEEP_CELLS);
                GcPauseKind::Slice
            }
            Cycle::Idle if self.heap.stress_tick % STRESS_MAJOR_EVERY == 0 => {
                self.begin_major(roots);
                self.marking_step(roots, STRESS_MARK_UNITS)
            }
            Cycle::Idle => {
                self.collect_minor(roots);
                GcPauseKind::Minor
            }
        }
    }

    /// Start a major cycle: empty the nursery, scan the roots, and turn
    /// the barrier to shading.
    pub(super) fn begin_major(&mut self, roots: Roots<'_>) {
        self.collect_minor(roots);
        self.begin_marking(roots);
    }

    /// Start marking a major cycle with an empty nursery.
    fn begin_marking(&mut self, roots: Roots<'_>) {
        let heap = &self.heap;
        let mut marker = Marker {
            heap,
            st: MarkState::sized(heap),
            minor: false,
        };
        self.mark_roots(&mut marker, roots);
        let st = marker.st;
        self.heap.set_track_all(Track::Marking);
        self.heap.cycle = Cycle::Marking(Box::new(Marking {
            st,
            slices: 0,
            ready: false,
        }));
    }

    /// A marking slice, or the finish once the worklist ran dry.
    pub(super) fn marking_step(&mut self, roots: Roots<'_>, units: usize) -> GcPauseKind {
        let finish = match &self.heap.cycle {
            Cycle::Marking(marking) => marking.ready || marking.slices >= MAX_SLICES,
            _ => return GcPauseKind::Slice,
        };
        if finish {
            self.finish_major(roots);
            return GcPauseKind::Finish;
        }
        let logs = Logs::take(&mut self.heap);
        let Cycle::Marking(mut marking) = std::mem::take(&mut self.heap.cycle) else {
            return GcPauseKind::Slice;
        };
        let st = std::mem::take(&mut marking.st);
        let mut marker = Marker {
            heap: &self.heap,
            st,
            minor: false,
        };
        logs.shade(&mut marker);
        let done = marker.drain_bounded(units, &mut NoHost);
        marking.st = marker.st;
        marking.slices += 1;
        marking.ready = done;
        self.heap.cycle = Cycle::Marking(marking);
        GcPauseKind::Slice
    }

    /// The atomic end of a major cycle.
    fn finish_major(&mut self, roots: Roots<'_>) {
        let logs = Logs::take(&mut self.heap);
        let Cycle::Marking(marking) = std::mem::take(&mut self.heap.cycle) else {
            return;
        };
        let heap = &self.heap;
        let mut marker = Marker {
            heap,
            st: marking.st,
            minor: false,
        };
        self.mark_roots(&mut marker, roots);
        // Traced host state changes behind a shared reference, out of the
        // barrier's sight: rescan every reachable one.
        for &index in &heap.traced_states {
            if marker.st.marks.objects.get(index) {
                marker.st.work.push(Gray::Object(index));
            }
        }
        logs.shade(&mut marker);
        marker.drain(&mut NoHost);
        let mut st = marker.st;

        let heap = &mut self.heap;
        fix_weak(heap, &mut st, false);
        recount_iterators(heap, &mut st);
        let marks = st.marks;
        {
            let objects = &marks.objects;
            heap.traced_states.retain(|&index| objects.get(index));
        }
        // Small tables are swept now; the rest lazily.
        heap.symbols.sweep(&marks.symbols);
        heap.codes.sweep(&marks.codes);
        heap.shapes.sweep(&marks.shapes);
        sweep_atoms(heap, &marks.strings);
        heap.settle_after_collection();
        let base = fixed_footprint(heap);
        let used_at_finish = heap.budget.used();
        let end = [
            heap.objects.begin_lazy_sweep(),
            heap.strings.begin_lazy_sweep(),
            heap.envs.begin_lazy_sweep(),
            heap.closures.begin_lazy_sweep(),
            heap.bigints.begin_lazy_sweep(),
        ];
        heap.reset_generations();
        heap.set_track_all(Track::Generational);
        heap.cycle = Cycle::Sweeping(Box::new(Sweeping {
            marks,
            cursor: [0; 5],
            end,
            live_seen: 0,
            base,
            used_at_finish,
        }));
        // Shapes, symbols and code were freed: inline caches restart.
        heap.collections += 1;
    }

    /// Run the heap verifier if the embedder asked for it after every
    /// step.
    fn verify_step(&self) {
        if self.heap.verify_steps {
            if let Err(error) = self.verify_heap() {
                panic!("heap verifier: {error}");
            }
        }
    }
}
