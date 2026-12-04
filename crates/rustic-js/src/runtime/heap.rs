//! The heap: typed arenas indexed by `u32`, with every allocation charged
//! to a byte budget (ADR 0015). The mark/sweep collector over these arenas
//! is in `gc.rs` (JS-03); freed cells go on a free list so live indices
//! never move.

use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::rc::Rc;

use rustic_base::Budget;

pub(crate) use super::arena::{Arena, Track};
use super::bigint::BigInt;
use super::env::{EnvId, Environment};
use super::gc::{BitSet, HostRoots};
use super::object::{Closure, FLAG_PROTOTYPE, Object};
use super::shape::{PropertyKey, ShapeTable};
use super::string::JsStr;
use super::value::{BigIntId, ObjectId, StringId, SymbolId, Value};
use crate::vm::bytecode::{CodeId, FunctionCode};

/// The heap ran out of its byte budget or of `u32` indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfMemory;

/// Default heap budget: 256 MiB.
pub const DEFAULT_HEAP_BYTES: usize = 256 * 1024 * 1024;

/// A symbol: its description, if any.
#[derive(Clone, Debug)]
pub struct Symbol {
    /// `[[Description]]`.
    pub description: Option<StringId>,
    /// A class's private name (`#x`): a property key that reflection
    /// never lists and that script never holds as a value.
    pub private: bool,
    /// In the global symbol registry (`Symbol.for`), under its
    /// description.
    pub registered: bool,
}

/// One agent's heap.
#[derive(Debug)]
pub struct Heap {
    /// String contents. An empty cell is a rope that has not been
    /// flattened yet: its halves are in `ropes`.
    pub(crate) strings: Arena<OnceCell<JsStr>>,
    /// The halves of ropes by string index. An entry whose cell has been
    /// flattened is stale and goes at the next collection.
    pub(crate) ropes: HashMap<u32, Rope>,
    /// Bytes of ropes flattened since the last collection. Flattening
    /// happens behind `&self`, so it cannot charge the budget itself.
    rope_bytes: Cell<usize>,
    /// Bytes of interpreter stacks (value and frame stack capacity)
    /// charged to the budget (TD-102).
    pub(crate) stack_bytes: usize,
    /// Bytes charged for parse trees while they are compiled (TD-102).
    pub(crate) transient_bytes: usize,
    #[cfg(debug_assertions)]
    late_flattens: Cell<usize>,
    /// Interned strings by content hash; collisions chain through
    /// `atom_next`.
    pub(crate) atoms: HashMap<u64, StringId>,
    pub(crate) atom_next: HashMap<StringId, StringId>,
    /// Which strings are atoms, so a string value that already is one
    /// becomes a property key without hashing its contents.
    pub(crate) interned: BitSet,
    hasher: RandomState,
    pub(crate) symbols: Arena<Symbol>,
    pub(crate) bigints: Arena<BigInt>,
    pub(crate) objects: Arena<Object>,
    pub(crate) shapes: ShapeTable,
    pub(crate) envs: Arena<Environment>,
    pub(crate) closures: Arena<Closure>,
    /// Compiled functions. The `Rc` lets a running frame read its code
    /// while the heap is borrowed mutably; liveness is still decided by
    /// the collector alone.
    pub(crate) codes: Arena<Rc<FunctionCode>>,
    pub(crate) roots: HostRoots,
    /// Interface prototypes owned by their host realm, independent of globals.
    pub(crate) host_interfaces: HashMap<(u16, &'static str), ObjectId>,
    /// Objects with `[[IsHTMLDDA]]` (§B.3.6, `document.all`): kept alive,
    /// and few, so the checks in `ToBoolean`, `typeof` and `==` cost a
    /// length test when there are none.
    pub(crate) html_dda: Vec<ObjectId>,
    pub(crate) budget: Budget,
    /// Collect once `bytes_used` reaches this (see `gc.rs`).
    pub(crate) gc_threshold: usize,
    pub(crate) collections: u64,
    /// Ask for a collection at every safe point (GC stress testing).
    pub(crate) gc_stress: bool,
    /// Bumped whenever a named property of a prototype object changes or
    /// an object's prototype is replaced: what an inline cache learned
    /// by walking a prototype chain holds only within one value of this.
    pub(crate) proto_epoch: u32,
    /// The running realm: new objects record it (see `Agent::create_realm`).
    pub(crate) realm: u16,
    /// A realm's intrinsics are being created: its objects take
    /// consecutive indices and carry `FLAG_INTRINSIC`.
    pub(crate) creating_intrinsics: bool,
    /// The most bytes ever charged at once.
    peak_bytes: usize,
    /// Every byte ever charged, freed or not.
    allocated_bytes: u64,
    /// A monotonic clock in nanoseconds for timing collections, if the
    /// embedder wants pauses measured.
    pub(crate) gc_clock: Option<fn() -> u64>,
    pub(crate) gc_pause_nanos: u64,
    pub(crate) gc_pause_max_nanos: u64,
    /// Every pause timed while a clock was set, in order (see
    /// [`Heap::gc_pauses`]).
    pub(crate) gc_pauses: Vec<GcPause>,
    /// Which collector runs at safe points.
    pub(crate) gc_mode: GcMode,
    /// An execution host is attached: its joint collector is full and
    /// stop-the-world, so generations are not kept (ADR 0116).
    pub(crate) host_attached: bool,
    /// The state of an incremental major cycle.
    pub(crate) cycle: super::gc::Cycle,
    /// `allocated_bytes` at the last collection step: the nursery and
    /// slice pacing count from here.
    pub(crate) last_gc_alloc: u64,
    /// Objects whose traced host state (`Internal::HostState` with a
    /// visitor) can change behind a shared reference, out of the write
    /// barrier's sight: always remembered, and rescanned at the end of a
    /// major cycle.
    pub(crate) traced_states: Vec<u32>,
    /// Minor collections done.
    pub(crate) minor_collections: u64,
    /// Incremental major cycles completed.
    pub(crate) major_cycles: u64,
    /// Steps taken in stress mode, to interleave minors and majors.
    pub(crate) stress_tick: u64,
    /// Run the heap verifier after every collector step (tests).
    pub(crate) verify_steps: bool,
    /// Bytes of dead cells' storage handed to the background sweeper.
    pub(crate) background_freed: u64,
}

/// Which collector runs at the agent's own safe points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GcMode {
    /// Every collection is a full stop-the-world mark/sweep (ADR 0016):
    /// the reference collector, kept for verification and differential
    /// testing.
    Reference,
    /// Minor collections of a nursery plus incremental major cycles
    /// (ADR 0116).
    #[default]
    Generational,
}

