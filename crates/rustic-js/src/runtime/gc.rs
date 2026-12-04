//! The garbage collector (JS-03): a nonmoving, stop-the-world mark/sweep
//! over the heap's typed arenas (ADR 0015, ADR 0016).
//!
//! Collection runs only at safe points the embedder chooses: an
//! [`ObjectId`] or other handle held in a Rust local is not a root, so
//! allocation never collects on its own. Callers poll
//! [`Agent::should_collect`] and pass what they hold in [`Roots`]; the
//! interpreter (JS-04) does this between instructions with its registers
//! and frames. Handles a host keeps across safe points (DOM wrappers,
//! callbacks) go in the generation-checked [`HostRoot`] table instead.
//!
//! Marking uses an explicit worklist, so a million-deep prototype or
//! environment chain cannot overflow the stack. Mark bits live in
//! temporary bit sets (one bit per cell) rather than in every cell. Sweep
//! frees unmarked cells onto free lists, so live indices never change,
//! drops freed shapes from the transition tree and freed strings from the
//! atom table, returns emptied arena tails to the allocator, and resets the
//! byte budget to the live footprint.
//!
//! That collector is the *reference*: [`Agent::collect_garbage`] always
//! runs it. At the agent's own safe points the default
//! [`GcMode::Generational`](super::GcMode) collector runs instead
//! (ADR 0116): minor collections of a nursery with a remembered set kept
//! by the arena write barrier (`gc/minor.rs`), incremental major cycles
//! whose marking is spread over bounded slices and whose sweep is lazy
//! (`gc/incremental.rs`), dead cells' storage released on a background
//! thread (`gc/sweeper.rs`), and a heap verifier that checks the barrier
//! invariants (`gc/verify.rs`).

mod incremental;
mod minor;
mod sweeper;
mod verify;

pub(crate) use incremental::Cycle;

use super::agent::Agent;
use super::env::EnvId;
use super::heap::{ATOM_BYTES, GcPauseKind, Heap, OutOfMemory, ROPE_BYTES, Symbol};
use super::host::HOST_INTERFACE_BYTES;
use super::object::{Closure, Internal, Object};
use super::shape::{PropertyKey, ROOT_SHAPE, ShapeId};
use super::string::JsStr;
use super::value::{Kind, ObjectId, StringId, Value};
use crate::runtime::bigint::BigInt;
use crate::vm::bytecode::CodeId;

/// One bit per arena index.
#[derive(Clone, Debug, Default)]
pub(crate) struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    pub(crate) fn with_capacity(bits: usize) -> Self {
        Self {
            words: vec![0; bits.div_ceil(64)],
        }
    }

    pub(crate) fn get(&self, index: u32) -> bool {
        let i = index as usize;
        self.words
            .get(i / 64)
            .is_some_and(|w| w & (1 << (i % 64)) != 0)
    }

    /// Clear the bit.
    pub(crate) fn remove(&mut self, index: u32) {
        let i = index as usize;
        if let Some(word) = self.words.get_mut(i / 64) {
            *word &= !(1 << (i % 64));
        }
    }

    /// Set the bit; `true` if it was clear.
    pub(crate) fn insert(&mut self, index: u32) -> bool {
        let i = index as usize;
        if i / 64 >= self.words.len() {
            self.words.resize(i / 64 + 1, 0);
        }
        let word = &mut self.words[i / 64];
        let bit = 1 << (i % 64);
        let fresh = *word & bit == 0;
        *word |= bit;
        fresh
    }
}

/// What a heap record reports to the collector.
pub(crate) trait Tracer {
    fn value(&mut self, value: Value);
    fn string(&mut self, id: StringId);
    fn env(&mut self, id: EnvId);
    fn code(&mut self, id: CodeId);

    fn env_opt(&mut self, id: Option<EnvId>) {
        if let Some(id) = id {
            self.env(id);
        }
    }

    fn key(&mut self, key: PropertyKey) {
        match key {
            PropertyKey::Index(_) => {}
            PropertyKey::String(id) => self.string(id),
            PropertyKey::Symbol(id) => self.value(Value::symbol(id)),
        }
    }
}

/// Handles the caller holds at a safe point, beyond the agent's own
/// intrinsics and the host root table.
#[derive(Clone, Copy, Debug, Default)]
pub struct Roots<'a> {
    /// Values on the caller's stack.
    pub values: &'a [Value],
    /// Environments on the caller's stack (running scopes, the realm's
    /// global environment).
    pub envs: &'a [EnvId],
    /// Compiled functions the caller holds (code about to run).
    pub codes: &'a [CodeId],
}

/// A value the host keeps alive across collections. The generation makes
/// a handle that outlives [`Agent::unroot`] read as gone instead of naming
/// whatever reuses its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HostRoot {
    index: u32,
    generation: u32,
}

/// Budget charge per host root.
const HOST_ROOT_BYTES: usize = 16;

#[derive(Clone, Debug, Default)]
pub(crate) struct HostRoots {
    entries: Vec<(u32, Option<Value>)>,
    free: Vec<u32>,
    live: usize,
}

impl HostRoots {
    /// Whether no host root is held.
    pub(crate) fn is_empty(&self) -> bool {
        self.live == 0
    }

