//! Minor collections (ADR 0116): collect the nursery only.
//!
//! The nursery is logical, not a separate space: cells of the nursery
//! arenas (strings, BigInts, objects, environments, closures) allocated
//! since the last collection carry a "young" bit. A minor collection marks
//! from the roots and from the remembered set (old cells the write barrier
//! logged since the last collection), traces young cells only, frees the
//! young cells it did not reach and promotes the rest: survivors become
//! old on their first collection, so after every collection no young cell
//! is left and the remembered set starts empty.
//!
//! Atoms, symbols, shapes and compiled code are never young: a minor
//! collection treats them as live and leaves them to major collections.

use super::sweeper::Garbage;
use super::{
    GcStats, Marker, NoHost, Roots, Tracer, bigint_footprint, fix_weak, object_footprint,
    string_footprint,
};
use crate::runtime::agent::Agent;
use crate::runtime::object::{Closure, Internal};
use crate::runtime::value::SymbolId;

impl Agent {
    /// A minor collection now, with the same rooting contract as
    /// [`Agent::collect_garbage`]. Without generations (the reference
    /// collector, or an execution host attached) this is a full
    /// collection; an incremental cycle that is marking is abandoned
    /// first (a minor collection would consume its shading log).
    pub fn collect_young(&mut self, roots: Roots<'_>) -> GcStats {
        if !self.heap.generational_active() {
            return self.collect_garbage(roots);
        }
        if self.heap.marking().is_some() {
            self.heap.abandon_cycle();
        }
        let started = self.heap.gc_clock.map(|clock| clock());
        let stats = self.collect_minor(roots);
        self.heap
            .record_pause(crate::runtime::heap::GcPauseKind::Minor, started);
        stats
    }

    /// Collect the nursery. The caller is at a safe point: every handle it
    /// still uses is in `roots` or reachable from the agent.
    pub(crate) fn collect_minor(&mut self, roots: Roots<'_>) -> GcStats {
        let bytes_before = self.heap.bytes_used();
        // The remembered set. Strings and BigInts have no edges a store
        // can change (a rope's halves are older than the rope).
        let heap = &mut self.heap;
        let objects = heap.objects.take_log();
        let envs = heap.envs.take_log();
        let closures = heap.closures.take_log();
        let codes = heap.codes.take_log();
        let symbols = heap.symbols.take_log();
        let _ = heap.strings.take_log();
        let _ = heap.bigints.take_log();

        let heap = &self.heap;
        let mut marker = Marker {
            heap,
            st: super::MarkState::sized(heap),
            minor: true,
        };
        self.mark_roots(&mut marker, roots);
        for &index in objects.iter().chain(&heap.traced_states) {
            marker.trace_object_fields(index);
        }
        for &index in &envs {
            if let Some(env) = heap.envs.try_get(index) {
                env.trace(&mut marker);
            }
        }
        for &index in &closures {
            marker.trace_closure(index);
        }
        for &index in &codes {
            if let Some(code) = heap.codes.try_get(index) {
                code.trace(&mut marker);
            }
        }
        for &index in &symbols {
            if heap.symbols.try_get(index).is_some() {
                if let Some(description) = heap.symbol(SymbolId(index)).description {
                    marker.string(description);
                }
            }
        }
        marker.drain(&mut NoHost);
        let mut st = marker.st;
        fix_weak(&mut self.heap, &mut st, true);

        let heap = &mut self.heap;
        let marks = st.marks;
        let mut garbage = Garbage::default();
        let mut freed_bytes = 0usize;
        // A dead iterator no longer holds its table's positions.
        let mut released_tables = Vec::new();
        let objects_freed = heap.objects.sweep_young(&marks.objects, |_, object| {
            freed_bytes += object_footprint(&object);
            if let Some(Internal::Iterator { target, kind, .. }) = object.internal() {
                if kind.walks_table() {
                    if let Some(table) = target.as_object() {
                        released_tables.push(table.0);
                    }
                }
            }
            garbage.object(object);
        });
        let mut dead_strings = Vec::new();
        let strings_freed = heap.strings.sweep_young(&marks.strings, |index, cell| {
            freed_bytes += string_footprint(&cell);
            dead_strings.push(index);
            garbage.string(cell);
        });
        let bigints_freed = heap.bigints.sweep_young(&marks.bigints, |_, b| {
            freed_bytes += bigint_footprint(&b);
            garbage.bigint(b);
        });
        let envs_freed = heap.envs.sweep_young(&marks.envs, |_, env| {
            freed_bytes += env.footprint();
        });
        let closures_freed = heap.closures.sweep_young(&marks.closures, |_, _| {});
        freed_bytes += closures_freed * std::mem::size_of::<Closure>();
        for table in released_tables {
            if heap.objects.try_get(table).is_some() {
                if let Some(Internal::Table(table)) =
                    heap.objects.get_mut_unlogged(table).internal_mut()
                {
                    table.iterators = table.iterators.saturating_sub(1);
                }
            }
        }
        for index in dead_strings {
            heap.ropes.remove(&index);
        }
        {
            let objects = &heap.objects;
            heap.traced_states
                .retain(|&index| objects.try_get(index).is_some());
        }
        // Collector fix-ups went past the barrier; nothing is young now,
        // so nothing needs remembering.
        heap.reset_generations();
        let used = heap.budget.used();
        let _ = heap.budget.release(freed_bytes.min(used));
        heap.background_freed = heap
            .background_freed
            .saturating_add(garbage.dispose() as u64);
        heap.collections += 1;
        heap.minor_collections += 1;
        heap.last_gc_alloc = heap.allocated_bytes();
        GcStats {
            bytes_before,
            bytes_after: heap.bytes_used(),
            objects_freed,
            strings_freed,
            bigints_freed,
            envs_freed,
            ..GcStats::default()
        }
    }
}