/// What kind of work one collector pause did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GcPauseKind {
    /// A full stop-the-world collection (the reference collector).
    Full,
    /// A minor (nursery) collection.
    Minor,
    /// A bounded incremental step of a major cycle: marking or lazy sweeping.
    Slice,
    /// The atomic end of an incremental major cycle (root rescan, remaining
    /// marking, weak fix-ups).
    Finish,
}

/// One timed collector pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcPause {
    /// What the pause did.
    pub kind: GcPauseKind,
    /// How long it took, in nanoseconds.
    pub nanos: u64,
}

/// The two halves of a concatenation that has not been copied yet.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rope {
    left: StringId,
    right: StringId,
    /// Length in code units.
    len: u32,
    /// Whether some part holds a unit above 255.
    wide: bool,
}

/// Budget charge for a rope's halves, on top of its string cell.
pub(crate) const ROPE_BYTES: usize = 40;

/// Concatenations shorter than this many units are copied at once: a
/// rope would cost more than the copy.
const ROPE_MIN_UNITS: usize = 256;

impl Heap {
    /// Whether this heap can be copied into a new agent (the realm
    /// startup snapshot, TD-267): it holds no compiled code (whose inline
    /// caches and JIT state belong to one heap), no host roots or host
    /// interfaces, and no collection is in progress.
    pub(crate) fn snapshot_ready(&self) -> bool {
        self.codes.live() == 0
            && matches!(self.cycle, super::gc::Cycle::Idle)
            && !self.host_attached
            && self.roots.is_empty()
            && self.html_dda.is_empty()
            && self.host_interfaces.is_empty()
    }