    fn values(&self) -> impl Iterator<Item = Value> + '_ {
        self.entries.iter().filter_map(|(_, v)| *v)
    }
}

/// What one collection did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcStats {
    /// Bytes charged before the collection.
    pub bytes_before: usize,
    /// Bytes charged after it: the live footprint.
    pub bytes_after: usize,
    /// Objects freed.
    pub objects_freed: usize,
    /// Strings freed, atoms included.
    pub strings_freed: usize,
    /// Symbols freed.
    pub symbols_freed: usize,
    /// BigInts freed.
    pub bigints_freed: usize,
    /// Environment records freed.
    pub envs_freed: usize,
    /// Shapes freed.
    pub shapes_freed: usize,
    /// Compiled functions freed.
    pub codes_freed: usize,
}

/// The smallest heap growth between collections: below this, collecting
/// costs more than the memory it could return.
pub const MIN_GC_THRESHOLD: usize = 1024 * 1024;

pub(crate) fn initial_threshold(limit: usize) -> usize {
    MIN_GC_THRESHOLD.min(limit)
}

/// The next trigger: twice the live footprint (at least
/// [`MIN_GC_THRESHOLD`] above it), and never past seven eighths of the
/// limit, so a heap near its limit collects before allocation fails.
pub(crate) fn next_threshold(live: usize, limit: usize) -> usize {
    let grown = live.saturating_add(live.max(MIN_GC_THRESHOLD));
    grown.min(limit / 8 * 7).max(live)
}

/// Mark bits for one collection, one bit set per arena.
#[derive(Default)]
pub(crate) struct Marks {
    pub(crate) strings: BitSet,
    pub(crate) symbols: BitSet,
    pub(crate) bigints: BitSet,
    pub(crate) objects: BitSet,
    pub(crate) envs: BitSet,
    pub(crate) shapes: BitSet,
    pub(crate) codes: BitSet,
    pub(crate) closures: BitSet,
}

impl Marks {
    /// Empty mark bits sized for the heap's current extents.
    pub(crate) fn sized(heap: &Heap) -> Self {
        let mut marks = Marks {
            strings: BitSet::with_capacity(heap.strings.extent()),
            symbols: BitSet::with_capacity(heap.symbols.extent()),
            bigints: BitSet::with_capacity(heap.bigints.extent()),
            objects: BitSet::with_capacity(heap.objects.extent()),
            envs: BitSet::with_capacity(heap.envs.extent()),
            shapes: BitSet::with_capacity(heap.shapes.extent()),
            codes: BitSet::with_capacity(heap.codes.extent()),
            closures: BitSet::with_capacity(heap.closures.extent()),
        };
        marks.shapes.insert(ROOT_SHAPE.0);
        marks
    }
}

/// Whether a weakly held value survives a collection whose marking is
/// complete: primitives always do, and in a minor collection so does
/// every old cell.
pub(crate) fn is_live(heap: &Heap, marks: &Marks, minor: bool, value: Value) -> bool {
    match value.kind() {
        Kind::Object(id) => (minor && !heap.objects.is_young(id.0)) || marks.objects.get(id.0),
        Kind::Symbol(id) => minor || marks.symbols.get(id.0),
        _ => true,
    }
}

/// What the embedder contributes to a collection: the edges of its host
/// objects. The JS heap knows a host object only by the `u64` it was
/// created with (ADR 0016); a DOM binding uses it to name a node.
pub trait HostTracer {
    /// Report values the host keeps alive on its own (wrappers and
    /// listeners of nodes in a document, for example).
    fn roots(&mut self, _sink: &mut dyn FnMut(Value)) {}

    /// A host object created with `data` is reachable: report every value
    /// it keeps alive. Called once per reachable host object.
    fn trace(&mut self, data: u64, sink: &mut dyn FnMut(Value));

    /// Report the edges of a reachable host object with its heap identity.
    fn trace_object(&mut self, _object: ObjectId, data: u64, sink: &mut dyn FnMut(Value)) {
        self.trace(data, sink);
    }

    /// A host object created with `data` was collected.
    fn finalize(&mut self, _data: u64) {}
}

/// A host with no host objects.
pub(crate) struct NoHost;

impl HostTracer for NoHost {
    fn trace(&mut self, _: u64, _: &mut dyn FnMut(Value)) {}
}

/// A cell whose edges are still to be traced.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Gray {
    Object(u32),
    Env(u32),
    Code(u32),
}

/// Marking state that outlives one call: an incremental major cycle keeps
/// it between slices (ADR 0116).
#[derive(Default)]
pub(crate) struct MarkState {
    pub(crate) marks: Marks,
    pub(crate) work: Vec<Gray>,
    /// Scratch for keys of newly marked shapes.
    keys: Vec<PropertyKey>,
    /// Reachable host objects whose edges the host has not reported yet.
    hosts: Vec<(ObjectId, u64)>,
    /// Reachable weak objects, fixed up after marking. An incremental
    /// cycle may list one twice; the fix-ups deduplicate.
    pub(crate) weak_refs: Vec<u32>,
    pub(crate) weak_maps: Vec<u32>,
    pub(crate) registries: Vec<u32>,
    /// Map and Set objects, and the iterator objects that hold a position
    /// in one, for recounting open iterators.
    pub(crate) tables: Vec<u32>,
    pub(crate) iterators: Vec<u32>,
    /// A symbol or object was newly marked since the flag was cleared, so
    /// another ephemeron pass may find more live keys.
    progress: bool,
    /// Values visited: the unit of an incremental slice's budget.
    pub(crate) work_done: usize,
}

