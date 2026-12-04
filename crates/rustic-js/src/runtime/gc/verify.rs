//! The heap verifier (ADR 0116): checks the invariants the generational
//! and incremental collectors rely on, for tests and fuzzing.
//!
//! - **Structure.** Every arena's live count matches its cells, its free
//!   list names only free slots once each, and its young list only live
//!   cells.
//! - **No dangling edges.** Every root and every edge of every live cell
//!   names a live cell (never one a lazy sweep has yet to free).
//! - **Remembered-set completeness.** While generations are kept, an old
//!   cell that the barrier did not log points to no young cell (weak edges
//!   included: a minor collection must see them too).
//! - **Tri-color invariant.** While a major cycle marks, a black cell
//!   (marked, not on the worklist, not logged since its scan) points to no
//!   white (unmarked) cell. Weak edges and traced host state are exempt:
//!   the atomic finish handles them.

use super::incremental::Swept;
use super::{Gray, MarkState, ObjectVisitor, Roots, Tracer, visit_object};
use crate::runtime::agent::Agent;
use crate::runtime::arena::{Arena, Track};
use crate::runtime::env::EnvId;
use crate::runtime::gc::BitSet;
use crate::runtime::heap::Heap;
use crate::runtime::object::Internal;
use crate::runtime::shape::ShapeId;
use crate::runtime::value::{Kind, StringId, Value};
use crate::vm::bytecode::CodeId;

/// Stop collecting messages after this many.
const MAX_ERRORS: usize = 16;

struct Check<'h> {
    heap: &'h Heap,
    marking: Option<&'h MarkState>,
    gray: [BitSet; 3],
    /// The cell whose edges are being checked, for messages.
    source: (&'static str, u32),
    /// The source is old and unlogged: no edge may name a young cell.
    gen_check: bool,
    /// The source is black: no strong edge may name a white cell.
    black_check: bool,
    errors: Vec<String>,
}

impl Check<'_> {
    fn fail(&mut self, message: String) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(message);
        }
    }

    fn pending_dead(&self, arena: Swept, index: u32) -> bool {
        self.heap
            .sweeping()
            .is_some_and(|sw| sw.pending_dead(arena, index))
    }

    fn edge(&mut self, what: &'static str, index: u32, live: bool, young: bool, marked: bool) {
        let (source, at) = self.source;
        if !live {
            self.fail(format!("{source} {at} names dead {what} {index}"));
        } else if self.gen_check && young {
            self.fail(format!(
                "old {source} {at} names young {what} {index} but is not remembered"
            ));
        } else if self.black_check && !marked {
            self.fail(format!("black {source} {at} names white {what} {index}"));
        }
    }

    fn marked(&self, pick: impl Fn(&MarkState) -> &BitSet, index: u32) -> bool {
        self.marking.is_some_and(|st| pick(st).get(index))
    }

    /// Check weak edges for generations only.
    fn weak(&mut self, value: Value) {
        let black = std::mem::replace(&mut self.black_check, false);
        self.value(value);
        self.black_check = black;
    }
}

impl Tracer for Check<'_> {
    fn value(&mut self, value: Value) {
        let heap = self.heap;
        match value.kind() {
            Kind::String(id) => self.string(id),
            Kind::Symbol(id) => {
                let live = heap.symbols.try_get(id.0).is_some();
                let marked = self.marked(|st| &st.marks.symbols, id.0);
                self.edge("symbol", id.0, live, false, marked);
            }
            Kind::BigInt(id) => {
                let live = heap.bigints.try_get(id.0).is_some()
                    && !self.pending_dead(Swept::BigInts, id.0);
                let marked = self.marked(|st| &st.marks.bigints, id.0);
                self.edge("BigInt", id.0, live, heap.bigints.is_young(id.0), marked);
            }
            Kind::Object(id) => {
                let live = heap.objects.try_get(id.0).is_some()
                    && !self.pending_dead(Swept::Objects, id.0);
                let marked = self.marked(|st| &st.marks.objects, id.0);
                self.edge("object", id.0, live, heap.objects.is_young(id.0), marked);
            }
            Kind::Undefined
            | Kind::Null
            | Kind::Boolean(_)
            | Kind::Number(_)
            | Kind::Uninitialized => {}
        }
    }

    fn string(&mut self, id: StringId) {
        let heap = self.heap;
        let live = heap.strings.try_get(id.0).is_some() && !self.pending_dead(Swept::Strings, id.0);
        let marked = self.marked(|st| &st.marks.strings, id.0);
        self.edge("string", id.0, live, heap.strings.is_young(id.0), marked);
    }

    fn env(&mut self, id: EnvId) {
        let heap = self.heap;
        let live = heap.envs.try_get(id.0).is_some() && !self.pending_dead(Swept::Envs, id.0);
        let marked = self.marked(|st| &st.marks.envs, id.0);
        self.edge("environment", id.0, live, heap.envs.is_young(id.0), marked);
    }

    fn code(&mut self, id: CodeId) {
        let live = self.heap.codes.try_get(id.0).is_some();
        let marked = self.marked(|st| &st.marks.codes, id.0);
        self.edge("code", id.0, live, false, marked);
    }
}