    /// A copy of this heap for a new agent, cell for cell, so every handle
    /// into it means the same value in the copy; `None` unless
    /// [`Heap::snapshot_ready`]. The copy shares the original's string
    /// hash seed.
    pub(crate) fn snapshot_copy(&self) -> Option<Heap> {
        if !self.snapshot_ready() {
            return None;
        }
        let mut budget = Budget::new(self.budget.limit());
        budget.charge(self.budget.used()).ok()?;
        // The code arena is empty but keeps the original's barrier: new
        // compiled code must be remembered like any other new cell.
        let mut codes = Arena::default();
        codes.set_track(self.codes.track());
        Some(Heap {
            strings: self.strings.clone(),
            ropes: self.ropes.clone(),
            rope_bytes: self.rope_bytes.clone(),
            stack_bytes: self.stack_bytes,
            transient_bytes: self.transient_bytes,
            #[cfg(debug_assertions)]
            late_flattens: self.late_flattens.clone(),
            atoms: self.atoms.clone(),
            atom_next: self.atom_next.clone(),
            interned: self.interned.clone(),
            hasher: self.hasher.clone(),
            symbols: self.symbols.clone(),
            bigints: self.bigints.clone(),
            objects: self.objects.clone(),
            shapes: self.shapes.clone(),
            envs: self.envs.clone(),
            closures: self.closures.clone(),
            codes,
            roots: self.roots.clone(),
            host_interfaces: self.host_interfaces.clone(),
            html_dda: self.html_dda.clone(),
            budget,
            gc_threshold: self.gc_threshold,
            collections: self.collections,
            gc_stress: self.gc_stress,
            proto_epoch: self.proto_epoch,
            realm: self.realm,
            creating_intrinsics: self.creating_intrinsics,
            peak_bytes: self.peak_bytes,
            allocated_bytes: self.allocated_bytes,
            gc_clock: self.gc_clock,
            gc_pause_nanos: self.gc_pause_nanos,
            gc_pause_max_nanos: self.gc_pause_max_nanos,
            gc_pauses: self.gc_pauses.clone(),
            gc_mode: self.gc_mode,
            host_attached: self.host_attached,
            cycle: super::gc::Cycle::default(),
            last_gc_alloc: self.last_gc_alloc,
            traced_states: self.traced_states.clone(),
            minor_collections: self.minor_collections,
            major_cycles: self.major_cycles,
            stress_tick: self.stress_tick,
            verify_steps: self.verify_steps,
            background_freed: self.background_freed,
        })
    }

    /// Whether `o` has `[[IsHTMLDDA]]`.
    #[inline]
    pub(crate) fn is_html_dda(&self, o: ObjectId) -> bool {
        !self.html_dda.is_empty() && self.html_dda.contains(&o)
    }

    /// A heap that may hold `limit` bytes.
    pub fn new(limit: usize) -> Self {
        let mut heap = Self {
            strings: Arena::nursery(),
            ropes: HashMap::new(),
            rope_bytes: Cell::new(0),
            stack_bytes: 0,
            transient_bytes: 0,
            #[cfg(debug_assertions)]
            late_flattens: Cell::new(0),
            peak_bytes: 0,
            allocated_bytes: 0,
            gc_clock: None,
            gc_pause_nanos: 0,
            gc_pause_max_nanos: 0,
            gc_pauses: Vec::new(),
            gc_mode: GcMode::default(),
            host_attached: false,
            cycle: super::gc::Cycle::default(),
            last_gc_alloc: 0,
            traced_states: Vec::new(),
            minor_collections: 0,
            major_cycles: 0,
            stress_tick: 0,
            verify_steps: false,
            background_freed: 0,
            atoms: HashMap::new(),
            atom_next: HashMap::new(),
            interned: BitSet::default(),
            hasher: RandomState::new(),
            symbols: Arena::default(),
            bigints: Arena::nursery(),
            objects: Arena::nursery(),
            shapes: ShapeTable::default(),
            envs: Arena::nursery(),
            closures: Arena::nursery(),
            codes: Arena::default(),
            roots: HostRoots::default(),
            host_interfaces: HashMap::new(),
            html_dda: Vec::new(),
            budget: Budget::new(limit),
            gc_threshold: super::gc::initial_threshold(limit),
            collections: 0,
            gc_stress: false,
            proto_epoch: 0,
            realm: 0,
            creating_intrinsics: false,
        };
        heap.refresh_track();
        heap
    }

    /// Bytes charged so far.
    pub fn bytes_used(&self) -> usize {
        self.budget.used().saturating_add(self.rope_bytes.get())
    }

    /// The most bytes charged at any one time so far.
    pub fn peak_bytes(&self) -> usize {
        self.peak_bytes.max(self.bytes_used())
    }