impl MarkState {
    pub(crate) fn sized(heap: &Heap) -> Self {
        Self {
            marks: Marks::sized(heap),
            ..Self::default()
        }
    }
}

/// The marker: the reference collector, minor collections and incremental
/// slices all trace through it.
pub(crate) struct Marker<'h> {
    pub(crate) heap: &'h Heap,
    pub(crate) st: MarkState,
    /// A minor collection: only young cells are marked and traced; every
    /// old cell is live.
    pub(crate) minor: bool,
}

impl Tracer for Marker<'_> {
    fn value(&mut self, value: Value) {
        self.st.work_done += 1;
        match value.kind() {
            Kind::String(id) => self.string(id),
            Kind::Symbol(id) => {
                // Symbols are never young (ADR 0116).
                if !self.minor && self.st.marks.symbols.insert(id.0) {
                    self.st.progress = true;
                    if let Some(description) = self.heap.symbol(id).description {
                        self.string(description);
                    }
                }
            }
            Kind::BigInt(id) => {
                if !self.minor || self.heap.bigints.is_young(id.0) {
                    self.st.marks.bigints.insert(id.0);
                }
            }
            Kind::Object(id) => {
                if self.minor && !self.heap.objects.is_young(id.0) {
                    return;
                }
                if self.st.marks.objects.insert(id.0) {
                    self.st.progress = true;
                    self.st.work.push(Gray::Object(id.0));
                }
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
        if self.minor && !heap.strings.is_young(id.0) {
            return;
        }
        if !self.st.marks.strings.insert(id.0) {
            return;
        }
        // A rope keeps its halves alive until it is flattened. Chains of
        // appends are deep, so walk them with a list, not recursion.
        let Some((left, right)) = heap.rope_halves(id) else {
            return;
        };
        // A rope reached from outside a rope is one the program still
        // holds. Its chain usually costs far more than its text, so copy
        // the text now and let the sweep free the chain; unless the copy
        // would not fit (a string doubled onto itself is a small rope). A
        // minor collection does not: only a major one recomputes the
        // budget the copy needs.
        if !self.minor && heap.rope_fits(id) {
            heap.flatten_in_collection(id);
            return;
        }
        // An old rope's halves are older still, so a minor collection can
        // stop at the first old part.
        let mut pending = vec![left, right];
        while let Some(part) = pending.pop() {
            if self.minor && !heap.strings.is_young(part.0) {
                continue;
            }
            if self.st.marks.strings.insert(part.0) {
                if let Some((left, right)) = heap.rope_halves(part) {
                    pending.push(left);
                    pending.push(right);
                }
            }
        }
    }

    fn env(&mut self, id: EnvId) {
        if self.minor && !self.heap.envs.is_young(id.0) {
            return;
        }
        if self.st.marks.envs.insert(id.0) {
            self.st.work.push(Gray::Env(id.0));
        }
    }

    fn code(&mut self, id: CodeId) {
        // Compiled code is never young.
        if !self.minor && self.st.marks.codes.insert(id.0) {
            self.st.work.push(Gray::Code(id.0));
        }
    }
}

/// What [`visit_object`] reports beyond plain edges: the cells and lists
/// the collector treats specially. Weak edges (a `WeakRef` target, weak-map
/// entries, registry targets and tokens) are never reported as edges.
pub(crate) trait ObjectVisitor: Tracer {
    /// The object's closure cell: whether to visit its fields.
    fn closure(&mut self, index: u32) -> bool;
    /// The object's shape: its keys are atoms and symbols.
    fn shape(&mut self, shape: ShapeId);
    fn host(&mut self, _object: ObjectId, _data: u64) {}
    fn weak_ref(&mut self, _object: u32) {}
    fn weak_map(&mut self, _object: u32) {}
    fn registry(&mut self, _object: u32) {}
    fn table(&mut self, _object: u32) {}
    /// An iterator object that holds a position in a Map or Set.
    fn table_iterator(&mut self, _object: u32) {}
}

impl ObjectVisitor for Marker<'_> {
    fn closure(&mut self, index: u32) -> bool {
        if self.minor && !self.heap.closures.is_young(index) {
            // An old closure's fields are traced from the remembered set
            // when they change.
            return false;
        }
        self.st.marks.closures.insert(index);
        true
    }

    fn shape(&mut self, shape: ShapeId) {
        // Shapes, atoms and symbols are old: a minor collection skips
        // them.
        if self.minor {
            return;
        }
        let mut keys = std::mem::take(&mut self.st.keys);
        self.heap
            .shapes
            .mark_chain(shape, &mut self.st.marks.shapes, |k| keys.push(k));
        for key in keys.drain(..) {
            self.key(key);
        }
        self.st.keys = keys;
    }

    fn host(&mut self, object: ObjectId, data: u64) {
        self.st.hosts.push((object, data));
    }

    fn weak_ref(&mut self, object: u32) {
        self.st.weak_refs.push(object);
    }

    fn weak_map(&mut self, object: u32) {
        self.st.weak_maps.push(object);
    }

    fn registry(&mut self, object: u32) {
        self.st.registries.push(object);
    }

    fn table(&mut self, object: u32) {
        self.st.tables.push(object);
    }

    fn table_iterator(&mut self, object: u32) {
        self.st.iterators.push(object);
    }
}