impl ObjectVisitor for Check<'_> {
    fn closure(&mut self, index: u32) -> bool {
        let heap = self.heap;
        let live =
            heap.closures.try_get(index).is_some() && !self.pending_dead(Swept::Closures, index);
        let marked = self.marked(|st| &st.marks.closures, index);
        self.edge(
            "closure",
            index,
            live,
            heap.closures.is_young(index),
            marked,
        );
        // The closure's own edges are checked with the closure.
        false
    }

    fn shape(&mut self, _shape: ShapeId) {}

    fn weak_ref(&mut self, object: u32) {
        if let Some(Internal::WeakRef(target)) = self.heap.objects.get(object).internal() {
            self.weak(*target);
        }
    }

    fn weak_map(&mut self, object: u32) {
        if let Some(Internal::WeakMap(entries)) = self.heap.objects.get(object).internal() {
            for (&key, &value) in entries {
                self.weak(Value::from_raw(key));
                self.weak(value);
            }
        }
    }

    fn registry(&mut self, object: u32) {
        if let Some(Internal::Registry { cells, .. }) = self.heap.objects.get(object).internal() {
            for cell in cells {
                self.weak(cell.target);
                self.weak(cell.token);
            }
        }
    }
}

/// Structural checks of one arena.
fn structure<T>(name: &'static str, arena: &Arena<T>, errors: &mut Vec<String>) {
    let live = arena.iter().count();
    if live != arena.live() {
        errors.push(format!(
            "{name}: {live} live cells, count says {}",
            arena.live()
        ));
    }
    let mut seen = BitSet::with_capacity(arena.extent());
    for &index in arena.free_list() {
        if !seen.insert(index) {
            errors.push(format!("{name}: free slot {index} listed twice"));
        } else if arena.try_get(index).is_some() || index as usize >= arena.extent() {
            errors.push(format!(
                "{name}: free list names slot {index}, which is not free"
            ));
        }
    }
    for &index in arena.young_list() {
        if arena.is_young(index) && arena.try_get(index).is_none() {
            errors.push(format!("{name}: young list names free slot {index}"));
        }
    }
    for &index in arena.logged() {
        if !arena.is_logged(index) {
            errors.push(format!("{name}: log entry {index} without its bit"));
        }
    }
    if arena.track() == Track::Off && !(arena.logged().is_empty() && arena.young_list().is_empty())
    {
        errors.push(format!("{name}: generations kept with the barrier off"));
    }
}