    /// Every byte charged so far, whether or not it was freed since: a
    /// deterministic measure of allocation work.
    pub fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
            .saturating_add(self.rope_bytes.get() as u64)
    }

    /// Time collections with `clock`, a monotonic clock in nanoseconds,
    /// or stop timing them with `None`. Nothing is timed by default, so
    /// runs stay deterministic.
    pub fn set_gc_clock(&mut self, clock: Option<fn() -> u64>) {
        self.gc_clock = clock;
    }

    /// Total time spent in collections while a clock was set, in
    /// nanoseconds.
    pub fn gc_pause_nanos(&self) -> u64 {
        self.gc_pause_nanos
    }

    /// The longest single collection while a clock was set, in
    /// nanoseconds.
    pub fn gc_pause_max_nanos(&self) -> u64 {
        self.gc_pause_max_nanos
    }

    /// Choose the collector for safe points (see [`GcMode`]).
    pub fn set_gc_mode(&mut self, mode: GcMode) {
        self.gc_mode = mode;
        self.refresh_track();
    }

    /// Whether minor collections and incremental cycles run at safe
    /// points: the generational mode without an execution host.
    pub(crate) fn generational_active(&self) -> bool {
        self.gc_mode == GcMode::Generational && !self.host_attached
    }

    /// An execution host was attached (or detached).
    pub(crate) fn set_host_attached(&mut self, attached: bool) {
        self.host_attached = attached;
        self.refresh_track();
    }

    /// Make the barrier match the mode. Leaving generational collection
    /// completes a lazy sweep, abandons marking and forgets generations.
    fn refresh_track(&mut self) {
        let track = if self.generational_active() {
            Track::Generational
        } else {
            self.finish_cycle_now();
            Track::Off
        };
        if matches!(self.cycle, super::gc::Cycle::Idle) {
            self.set_track_all(track);
        }
    }

    /// Set what every arena's barrier records.
    pub(crate) fn set_track_all(&mut self, track: Track) {
        self.strings.set_track(track);
        self.symbols.set_track(track);
        self.bigints.set_track(track);
        self.objects.set_track(track);
        self.envs.set_track(track);
        self.closures.set_track(track);
        self.codes.set_track(track);
    }

    /// Every cell is old and nothing is remembered.
    pub(crate) fn reset_generations(&mut self) {
        self.strings.reset_generations();
        self.symbols.reset_generations();
        self.bigints.reset_generations();
        self.objects.reset_generations();
        self.envs.reset_generations();
        self.closures.reset_generations();
        self.codes.reset_generations();
    }

    /// Run the heap verifier after every collector step, panicking on the
    /// first broken invariant (tests and fuzzing).
    pub fn set_gc_verify(&mut self, on: bool) {
        self.verify_steps = on;
    }

    /// Minor collections done so far.
    pub fn minor_collections(&self) -> u64 {
        self.minor_collections
    }

    /// Incremental major cycles completed so far.
    pub fn major_cycles(&self) -> u64 {
        self.major_cycles
    }

    /// Whether an incremental major cycle is marking or sweeping.
    pub fn gc_cycle_active(&self) -> bool {
        !matches!(self.cycle, super::gc::Cycle::Idle)
    }

    /// Bytes of dead cells' storage released on the background sweeper
    /// thread so far.
    pub fn background_freed_bytes(&self) -> u64 {
        self.background_freed
    }

    /// Store a tagged template's object in its code's site: the one heap
    /// store made through a `Cell`, so it notes the barrier itself.
    pub(crate) fn set_template_object(&mut self, code: CodeId, site: usize, object: Value) {
        self.codes.note_write(code.0);
        self.codes.get(code.0).templates[site].object.set(object);
    }

    /// The collector that runs at safe points.
    pub fn gc_mode(&self) -> GcMode {
        self.gc_mode
    }

    /// Every pause timed while a clock was set (see
    /// [`Heap::set_gc_clock`]), oldest first, for pause distributions.
    pub fn gc_pauses(&self) -> &[GcPause] {
        &self.gc_pauses
    }

    /// Record a timed pause that started at `started` (clock nanos).
    pub(crate) fn record_pause(&mut self, kind: GcPauseKind, started: Option<u64>) {
        if let (Some(clock), Some(started)) = (self.gc_clock, started) {
            let pause = clock().saturating_sub(started);
            self.gc_pause_nanos = self.gc_pause_nanos.saturating_add(pause);
            self.gc_pause_max_nanos = self.gc_pause_max_nanos.max(pause);
            // A pause log is opt-in (a clock is set) and one entry per
            // collection: far smaller than the collections it describes.
            self.gc_pauses.push(GcPause { kind, nanos: pause });
        }
    }

    /// Whether flattened ropes have pushed the heap past its limit. The
    /// interpreter checks this at its safe points.
    pub(crate) fn over_limit(&self) -> bool {
        self.bytes_used() > self.budget.limit()
    }

    /// The budget was reset to the live footprint by a collection.
    pub(crate) fn settle_after_collection(&mut self) {
        self.allocated_bytes = self
            .allocated_bytes
            .saturating_add(self.rope_bytes.get() as u64);
        self.rope_bytes.set(0);
    }

    /// The byte limit.
    pub fn byte_limit(&self) -> usize {
        self.budget.limit()
    }

    /// Charge `bytes` against the budget.
    pub(crate) fn charge(&mut self, bytes: usize) -> Result<(), OutOfMemory> {
        let pending = self.rope_bytes.get();
        if pending != 0
            && self
                .bytes_used()
                .checked_add(bytes)
                .is_none_or(|total| total > self.budget.limit())
        {
            return Err(OutOfMemory);
        }
        self.budget.charge(bytes).map_err(|_| OutOfMemory)?;
        self.allocated_bytes = self.allocated_bytes.saturating_add(bytes as u64);
        let used = self.budget.used().saturating_add(pending);
        if used > self.peak_bytes {
            self.peak_bytes = used;
        }
        Ok(())
    }

    /// Charge `bytes` held outside the heap for a while (a parse tree
    /// being compiled) until [`Heap::release_transient`].
    pub(crate) fn charge_transient(&mut self, bytes: usize) -> Result<(), OutOfMemory> {
        self.charge(bytes)?;
        self.transient_bytes += bytes;
        Ok(())
    }

    /// Release a [`Heap::charge_transient`] charge.
    pub(crate) fn release_transient(&mut self, bytes: usize) {
        self.transient_bytes -= bytes;
        let _ = self.budget.release(bytes);
    }

    // ---- strings ----------------------------------------------------

    /// Store a new string.
    pub fn alloc_string(&mut self, s: JsStr) -> Result<StringId, OutOfMemory> {
        self.charge(std::mem::size_of::<JsStr>() + s.storage_bytes())?;
        Ok(StringId(self.strings.alloc(OnceCell::from(s))?))
    }

    /// The concatenation of two strings. A long result is a rope: its
    /// units are copied only when something first reads them, so
    /// appending in a loop is linear in the final length.
    pub fn concat(&mut self, a: StringId, b: StringId) -> Result<StringId, OutOfMemory> {
        let (left_len, right_len) = (self.string_len(a), self.string_len(b));
        if left_len == 0 {
            return Ok(b);
        }
        if right_len == 0 {
            return Ok(a);
        }
        let total = left_len.checked_add(right_len).ok_or(OutOfMemory)?;
        if total < ROPE_MIN_UNITS {
            let joined = self.string(a).concat(self.string(b));
            return self.alloc_string(joined);
        }
        let len = u32::try_from(total).map_err(|_| OutOfMemory)?;
        let wide = self.string_is_wide(a) || self.string_is_wide(b);
        // The flat copy is made behind `&self` and cannot fail, so there
        // must be room for it now.
        let flat_bytes = if wide {
            total.checked_mul(2).ok_or(OutOfMemory)?
        } else {
            total
        };
        if self
            .bytes_used()
            .checked_add(flat_bytes)
            .is_none_or(|needed| needed > self.budget.limit())
        {
            return Err(OutOfMemory);
        }
        self.charge(std::mem::size_of::<JsStr>() + ROPE_BYTES)?;
        let id = self.strings.alloc(OnceCell::new())?;
        self.ropes.insert(
            id,
            Rope {
                left: a,
                right: b,
                len,
                wide,
            },
        );
        Ok(StringId(id))
    }

    /// The length of a string in code units, without flattening a rope.
    pub fn string_len(&self, id: StringId) -> usize {
        match self.strings.get(id.0).get() {
            Some(flat) => flat.len(),
            None => self.ropes[&id.0].len as usize,
        }
    }

    fn string_is_wide(&self, id: StringId) -> bool {
        match self.strings.get(id.0).get() {
            Some(flat) => matches!(flat, JsStr::Utf16(_)),
            None => self.ropes[&id.0].wide,
        }
    }

    /// The halves of a rope that has not been flattened, for the
    /// collector.
    pub(crate) fn rope_halves(&self, id: StringId) -> Option<(StringId, StringId)> {
        if self.strings.get(id.0).get().is_some() {
            return None;
        }
        self.ropes.get(&id.0).map(|rope| (rope.left, rope.right))
    }

    /// Whether the flat copy of rope `id` fits what is left of the
    /// budget with room to spare.
    pub(crate) fn rope_fits(&self, id: StringId) -> bool {
        let Some(rope) = self.ropes.get(&id.0) else {
            return false;
        };
        let bytes = (rope.len as usize) << usize::from(rope.wide);
        let room = self.budget.limit().saturating_sub(self.bytes_used());
        bytes <= room / 2
    }

    /// Copy a rope's leaves, left to right, without recursion: a string
    /// built by appending is a chain as deep as it has parts.
    fn flat_copy(&self, id: StringId) -> JsStr {
        let rope = self.ropes[&id.0];
        let mut narrow: Vec<u8> = Vec::new();
        let mut units: Vec<u16> = Vec::new();
        if rope.wide {
            units.reserve_exact(rope.len as usize);
        } else {
            narrow.reserve_exact(rope.len as usize);
        }
        let mut pending = vec![rope.right, rope.left];
        while let Some(part) = pending.pop() {
            match self.strings.get(part.0).get() {
                Some(JsStr::Latin1(bytes)) if rope.wide => {
                    units.extend(bytes.iter().map(|&b| u16::from(b)));
                }
                Some(JsStr::Latin1(bytes)) => narrow.extend_from_slice(bytes),
                // A rope with a wide part is itself wide.
                Some(JsStr::Utf16(wide)) => units.extend_from_slice(wide),
                None => {
                    let inner = self.ropes[&part.0];
                    pending.push(inner.right);
                    pending.push(inner.left);
                }
            }
        }
        if rope.wide {
            JsStr::Utf16(units.into())
        } else {
            JsStr::Latin1(narrow.into())
        }
    }

    /// Store a string from Rust text.
    pub fn alloc_str(&mut self, text: &str) -> Result<StringId, OutOfMemory> {
        self.alloc_string(JsStr::from_text(text))
    }

    /// The contents of a string. A rope not yet flattened with
    /// [`Heap::flatten`] is flattened here, behind `&self`, and its copy
    /// is charged late (at the next allocation or safe point): code that
    /// can fail flattens first (TD-116).
    pub fn string(&self, id: StringId) -> &JsStr {
        self.strings.get(id.0).get_or_init(|| {
            let flat = self.flat_copy(id);
            self.rope_bytes
                .set(self.rope_bytes.get().saturating_add(flat.storage_bytes()));
            #[cfg(debug_assertions)]
            self.late_flattens.set(self.late_flattens.get() + 1);
            flat
        })
    }

    /// Flatten rope `id` now, charging its flat copy first: past the
    /// limit this fails instead of copying (TD-116). Flat strings are
    /// left alone.
    pub fn flatten(&mut self, id: StringId) -> Result<(), OutOfMemory> {
        if self.strings.get(id.0).get().is_some() {
            return Ok(());
        }
        let rope = self.ropes[&id.0];
        self.charge((rope.len as usize) << usize::from(rope.wide))?;
        let flat = self.flat_copy(id);
        let _ = self.strings.get(id.0).set(flat);
        Ok(())
    }

    /// Flatten a rope during a collection, which resets the budget to
    /// the live footprint (the copy included) when it ends.
    pub(crate) fn flatten_in_collection(&self, id: StringId) {
        let _ = self.strings.get(id.0).get_or_init(|| self.flat_copy(id));
    }

    /// Ropes flattened behind `&self` by [`Heap::string`] (debug builds),
    /// for tests that check every read path flattens first.
    #[cfg(debug_assertions)]
    pub fn late_flattens(&self) -> usize {
        self.late_flattens.get()
    }

    /// Whether two strings have the same contents, without flattening
    /// either.
    pub(crate) fn strings_equal(&self, a: StringId, b: StringId) -> bool {
        if a == b {
            return true;
        }
        if self.string_len(a) != self.string_len(b) {
            return false;
        }
        match (self.strings.get(a.0).get(), self.strings.get(b.0).get()) {
            (Some(x), Some(y)) => x == y,
            _ => self.units_of(a).eq(self.units_of(b)),
        }
    }

    /// The code units of a string, read through a rope's leaves without
    /// flattening it.
    fn units_of(&self, id: StringId) -> impl Iterator<Item = u16> + '_ {
        let mut pending = vec![id];
        std::iter::from_fn(move || {
            while let Some(part) = pending.pop() {
                match self.strings.get(part.0).get() {
                    Some(flat) => return Some(flat.units()),
                    None => {
                        let rope = self.ropes[&part.0];
                        pending.push(rope.right);
                        pending.push(rope.left);
                    }
                }
            }
            None
        })
        .flatten()
    }

    pub(crate) fn content_hash(&self, s: &JsStr) -> u64 {
        self.hasher.hash_one(s)
    }

    /// The interned copy of `s`: equal contents always give the same id, so
    /// property keys compare by id. Interned strings are shared, never
    /// mutated.
    pub fn intern(&mut self, s: &JsStr) -> Result<StringId, OutOfMemory> {
        let hash = self.content_hash(s);
        let mut current = self.atoms.get(&hash).copied();
        let mut last = None;
        while let Some(id) = current {
            if self.string(id) == s {
                return Ok(id);
            }
            last = Some(id);
            current = self.atom_next.get(&id).copied();
        }
        self.charge(ATOM_BYTES)?;
        let id = self.alloc_string(s.clone())?;
        self.interned.insert(id.0);
        // The atom table and shapes name atoms outside the traced graph,
        // so an atom is never young.
        self.strings.tenure(id.0);
        match last {
            None => self.atoms.insert(hash, id),
            Some(last) => self.atom_next.insert(last, id),
        };
        Ok(id)
    }

    /// Intern Rust text.
    pub fn intern_str(&mut self, text: &str) -> Result<StringId, OutOfMemory> {
        self.intern(&JsStr::from_text(text))
    }

    /// The property key for a string in the heap: an array index or an
    /// atom. A string that is already an atom is not hashed again.
    pub fn key_for_string(&mut self, id: StringId) -> Result<PropertyKey, OutOfMemory> {
        self.flatten(id)?;
        if self.interned.get(id.0) {
            return Ok(match self.string(id).array_index() {
                Some(index) => PropertyKey::Index(index),
                None => PropertyKey::String(id),
            });
        }
        let contents = self.string(id).clone();
        self.key_for(&contents)
    }

    /// The property key for string contents: an array index or an atom.
    pub fn key_for(&mut self, s: &JsStr) -> Result<PropertyKey, OutOfMemory> {
        match s.array_index() {
            Some(index) => Ok(PropertyKey::Index(index)),
            None => Ok(PropertyKey::String(self.intern(s)?)),
        }
    }

    /// The property key for Rust text.
    pub fn key(&mut self, text: &str) -> Result<PropertyKey, OutOfMemory> {
        self.key_for(&JsStr::from_text(text))
    }

    // ---- symbols and BigInts ---------------------------------------

    /// A new unique symbol.
    pub fn alloc_symbol(&mut self, description: Option<StringId>) -> Result<SymbolId, OutOfMemory> {
        self.charge(std::mem::size_of::<Symbol>())?;
        Ok(SymbolId(self.symbols.alloc(Symbol {
            description,
            private: false,
            registered: false,
        })?))
    }

    /// A fresh symbol for the global registry, keyed by `key`.
    pub(crate) fn alloc_registered_symbol(
        &mut self,
        key: StringId,
    ) -> Result<SymbolId, OutOfMemory> {
        self.charge(std::mem::size_of::<Symbol>())?;
        Ok(SymbolId(self.symbols.alloc(Symbol {
            description: Some(key),
            private: false,
            registered: true,
        })?))
    }

    /// A fresh private name described by `description` (`#x`).
    pub(crate) fn alloc_private_name(
        &mut self,
        description: StringId,
    ) -> Result<SymbolId, OutOfMemory> {
        self.charge(std::mem::size_of::<Symbol>())?;
        Ok(SymbolId(self.symbols.alloc(Symbol {
            description: Some(description),
            private: true,
            registered: false,
        })?))
    }

    /// A symbol's record.
    pub fn symbol(&self, id: SymbolId) -> &Symbol {
        self.symbols.get(id.0)
    }

    /// Store a BigInt.
    pub fn alloc_bigint(&mut self, b: BigInt) -> Result<BigIntId, OutOfMemory> {
        self.charge(std::mem::size_of::<BigInt>() + b.storage_bytes())?;
        Ok(BigIntId(self.bigints.alloc(b)?))
    }

    /// A BigInt's value.
    pub fn bigint(&self, id: BigIntId) -> &BigInt {
        self.bigints.get(id.0)
    }

    // ---- objects ----------------------------------------------------

    /// Store a new object.
    pub(crate) fn alloc_object(&mut self, mut object: Object) -> Result<ObjectId, OutOfMemory> {
        self.charge(std::mem::size_of::<Object>())?;
        object.realm = self.realm;
        if let Some(proto) = object.proto() {
            // A flag, not an edge: no barrier.
            self.objects
                .get_mut_unlogged(proto.0)
                .set_flag(FLAG_PROTOTYPE, true);
        }
        if self.creating_intrinsics {
            object.set_flag(super::object::FLAG_INTRINSIC, true);
            return Ok(ObjectId(self.objects.alloc_at_end(object)?));
        }
        Ok(ObjectId(self.objects.alloc(object)?))
    }

    /// An object.
    pub(crate) fn object(&self, id: ObjectId) -> &Object {
        self.objects.get(id.0)
    }

    /// An object, mutably.
    pub(crate) fn object_mut(&mut self, id: ObjectId) -> &mut Object {
        self.objects.get_mut(id.0)
    }

    /// Live objects.
    pub fn object_count(&self) -> usize {
        self.objects.live()
    }

    /// Live strings, atoms included.
    pub fn string_count(&self) -> usize {
        self.strings.live()
    }

    /// Live environment records.
    pub fn env_count(&self) -> usize {
        self.envs.live()
    }

    /// Store an environment record.
    pub(crate) fn alloc_env(&mut self, env: Environment) -> Result<EnvId, OutOfMemory> {
        self.charge(std::mem::size_of::<Environment>())?;
        Ok(EnvId(self.envs.alloc(env)?))
    }

    /// An environment record.
    pub(crate) fn env(&self, id: EnvId) -> &Environment {
        self.envs.get(id.0)
    }

    /// An environment record, mutably.
    pub(crate) fn env_mut(&mut self, id: EnvId) -> &mut Environment {
        self.envs.get_mut(id.0)
    }

    /// Note that a named property of `o` is about to change. If `o` is a
    /// prototype, inherited lookups other objects cached are stale.
    #[inline]
    pub(crate) fn note_named_change(&mut self, o: ObjectId) {
        if self.objects.get(o.0).has_flag(FLAG_PROTOTYPE) {
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
    }

    // ---- compiled code ------------------------------------------------

    /// Store a compiled function.
    pub(crate) fn alloc_code(&mut self, code: FunctionCode) -> Result<CodeId, OutOfMemory> {
        self.charge(code.code_bytes())?;
        Ok(CodeId(self.codes.alloc(Rc::new(code))?))
    }

    /// The closure of a function object compiled from source.
    pub(crate) fn closure(&self, f: ObjectId) -> Option<Closure> {
        self.object(f)
            .closure_index()
            .map(|index| *self.closures.get(index))
    }

    /// The closure of a function object, mutably.
    pub(crate) fn closure_mut(&mut self, f: ObjectId) -> Option<&mut Closure> {
        let index = self.object(f).closure_index()?;
        Some(self.closures.get_mut(index))
    }

    /// A compiled function.
    pub(crate) fn code(&self, id: CodeId) -> &Rc<FunctionCode> {
        self.codes.get(id.0)
    }

    /// Live compiled functions.
    pub fn code_count(&self) -> usize {
        self.codes.live()
    }

    /// The bytes charged for live compiled functions and the number of
    /// instructions they hold.
    pub fn code_stats(&self) -> (usize, usize) {
        self.codes.iter().fold((0, 0), |(bytes, ops), (_, code)| {
            (bytes + code.code_bytes(), ops + code.ops.len())
        })
    }

    /// Live shapes, the root included.
    pub fn shape_count(&self) -> usize {
        self.shapes.len()
    }

    /// Stress mode: [`Agent::should_collect`](super::Agent::should_collect)
    /// answers yes at every safe point, so a collection runs as often as the
    /// embedder can run one. Tests use it to find handles that are not
    /// rooted.
    pub fn set_gc_stress(&mut self, on: bool) {
        self.gc_stress = on;
    }

    /// Completed collections.
    pub fn collections(&self) -> u64 {
        self.collections
    }
}