/// Report every edge of object `index` to `v`: one description of an
/// object's references, shared by the collectors and the heap verifier.
pub(crate) fn visit_object<V: ObjectVisitor>(heap: &Heap, index: u32, object: &Object, v: &mut V) {
    if let Some(closure) = object.closure_index() {
        if v.closure(closure) {
            let closure = *heap.closures.get(closure);
            v.code(closure.code);
            v.env(closure.env);
            v.value(closure.this);
            v.value(closure.home);
        }
    }
    if let Some(proto) = object.proto() {
        v.value(Value::object(proto));
    }
    v.shape(object.shape);
    for &value in object.slots.iter().chain(&object.elements) {
        v.value(value);
    }
    let Some(extra) = &object.extra else {
        return;
    };
    if let Some(dictionary) = &extra.dictionary {
        for (key, stored) in dictionary.entries.iter().flatten() {
            v.key(*key);
            v.value(stored.first);
            v.value(stored.second);
        }
    }
    if let Some(sparse) = &extra.sparse {
        for stored in sparse.values() {
            v.value(stored.first);
            v.value(stored.second);
        }
    }
    if let Some(primitive) = extra.primitive {
        v.value(primitive);
    }
    match &extra.internal {
        None | Some(Internal::ImportRequest(_) | Internal::RawJson) => {}
        Some(Internal::Host(data)) => v.host(ObjectId(index), *data),
        Some(Internal::HostIndexed(data)) => {
            for &value in data.roots() {
                v.value(value);
            }
        }
        Some(Internal::HostNamed(data)) => {
            for &value in data.roots() {
                v.value(value);
            }
        }
        Some(Internal::HostError { name, message, .. }) => {
            v.string(*name);
            v.string(*message);
        }
        Some(Internal::Iterator { target, kind, .. }) => {
            v.value(*target);
            if kind.walks_table() && target.as_object().is_some() {
                v.table_iterator(index);
            }
        }
        Some(Internal::Table(table)) => {
            for value in table.values() {
                v.value(value);
            }
            v.table(index);
        }
        Some(Internal::Helper(helper)) => {
            for value in helper.values() {
                v.value(value);
            }
        }
        Some(
            Internal::Wrapped { iterator, next }
            | Internal::AsyncFromSync { iterator, next }
            | Internal::RegExp {
                source: iterator,
                flags: next,
                ..
            }
            | Internal::RegExpStringIterator {
                regexp: iterator,
                string: next,
                ..
            },
        ) => {
            v.value(*iterator);
            v.value(*next);
        }
        Some(Internal::Generator(generator)) => {
            for value in generator.values() {
                v.value(value);
            }
            v.code(generator.code);
            v.env(generator.env);
        }
        Some(Internal::Promise(promise)) => {
            for value in promise.values() {
                v.value(value);
            }
        }
        Some(Internal::ListFormat { .. } | Internal::PluralRules(_)) => {}
        Some(Internal::Collator(collator)) => {
            v.string(collator.locale);
            v.value(collator.bound_compare);
        }
        Some(Internal::Service { bound, .. }) => v.value(*bound),
        Some(Internal::Locale(tag)) => v.value(Value::string(*tag)),
        Some(Internal::ModuleEvaluation(graph)) => graph.trace(v),
        Some(Internal::ArrayFromAsync(state)) => {
            for value in state.values() {
                v.value(value);
            }
        }
        Some(Internal::Captures(values)) => {
            for &value in values.iter() {
                v.value(value);
            }
        }
        Some(Internal::WindowProxy(window)) => v.value(Value::object(*window)),
        Some(Internal::Proxy { target, handler }) => {
            for o in [target, handler].into_iter().flatten() {
                v.value(Value::object(*o));
            }
        }
        Some(Internal::Arguments { env, .. }) => v.env(*env),
        Some(Internal::ModuleNamespace(exports, env)) => {
            v.env(*env);
            for &(key, binding) in exports.iter() {
                if let PropertyKey::String(name) = key {
                    v.string(name);
                }
                binding.trace(v);
            }
        }
        Some(Internal::TypedArray { buffer, .. } | Internal::DataView { buffer, .. }) => {
            v.value(Value::object(*buffer));
        }
        Some(Internal::Bound { target, this, args }) => {
            v.value(Value::object(*target));
            v.value(*this);
            for &value in args.iter() {
                v.value(value);
            }
        }
        Some(Internal::ArrayBuffer(data)) => {
            if let Some(owner) = data.wasm_owner() {
                v.value(Value::object(owner));
            }
        }
        Some(Internal::HostState { state, trace, .. }) => {
            if let Some(trace) = trace {
                trace(state.as_ref(), &mut |value| v.value(value));
            }
        }
        // The target is weak: cleared after marking if nothing else
        // reaches it.
        Some(Internal::WeakRef(_)) => v.weak_ref(index),
        Some(Internal::WeakMap(_)) => v.weak_map(index),
        Some(Internal::Registry {
            callback,
            cells,
            pending,
        }) => {
            v.value(*callback);
            for cell in cells {
                v.value(cell.held);
            }
            for &held in pending {
                v.value(held);
            }
            v.registry(index);
        }
    }
}