impl Agent {
    /// Check the heap's invariants (see the module docs of `gc/verify.rs`
    /// and ADR 0116): arena structure, no dangling edges, remembered-set
    /// completeness and the tri-color invariant during marking. Returns
    /// the first problems found. Costs a walk of the whole heap: for
    /// tests, fuzzing and [`Heap::set_gc_verify`].
    pub fn verify_heap(&self) -> Result<(), String> {
        let heap = &self.heap;
        let mut errors = Vec::new();
        structure("strings", &heap.strings, &mut errors);
        structure("symbols", &heap.symbols, &mut errors);
        structure("BigInts", &heap.bigints, &mut errors);
        structure("objects", &heap.objects, &mut errors);
        structure("environments", &heap.envs, &mut errors);
        structure("closures", &heap.closures, &mut errors);
        structure("code", &heap.codes, &mut errors);

        let marking = heap.marking();
        let mut gray = [BitSet::default(), BitSet::default(), BitSet::default()];
        if let Some(st) = marking {
            for item in &st.work {
                match *item {
                    Gray::Object(i) => gray[0].insert(i),
                    Gray::Env(i) => gray[1].insert(i),
                    Gray::Code(i) => gray[2].insert(i),
                };
            }
        }
        let mut check = Check {
            heap,
            marking,
            gray,
            source: ("root", 0),
            gen_check: false,
            black_check: false,
            errors,
        };
        self.mark_roots(&mut check, Roots::default());

        let generational =
            |old: bool, logged: bool, track: Track| track == Track::Generational && old && !logged;
        let black = |marked: bool, gray: bool, logged: bool| {
            marking.is_some() && marked && !gray && !logged
        };
        let traced: BitSet = {
            let mut set = BitSet::default();
            for &index in &heap.traced_states {
                set.insert(index);
            }
            set
        };

        for (index, object) in heap.objects.iter() {
            if check.pending_dead(Swept::Objects, index) {
                continue;
            }
            let logged = heap.objects.is_logged(index) || traced.get(index);
            check.source = ("object", index);
            check.gen_check =
                generational(!heap.objects.is_young(index), logged, heap.objects.track());
            check.black_check = black(
                check.marked(|st| &st.marks.objects, index),
                check.gray[0].get(index),
                logged,
            );
            visit_object(heap, index, object, &mut check);
        }
        for (index, env) in heap.envs.iter() {
            if check.pending_dead(Swept::Envs, index) {
                continue;
            }
            let logged = heap.envs.is_logged(index);
            check.source = ("environment", index);
            check.gen_check = generational(!heap.envs.is_young(index), logged, heap.envs.track());
            check.black_check = black(
                check.marked(|st| &st.marks.envs, index),
                check.gray[1].get(index),
                logged,
            );
            env.trace(&mut check);
        }
        for (index, code) in heap.codes.iter() {
            let logged = heap.codes.is_logged(index);
            check.source = ("code", index);
            check.gen_check = generational(true, logged, heap.codes.track());
            check.black_check = black(
                check.marked(|st| &st.marks.codes, index),
                check.gray[2].get(index),
                logged,
            );
            code.trace(&mut check);
        }
        for (index, closure) in heap.closures.iter() {
            if check.pending_dead(Swept::Closures, index) {
                continue;
            }
            let logged = heap.closures.is_logged(index);
            check.source = ("closure", index);
            check.gen_check = generational(
                !heap.closures.is_young(index),
                logged,
                heap.closures.track(),
            );
            check.black_check = black(check.marked(|st| &st.marks.closures, index), false, logged);
            let closure = *closure;
            check.code(closure.code);
            check.env(closure.env);
            check.value(closure.this);
            check.value(closure.home);
        }
        for (index, _) in heap.strings.iter() {
            if check.pending_dead(Swept::Strings, index) {
                continue;
            }
            let Some((left, right)) = heap.rope_halves(StringId(index)) else {
                continue;
            };
            let logged = heap.strings.is_logged(index);
            check.source = ("rope", index);
            check.gen_check =
                generational(!heap.strings.is_young(index), logged, heap.strings.track());
            check.black_check = black(check.marked(|st| &st.marks.strings, index), false, logged);
            check.string(left);
            check.string(right);
        }
        for (index, symbol) in heap.symbols.iter() {
            let logged = heap.symbols.is_logged(index);
            check.source = ("symbol", index);
            check.gen_check = generational(true, logged, heap.symbols.track());
            check.black_check = black(check.marked(|st| &st.marks.symbols, index), false, logged);
            if let Some(description) = symbol.description {
                check.string(description);
            }
        }
        if check.errors.is_empty() {
            Ok(())
        } else {
            Err(check.errors.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::runtime::{Agent, GcMode, Roots, Value};

    fn agent() -> Agent {
        let mut a = Agent::new().expect("a default heap fits the intrinsics");
        a.heap.set_gc_mode(GcMode::Generational);
        a
    }

    #[test]
    fn the_verifier_rejects_a_missing_generational_barrier() {
        let mut a = agent();
        let old = a.new_object().unwrap();
        let root = a.root(Value::object(old)).unwrap();
        a.collect_garbage(Roots::default());
        let young = a.new_object().unwrap();
        assert!(a.heap.objects.is_young(young.0) && !a.heap.objects.is_young(old.0));
        a.verify_heap().unwrap();
        // An old-to-young store that skips the barrier.
        a.heap
            .objects
            .get_mut_unlogged(old.0)
            .elements
            .push(Value::object(young));
        let error = a.verify_heap().unwrap_err();
        assert!(error.contains("not remembered"), "{error}");
        a.heap.objects.note_write(old.0);
        a.verify_heap().unwrap();
        a.unroot(root);
    }

    #[test]
    fn the_verifier_rejects_a_black_to_white_edge() {
        let mut a = agent();
        let holder = a.new_object().unwrap();
        let root = a.root(Value::object(holder)).unwrap();
        a.collect_garbage(Roots::default());
        a.begin_major(Roots::default());
        a.marking_step(Roots::default(), usize::MAX);
        assert!(a.heap.marking().is_some());
        a.verify_heap().unwrap();
        // Born during marking: logged but unmarked (white).
        let white = a.new_object().unwrap();
        a.verify_heap().unwrap();
        a.heap
            .objects
            .get_mut_unlogged(holder.0)
            .elements
            .push(Value::object(white));
        let error = a.verify_heap().unwrap_err();
        assert!(error.contains("names white"), "{error}");
        // Through the barrier the holder is logged: grey again.
        a.heap.objects.note_write(holder.0);
        a.verify_heap().unwrap();
        a.unroot(root);
    }
}