/// Budget charge for an atom's table entries, on top of its string.
pub(crate) const ATOM_BYTES: usize = 24;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_deduplicates_across_representations() {
        let mut heap = Heap::new(DEFAULT_HEAP_BYTES);
        let a = heap.intern_str("width").unwrap();
        let b = heap
            .intern(&JsStr::from_units(
                &"width".encode_utf16().collect::<Vec<_>>(),
            ))
            .unwrap();
        assert_eq!(a, b);
        assert_ne!(a, heap.intern_str("height").unwrap());
        let wide = heap.intern_str("€").unwrap();
        assert_eq!(wide, heap.intern_str("€").unwrap());
        assert_eq!(heap.key("7").unwrap(), PropertyKey::Index(7));
        assert_eq!(
            heap.key("07").unwrap(),
            PropertyKey::String(heap.intern_str("07").unwrap())
        );
    }

    #[test]
    fn allocations_are_charged_and_bounded() {
        let mut heap = Heap::new(200);
        let before = heap.bytes_used();
        heap.alloc_str("abcd").unwrap();
        let header = std::mem::size_of::<JsStr>();
        assert_eq!(heap.bytes_used() - before, header + 4);
        assert_eq!(heap.alloc_str(&"x".repeat(500)), Err(OutOfMemory));
        // A failed allocation charges nothing.
        assert_eq!(heap.bytes_used() - before, header + 4);
    }
}