impl Marker<'_> {
    fn trace_gray(&mut self, gray: Gray) {
        let heap = self.heap;
        match gray {
            Gray::Object(index) => visit_object(heap, index, heap.objects.get(index), self),
            Gray::Env(index) => heap.envs.get(index).trace(self),
            Gray::Code(index) => heap.codes.get(index).trace(self),
        }
    }

    /// Trace an old cell's fields without marking it: a remembered-set
    /// entry in a minor collection.
    pub(crate) fn trace_object_fields(&mut self, index: u32) {
        let heap = self.heap;
        if let Some(object) = heap.objects.try_get(index) {
            visit_object(heap, index, object, self);
        }
    }

    /// Trace a closure cell's fields.
    pub(crate) fn trace_closure(&mut self, index: u32) {
        if let Some(closure) = self.heap.closures.try_get(index).copied() {
            self.code(closure.code);
            self.env(closure.env);
            self.value(closure.this);
            self.value(closure.home);
        }
    }

    /// Whether a weakly held value is known live so far.
    fn live(&self, value: Value) -> bool {
        is_live(self.heap, &self.st.marks, self.minor, value)
    }

    /// Mark everything reachable from the worklist, asking `host` for the
    /// edges of host objects and treating weak-map entries as ephemerons:
    /// a value is marked only once its key is. Repeats until nothing new
    /// is found.
    pub(crate) fn drain(&mut self, host: &mut dyn HostTracer) {
        loop {
            while let Some(gray) = self.st.work.pop() {
                self.trace_gray(gray);
            }
            while let Some((object, data)) = self.st.hosts.pop() {
                host.trace_object(object, data, &mut |value| self.value(value));
            }
            if !self.st.work.is_empty() {
                continue;
            }
            self.st.progress = false;
            let heap = self.heap;
            for at in 0..self.st.weak_maps.len() {
                let map = heap.objects.get(self.st.weak_maps[at]);
                if let Some(Internal::WeakMap(entries)) = map.internal() {
                    for (&key, &value) in entries {
                        if self.live(Value::from_raw(key)) {
                            self.value(value);
                        }
                    }
                }
            }
            if !self.st.progress {
                return;
            }
        }
    }

    /// Trace from the worklist until `budget` more values were visited or
    /// nothing is left. Ephemerons wait for the cycle's atomic finish.
    /// Returns whether the worklist is empty.
    pub(crate) fn drain_bounded(&mut self, budget: usize, host: &mut dyn HostTracer) -> bool {
        let stop = self.st.work_done.saturating_add(budget);
        loop {
            if let Some(gray) = self.st.work.pop() {
                self.trace_gray(gray);
            } else if let Some((object, data)) = self.st.hosts.pop() {
                host.trace_object(object, data, &mut |value| self.value(value));
            } else {
                return true;
            }
            if self.st.work_done >= stop {
                return self.st.work.is_empty() && self.st.hosts.is_empty();
            }
        }
    }
}

/// Clear dead weak targets, drop dead weak-map entries and queue the held
/// values of dead registry targets, while every cell is still readable.
/// Marking is complete, so held values moved to `pending` are already
/// marked.
pub(crate) fn fix_weak(heap: &mut Heap, st: &mut MarkState, minor: bool) {
    for list in [&mut st.weak_refs, &mut st.weak_maps, &mut st.registries] {
        list.sort_unstable();
        list.dedup();
    }
    let marks = &st.marks;
    for &index in &st.weak_refs {
        let dead = match heap.objects.get(index).internal() {
            Some(Internal::WeakRef(target)) => !is_live(heap, marks, minor, *target),
            _ => false,
        };
        if dead {
            if let Some(Internal::WeakRef(target)) =
                heap.objects.get_mut_unlogged(index).internal_mut()
            {
                *target = Value::UNINITIALIZED;
            }
        }
    }
    for &index in &st.weak_maps {
        let dead: Vec<u64> = match heap.objects.get(index).internal() {
            Some(Internal::WeakMap(entries)) => entries
                .keys()
                .copied()
                .filter(|&key| !is_live(heap, marks, minor, Value::from_raw(key)))
                .collect(),
            _ => continue,
        };
        if let Some(Internal::WeakMap(entries)) =
            heap.objects.get_mut_unlogged(index).internal_mut()
        {
            for key in dead {
                entries.remove(&key);
            }
            if entries.capacity() > 2 * entries.len() + 8 {
                entries.shrink_to_fit();
            }
        }
    }
    for &index in &st.registries {
        let verdicts: Vec<(bool, bool)> = match heap.objects.get(index).internal() {
            Some(Internal::Registry { cells, .. }) => cells
                .iter()
                .map(|cell| {
                    (
                        is_live(heap, marks, minor, cell.target),
                        is_live(heap, marks, minor, cell.token),
                    )
                })
                .collect(),
            _ => continue,
        };
        if let Some(Internal::Registry { cells, pending, .. }) =
            heap.objects.get_mut_unlogged(index).internal_mut()
        {
            let mut verdicts = verdicts.into_iter();
            cells.retain_mut(|cell| {
                let (target, token) = verdicts.next().unwrap_or((true, true));
                if !target {
                    pending.push(cell.held);
                    return false;
                }
                if !token {
                    cell.token = Value::UNINITIALIZED;
                }
                true
            });
        }
    }
}

/// Recount the open iterators of every reachable table from the iterator
/// objects that survive (major collections only).
pub(crate) fn recount_iterators(heap: &mut Heap, st: &mut MarkState) {
    st.tables.sort_unstable();
    st.tables.dedup();
    st.iterators.sort_unstable();
    st.iterators.dedup();
    for &index in &st.tables {
        if let Some(Internal::Table(table)) = heap.objects.get_mut_unlogged(index).internal_mut() {
            table.iterators = 0;
        }
    }
    for &index in &st.iterators {
        let table = match heap.objects.get(index).internal() {
            Some(Internal::Iterator { target, kind, .. }) if kind.walks_table() => {
                target.as_object()
            }
            _ => None,
        };
        let Some(table) = table else { continue };
        if let Some(Internal::Table(table)) = heap.objects.get_mut_unlogged(table.0).internal_mut()
        {
            table.iterators += 1;
        }
    }
}

/// Budget charge per weak-map entry or registry cell.
pub(crate) const WEAK_ENTRY_BYTES: usize = 24;

/// Bytes an object is charged for: the header, its slots and elements,
/// and the out-of-line dictionary and sparse entries.
pub(crate) fn object_footprint(object: &Object) -> usize {
    let mut bytes =
        std::mem::size_of::<Object>() + 8 * (object.slots.len() + object.elements.len());
    if let Some(extra) = &object.extra {
        if let Some(d) = &extra.dictionary {
            bytes += 48 * (d.entries.len() - d.holes as usize);
        }
        if let Some(sparse) = &extra.sparse {
            bytes += 48 * sparse.len();
        }
        bytes += match &extra.internal {
            Some(Internal::WeakMap(entries)) => WEAK_ENTRY_BYTES * entries.len(),
            Some(Internal::Bound { args, .. }) => 8 * args.len(),
            Some(Internal::Arguments { slots, .. }) => 4 * slots.len(),
            Some(Internal::ModuleNamespace(exports, _)) => std::mem::size_of_val(exports.as_ref()),
            Some(Internal::ArrayBuffer(data)) => data.storage_bytes(),
            Some(Internal::Table(table)) => table.footprint(),
            Some(Internal::Helper(helper)) => {
                std::mem::size_of::<super::object::Helper>() + 8 * helper.items.len()
            }
            Some(Internal::Generator(generator)) => {
                std::mem::size_of::<super::object::Generator>()
                    + 8 * generator.registers.len()
                    + std::mem::size_of::<super::object::AsyncRequest>() * generator.queue.len()
            }
            Some(Internal::Promise(promise)) => {
                std::mem::size_of::<super::object::PromiseRecord>()
                    + std::mem::size_of::<super::object::Reaction>()
                        * (promise.fulfill_reactions.len() + promise.reject_reactions.len())
            }
            Some(Internal::ModuleEvaluation(graph)) => graph.footprint(),
            Some(Internal::ArrayFromAsync(state)) => std::mem::size_of_val(state.as_ref()),
            Some(Internal::ImportRequest(request)) => request.footprint(),
            Some(Internal::Captures(values)) => 8 * values.len(),
            Some(Internal::HostIndexed(data)) => data.footprint(),
            Some(Internal::HostState { bytes, .. }) => *bytes,
            Some(Internal::Service { bytes, .. }) => *bytes as usize,
            Some(Internal::Collator(collator)) => std::mem::size_of_val(&**collator),
            Some(Internal::PluralRules(rules)) => std::mem::size_of_val(&**rules),
            Some(Internal::RegExp { matcher, .. }) => matcher.footprint(),
            Some(Internal::Registry { cells, pending, .. }) => {
                WEAK_ENTRY_BYTES * cells.len() + 8 * pending.len()
            }
            _ => 0,
        };
    }
    bytes
}

/// Bytes a string cell is charged for.
pub(crate) fn string_footprint(cell: &std::cell::OnceCell<JsStr>) -> usize {
    std::mem::size_of::<JsStr>() + cell.get().map_or(ROPE_BYTES, JsStr::storage_bytes)
}

/// Bytes a BigInt cell is charged for.
pub(crate) fn bigint_footprint(b: &BigInt) -> usize {
    std::mem::size_of::<BigInt>() + b.storage_bytes()
}

/// The part of the live footprint outside the nursery arenas (strings,
/// BigInts, objects, environments and closures): atoms, symbols, shapes,
/// host roots and interfaces, code, stacks and transient charges.
pub(crate) fn fixed_footprint(heap: &Heap) -> usize {
    let atoms = (heap.atoms.len() + heap.atom_next.len()) * ATOM_BYTES;
    let symbols = heap.symbols.live() * std::mem::size_of::<Symbol>();
    let shapes = (heap.shapes.len() - 1) * 64;
    let roots = heap.roots.live * HOST_ROOT_BYTES;
    let host_interfaces = heap.host_interfaces.len() * HOST_INTERFACE_BYTES;
    let codes: usize = heap.codes.iter().map(|(_, c)| c.code_bytes()).sum();
    atoms
        + symbols
        + shapes
        + roots
        + codes
        + host_interfaces
        + heap.stack_bytes
        + heap.transient_bytes
}

/// Bytes the live heap is charged for, computed from scratch.
fn live_footprint(heap: &Heap) -> usize {
    let strings: usize = heap.strings.iter().map(|(_, s)| string_footprint(s)).sum();
    let bigints: usize = heap.bigints.iter().map(|(_, b)| bigint_footprint(b)).sum();
    let objects: usize = heap.objects.iter().map(|(_, o)| object_footprint(o)).sum();
    let envs: usize = heap.envs.iter().map(|(_, e)| e.footprint()).sum();
    let closures = heap.closures.live() * std::mem::size_of::<Closure>();
    strings + bigints + objects + envs + closures + fixed_footprint(heap)
}

/// Rebuild the atom table without freed strings. Chains keep their order,
/// so lookups behave as before.
pub(crate) fn sweep_atoms(heap: &mut Heap, marks: &BitSet) {
    let heads = std::mem::take(&mut heap.atoms);
    let mut next = std::mem::take(&mut heap.atom_next);
    let mut interned = BitSet::with_capacity(heap.strings.extent());
    for (hash, head) in heads {
        let mut last: Option<StringId> = None;
        let mut current = Some(head);
        while let Some(id) = current {
            current = next.remove(&id);
            if !marks.get(id.0) {
                continue;
            }
            interned.insert(id.0);
            match last {
                None => heap.atoms.insert(hash, id),
                Some(prev) => heap.atom_next.insert(prev, id),
            };
            last = Some(id);
        }
    }
    heap.interned = interned;
    heap.atoms.shrink_to_fit();
    heap.atom_next.shrink_to_fit();
}

/// Set the budget to `target` bytes charged.
pub(crate) fn set_budget(heap: &mut Heap, target: usize) {
    let used = heap.budget.used();
    if target <= used {
        let _ = heap.budget.release(used - target);
    } else {
        let _ = heap.budget.charge(target - used);
    }
}

impl Agent {
    /// Whether the heap has grown enough since the last collection that
    /// the caller should collect at its next safe point. With the
    /// generational collector this also asks for minor collections and
    /// for the steps of an incremental major cycle (ADR 0116).
    pub fn should_collect(&self) -> bool {
        let heap = &self.heap;
        if heap.gc_stress {
            return true;
        }
        if !heap.generational_active() {
            return heap.bytes_used() >= heap.gc_threshold;
        }
        incremental::step_due(heap)
    }

    /// Collect at the next safe point, whatever the heap's growth: for a
    /// host whose own resources (such as documents) run out before the
    /// heap does. Native code cannot collect itself.
    pub fn request_collection(&mut self) {
        self.heap.gc_threshold = 0;
    }

    /// Report every root to `marker`: the agent's names, well-known
    /// symbols and intrinsics, other realms, host interfaces and roots,
    /// the interpreter's state and `roots`.
    pub(crate) fn mark_roots(&self, marker: &mut impl Tracer, roots: Roots<'_>) {
        let heap = &self.heap;
        for name in self.names.all() {
            marker.string(name);
        }
        for symbol in self.symbols.all() {
            marker.value(Value::symbol(symbol));
        }
        for object in self.intrinsics.all() {
            marker.value(Value::object(object));
        }
        // Realms that are not running. The running realm's entry is
        // stale but still names live objects of that realm.
        for record in &self.realms {
            for object in record.intrinsics.all() {
                marker.value(Value::object(object));
            }
            marker.env(record.global_env);
        }
        for &prototype in heap.host_interfaces.values() {
            marker.value(Value::object(prototype));
        }
        for &object in &heap.html_dda {
            marker.value(Value::object(object));
        }
        for value in heap.roots.values() {
            marker.value(value);
        }
        for &value in roots.values {
            marker.value(value);
        }
        for &env in roots.envs {
            marker.env(env);
        }
        for &code in roots.codes {
            marker.code(code);
        }
        marker.env(self.global_env);
        for statics in &self.regexp_legacy {
            marker.value(statics.input);
            marker.value(statics.subject);
        }
        self.vm.trace(marker);
    }

    /// Collect everything not reachable from the agent's intrinsics, the
    /// host root table and `roots`. Every handle the caller still uses
    /// must be reachable from one of them: a collected cell's index is
    /// reused, and reading a freed one panics. When an execution host is
    /// attached, use its joint collector while host objects are live.
    ///
    /// This is always the full stop-the-world reference collector
    /// (ADR 0016); it abandons an incremental cycle in progress.
    pub fn collect_garbage(&mut self, roots: Roots<'_>) -> GcStats {
        self.collect_garbage_with(roots, &mut NoHost)
    }

    /// [`Agent::collect_garbage`] for an embedder with host objects:
    /// `host` adds its own roots, reports the edges of each reachable host
    /// object, and learns which host objects were collected.
    pub fn collect_garbage_with(&mut self, roots: Roots<'_>, host: &mut dyn HostTracer) -> GcStats {
        let started = self.heap.gc_clock.map(|clock| clock());
        // A full collection decides every cell itself: the marks of an
        // unfinished cycle and the cells a lazy sweep has not reached
        // are simply redone.
        self.heap.abandon_cycle();
        let heap = &self.heap;
        let mut marker = Marker {
            heap,
            st: MarkState::sized(heap),
            minor: false,
        };
        self.mark_roots(&mut marker, roots);
        host.roots(&mut |value| marker.value(value));
        marker.drain(host);
        let mut st = marker.st;

        let heap = &mut self.heap;
        let bytes_before = heap.bytes_used();
        fix_weak(heap, &mut st, false);
        // Only iterators that survive hold a table's positions.
        recount_iterators(heap, &mut st);
        let marks = st.marks;
        {
            let objects = &marks.objects;
            heap.traced_states.retain(|&index| objects.get(index));
        }
        let mut finalized = Vec::new();
        let objects_freed = heap.objects.sweep_with(&marks.objects, |object| {
            if let Some(Internal::Host(data)) = object.internal() {
                finalized.push(*data);
            }
        });
        let stats = GcStats {
            bytes_before,
            bytes_after: 0,
            objects_freed,
            strings_freed: heap.strings.sweep(&marks.strings),
            symbols_freed: heap.symbols.sweep(&marks.symbols),
            bigints_freed: heap.bigints.sweep(&marks.bigints),
            envs_freed: heap.envs.sweep(&marks.envs),
            shapes_freed: heap.shapes.sweep(&marks.shapes),
            codes_freed: heap.codes.sweep(&marks.codes),
        };
        heap.closures.sweep(&marks.closures);
        sweep_atoms(heap, &marks.strings);
        // Ropes that died or were flattened no longer need their halves.
        let strings = &heap.strings;
        heap.ropes.retain(|&index, _| {
            strings
                .try_get(index)
                .is_some_and(|cell| cell.get().is_none())
        });
        if heap.ropes.capacity() > 2 * heap.ropes.len() + 64 {
            heap.ropes.shrink_to_fit();
        }
        // Every survivor is old and nothing needs remembering.
        heap.reset_generations();
        heap.settle_after_collection();
        let live = live_footprint(heap);
        // Charges between collections are estimates of the same costs, so
        // the budget restarts from the exact live footprint.
        set_budget(heap, live);
        heap.gc_threshold = next_threshold(heap.bytes_used(), heap.byte_limit());
        heap.collections += 1;
        heap.last_gc_alloc = heap.allocated_bytes();
        heap.record_pause(GcPauseKind::Full, started);
        for data in finalized {
            host.finalize(data);
        }
        GcStats {
            bytes_after: heap.bytes_used(),
            ..stats
        }
    }

    /// Keep `value` alive across collections until [`Agent::unroot`].
    pub fn root(&mut self, value: Value) -> Result<HostRoot, OutOfMemory> {
        let heap = &mut self.heap;
        heap.charge(HOST_ROOT_BYTES)?;
        let roots = &mut heap.roots;
        let index = match roots.free.pop() {
            Some(index) => index,
            None => {
                let index = u32::try_from(roots.entries.len()).map_err(|_| OutOfMemory)?;
                roots.entries.push((0, None));
                index
            }
        };
        let entry = &mut roots.entries[index as usize];
        entry.1 = Some(value);
        roots.live += 1;
        Ok(HostRoot {
            index,
            generation: entry.0,
        })
    }

    /// The value behind a host root, or `None` once it was unrooted.
    pub fn rooted(&self, root: HostRoot) -> Option<Value> {
        match self.heap.roots.entries.get(root.index as usize) {
            Some(&(generation, value)) if generation == root.generation => value,
            _ => None,
        }
    }

    /// Release a host root. Returns `false` if it was already released.
    pub fn unroot(&mut self, root: HostRoot) -> bool {
        let heap = &mut self.heap;
        let Some(entry) = heap.roots.entries.get_mut(root.index as usize) else {
            return false;
        };
        if entry.0 != root.generation || entry.1.is_none() {
            return false;
        }
        entry.1 = None;
        // A slot whose generation would wrap is retired, never reused.
        if let Some(generation) = entry.0.checked_add(1) {
            entry.0 = generation;
            heap.roots.free.push(root.index);
        }
        heap.roots.live -= 1;
        let _ = heap.budget.release(HOST_ROOT_BYTES);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_sets_grow_and_report_fresh_bits() {
        let mut bits = BitSet::with_capacity(10);
        assert!(!bits.get(3));
        assert!(bits.insert(3));
        assert!(!bits.insert(3));
        assert!(bits.get(3));
        assert!(bits.insert(1000));
        assert!(bits.get(1000));
        assert!(!bits.get(999));
    }

    #[test]
    fn thresholds_scale_with_the_live_heap_and_respect_the_limit() {
        assert_eq!(next_threshold(0, 1 << 30), MIN_GC_THRESHOLD);
        assert_eq!(next_threshold(10 << 20, 1 << 30), 20 << 20);
        let limit = 16 << 20;
        assert_eq!(next_threshold(10 << 20, limit), limit / 8 * 7);
        assert_eq!(next_threshold(15 << 20, limit), 15 << 20);
        assert_eq!(initial_threshold(1000), 1000);
    }
}
