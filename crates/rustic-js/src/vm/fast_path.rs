//! Interpreter fast paths: bytecode quickening, superinstruction fusion, and
//! polymorphic inline caches (`PERF-02` / `perf.interpreter`).
//!
//! This module provides:
//! - Adaptive bytecode quickening ([`QuickenedOp`]) with in-place fallback
//!   de-quickening when runtime type, overflow, shape, or callee guards fail.
//! - A bounded single-pass peephole optimizer ([`SuperinstructionPass`]) that
//!   fuses hot bytecode sequences into superinstructions while preserving exact
//!   jump targets and observable register/local state.
//! - Bounded inline caches ([`PropertyIc`], [`CallIc`]) following the four-state
//!   lattice [`IcState`]: `Uninitialized -> Monomorphic -> Polymorphic (<= 4) -> Megamorphic`,
//!   with epoch-tracked invalidation on shape mutation.
//! - Deterministic differential execution comparing the unquickened reference
//!   interpreter against the quickened + IC fast path for bit-exact observable
//!   equivalence.

use std::collections::BTreeMap;
use std::fmt;

/// Maximum distinct entries held in a polymorphic inline cache before
/// transitioning to [`IcState::Megamorphic`].
pub const MAX_POLY_ENTRIES: usize = 4;

/// Identifier of an object shape (hidden class).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShapeId(pub u32);

/// Identifier of an interned property key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PropertyKeyId(pub u32);

/// Slot offset within an object's property storage for a given shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SlotIndex(pub u32);

/// Identifier of a callable function / closure target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CalleeId(pub u32);

/// Handle referencing an object inside a [`FastRuntime`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectHandle(pub u32);

/// Resolved call target cached by [`CallIc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TargetEntry {
    /// Index into the runtime's function table.
    pub function_index: u32,
    /// Expected argument count for fast-path validation.
    pub expected_argc: u16,
}

/// Bounds governing fast-path compilation, inline-cache tables, and execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FastPathLimits {
    /// Maximum instructions permitted in a single [`QuickenedProgram`].
    pub max_ops: usize,
    /// Maximum registers per activation frame.
    pub max_registers: u16,
    /// Maximum local variable slots per activation frame.
    pub max_locals: u16,
    /// Maximum property inline-cache sites per VM instance.
    pub max_property_ic_sites: usize,
    /// Maximum call inline-cache sites per VM instance.
    pub max_call_ic_sites: usize,
    /// Maximum instruction dispatches permitted in a single run.
    pub max_steps: u64,
    /// Maximum nested call depth.
    pub max_call_depth: usize,
}

impl Default for FastPathLimits {
    fn default() -> Self {
        Self {
            max_ops: 65_536,
            max_registers: 1024,
            max_locals: 1024,
            max_property_ic_sites: 16_384,
            max_call_ic_sites: 16_384,
            max_steps: 10_000_000,
            max_call_depth: 128,
        }
    }
}

/// Errors produced during fast-path optimization, IC management, or execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FastPathError {
    /// Instruction count exceeds [`FastPathLimits::max_ops`].
    OpsLimitExceeded {
        /// Number of instructions provided.
        count: usize,
        /// Configured upper bound.
        max: usize,
    },
    /// Register count exceeds [`FastPathLimits::max_registers`].
    RegisterLimitExceeded {
        /// Requested registers.
        count: u16,
        /// Configured upper bound.
        max: u16,
    },
    /// Local slot count exceeds [`FastPathLimits::max_locals`].
    LocalLimitExceeded {
        /// Requested locals.
        count: u16,
        /// Configured upper bound.
        max: u16,
    },
    /// Inline-cache site count or index exceeds configured limits.
    IcLimitExceeded {
        /// Requested site index or count.
        requested: usize,
        /// Configured upper bound.
        max: usize,
    },
    /// A jump instruction targets an out-of-bounds instruction index.
    InvalidJumpTarget {
        /// Program counter of the jump instruction.
        pc: usize,
        /// Invalid jump target.
        target: u32,
        /// Program length.
        len: usize,
    },
    /// A register, local, constant, or argument slice index is out of bounds.
    InvalidOperand {
        /// Program counter of the offending instruction.
        pc: usize,
        /// Human-readable description of the invalid operand.
        detail: &'static str,
    },
    /// Execution exceeded [`FastPathLimits::max_steps`].
    StepLimitExceeded {
        /// Maximum steps allowed.
        max_steps: u64,
    },
    /// Call nesting exceeded [`FastPathLimits::max_call_depth`].
    CallDepthExceeded {
        /// Maximum call depth allowed.
        max_depth: usize,
    },
    /// Attempted to invoke a non-callable value or unknown callee.
    NotCallable,
    /// Attempted to access an unknown object handle.
    InvalidObject(ObjectHandle),
    /// Differential execution detected a mismatch between reference and fast path.
    DifferentialMismatch,
}

impl fmt::Display for FastPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpsLimitExceeded { count, max } => {
                write!(f, "program op count {count} exceeds limit {max}")
            }
            Self::RegisterLimitExceeded { count, max } => {
                write!(f, "register count {count} exceeds limit {max}")
            }
            Self::LocalLimitExceeded { count, max } => {
                write!(f, "local count {count} exceeds limit {max}")
            }
            Self::IcLimitExceeded { requested, max } => {
                write!(f, "inline-cache request {requested} exceeds limit {max}")
            }
            Self::InvalidJumpTarget { pc, target, len } => {
                write!(
                    f,
                    "invalid jump target {target} at pc {pc} for program length {len}"
                )
            }
            Self::InvalidOperand { pc, detail } => {
                write!(f, "invalid operand at pc {pc}: {detail}")
            }
            Self::StepLimitExceeded { max_steps } => {
                write!(f, "execution exceeded step limit {max_steps}")
            }
            Self::CallDepthExceeded { max_depth } => {
                write!(f, "call depth exceeded limit {max_depth}")
            }
            Self::NotCallable => f.write_str("attempted to call a non-callable value"),
            Self::InvalidObject(handle) => write!(f, "invalid object handle {}", handle.0),
            Self::DifferentialMismatch => {
                f.write_str("quickened fast path diverged from reference interpreter")
            }
        }
    }
}

impl std::error::Error for FastPathError {}

/// Counters tracking quickening, superinstructions, and inline-cache behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastPathMetrics {
    /// Instructions specialized in place at runtime.
    pub quickenings: u64,
    /// Fast-path executions of specialized quickened ops.
    pub quickened_hits: u64,
    /// Fallback de-quickenings when a type, overflow, shape, or callee guard failed.
    pub dequickens: u64,
    /// Signed 32-bit integer arithmetic overflows that fell back to IEEE-754 `f64`.
    pub overflow_fallbacks: u64,
    /// Superinstructions created by [`SuperinstructionPass`].
    pub fused_superinstructions: u64,
    /// Executions of fused superinstructions.
    pub superinstruction_hits: u64,
    /// Property inline-cache hits.
    pub property_ic_hits: u64,
    /// Property inline-cache misses.
    pub property_ic_misses: u64,
    /// Property inline-cache lattice transitions.
    pub property_ic_transitions: u64,
    /// Property inline-cache invalidations caused by shape mutations.
    pub property_ic_invalidations: u64,
    /// Call inline-cache hits.
    pub call_ic_hits: u64,
    /// Call inline-cache misses.
    pub call_ic_misses: u64,
    /// Call inline-cache lattice transitions.
    pub call_ic_transitions: u64,
    /// Total instruction dispatches executed.
    pub ops_executed: u64,
}

/// Canonical quiet-NaN bit pattern used for deterministic IEEE-754 comparison.
pub const CANONICAL_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;

/// Value representation executed by [`QuickenedProgram`] and the reference
/// differential interpreter.
#[derive(Clone, Debug, PartialEq)]
pub enum FastValue {
    /// ECMAScript `undefined`.
    Undefined,
    /// ECMAScript `null`.
    Null,
    /// ECMAScript Boolean.
    Bool(bool),
    /// Signed 32-bit integer fast-path representation of an ECMAScript Number.
    Int32(i32),
    /// General IEEE-754 double-precision ECMAScript Number.
    Float64(f64),
    /// ECMAScript String.
    Str(String),
    /// Reference to an object in [`FastRuntime`].
    Object(ObjectHandle),
    /// Reference to a callable closure/function in [`FastRuntime`].
    Closure(CalleeId),
}

impl FastValue {
    /// Converts a numeric [`FastValue`] to canonical IEEE-754 `f64` bits.
    ///
    /// Both `Int32(n)` and `Float64(n as f64)` produce identical bits for the
    /// same mathematical number, while `-0.0` and `+0.0` remain distinct and
    /// all `NaN` values canonicalize to [`CANONICAL_NAN_BITS`].
    pub fn canonical_number_bits(&self) -> Option<u64> {
        match *self {
            Self::Int32(n) => Some(f64::from(n).to_bits()),
            Self::Float64(f) => {
                if f.is_nan() {
                    Some(CANONICAL_NAN_BITS)
                } else {
                    Some(f.to_bits())
                }
            }
            _ => None,
        }
    }

    /// Returns `true` if `self` and `other` represent bit-exact identical
    /// ECMAScript observable values (including `-0.0` vs `+0.0` and canonical `NaN`).
    pub fn bit_eq(&self, other: &Self) -> bool {
        if let Some(a) = self.canonical_number_bits() {
            if let Some(b) = other.canonical_number_bits() {
                return a == b;
            }
            return false;
        }
        match (self, other) {
            (Self::Undefined, Self::Undefined) => true,
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            (Self::Closure(a), Self::Closure(b)) => a == b,
            _ => false,
        }
    }

    /// ECMAScript `ToBoolean` conversion.
    pub fn to_boolean(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int32(n) => *n != 0,
            Self::Float64(f) => *f != 0.0 && !f.is_nan(),
            Self::Str(s) => !s.is_empty(),
            Self::Object(_) | Self::Closure(_) => true,
        }
    }

    /// Converts this value to an IEEE-754 `f64` using ECMAScript `ToNumber` rules
    /// for primitive operands.
    pub fn to_f64(&self) -> f64 {
        match self {
            Self::Undefined => f64::NAN,
            Self::Null => 0.0,
            Self::Bool(true) => 1.0,
            Self::Bool(false) => 0.0,
            Self::Int32(n) => f64::from(*n),
            Self::Float64(f) => *f,
            Self::Str(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    0.0
                } else {
                    trimmed.parse::<f64>().unwrap_or(f64::NAN)
                }
            }
            Self::Object(_) | Self::Closure(_) => f64::NAN,
        }
    }

    /// Formats this value as an ECMAScript string for `+` concatenation fallback.
    pub fn to_js_string(&self) -> String {
        match self {
            Self::Undefined => String::from("undefined"),
            Self::Null => String::from("null"),
            Self::Bool(true) => String::from("true"),
            Self::Bool(false) => String::from("false"),
            Self::Int32(n) => n.to_string(),
            Self::Float64(f) => {
                if f.is_nan() {
                    String::from("NaN")
                } else if *f == 0.0 {
                    String::from("0")
                } else if f.is_infinite() {
                    if f.is_sign_positive() {
                        String::from("Infinity")
                    } else {
                        String::from("-Infinity")
                    }
                } else {
                    f.to_string()
                }
            }
            Self::Str(s) => s.clone(),
            Self::Object(_) => String::from("[object Object]"),
            Self::Closure(_) => String::from("function () { [native code] }"),
        }
    }
}

/// Inline-cache state lattice:
/// `Uninitialized -> Monomorphic -> Polymorphic (<= 4) -> Megamorphic`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IcState<E: Copy> {
    /// Cache site has never been populated or was invalidated.
    #[default]
    Uninitialized,
    /// Cache site has seen exactly one entry.
    Monomorphic(E),
    /// Cache site has seen between 2 and [`MAX_POLY_ENTRIES`] distinct entries.
    Polymorphic {
        /// Fixed inline storage for polymorphic entries (`0..len` are `Some`).
        entries: [Option<E>; MAX_POLY_ENTRIES],
        /// Active number of populated entries (`2..=MAX_POLY_ENTRIES`).
        len: u8,
    },
    /// Cache site exceeded [`MAX_POLY_ENTRIES`] distinct entries and falls back
    /// to generic lookup without further specialization.
    Megamorphic,
}

impl<E: Copy> IcState<E> {
    /// Returns `true` when the site is [`IcState::Uninitialized`].
    pub fn is_uninitialized(&self) -> bool {
        matches!(self, Self::Uninitialized)
    }

    /// Returns `true` when the site is [`IcState::Monomorphic`].
    pub fn is_monomorphic(&self) -> bool {
        matches!(self, Self::Monomorphic(_))
    }

    /// Returns `true` when the site is [`IcState::Polymorphic`].
    pub fn is_polymorphic(&self) -> bool {
        matches!(self, Self::Polymorphic { .. })
    }

    /// Returns `true` when the site is [`IcState::Megamorphic`].
    pub fn is_megamorphic(&self) -> bool {
        matches!(self, Self::Megamorphic)
    }

    /// Number of cached entries stored in this state (`0` for uninitialized or megamorphic).
    pub fn len(&self) -> usize {
        match *self {
            Self::Uninitialized | Self::Megamorphic => 0,
            Self::Monomorphic(_) => 1,
            Self::Polymorphic { len, .. } => usize::from(len),
        }
    }

    /// Returns `true` if no entries are currently cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Transition reported by an inline-cache update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IcTransition {
    /// State stayed at the same lattice tier (or entry was refreshed in place).
    Unchanged,
    /// `Uninitialized -> Monomorphic`.
    ToMonomorphic,
    /// `Monomorphic -> Polymorphic` or additional entry added within `Polymorphic`.
    ToPolymorphic,
    /// `Polymorphic -> Megamorphic`.
    ToMegamorphic,
}

/// Entry stored in a [`PropertyIc`] site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PropertyIcEntry {
    /// Observed receiver shape.
    pub shape_id: ShapeId,
    /// Accessed property key.
    pub key: PropertyKeyId,
    /// Resolved slot offset within the receiver.
    pub slot: SlotIndex,
    /// Invalidation epoch active when this entry was recorded.
    pub epoch: u32,
}

/// Bounded table of property lookup inline caches keyed by `(ShapeId, PropertyKeyId) -> SlotIndex`.
#[derive(Clone, Debug)]
pub struct PropertyIc {
    sites: Vec<IcState<PropertyIcEntry>>,
    max_sites: usize,
    epoch: u32,
}

impl PropertyIc {
    /// Creates a new bounded property IC table with `site_count` uninitialized sites.
    pub fn new(site_count: usize, limits: &FastPathLimits) -> Result<Self, FastPathError> {
        if site_count > limits.max_property_ic_sites {
            return Err(FastPathError::IcLimitExceeded {
                requested: site_count,
                max: limits.max_property_ic_sites,
            });
        }
        Ok(Self {
            sites: vec![IcState::Uninitialized; site_count],
            max_sites: limits.max_property_ic_sites,
            epoch: 1,
        })
    }

    /// Returns the current shape-invalidation epoch.
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Returns the number of configured IC sites.
    pub fn site_count(&self) -> usize {
        self.sites.len()
    }

    /// Returns the maximum sites allowed by this table.
    pub fn max_sites(&self) -> usize {
        self.max_sites
    }

    /// Returns the current [`IcState`] for `site`, if in bounds.
    pub fn state(&self, site: u32) -> Option<&IcState<PropertyIcEntry>> {
        self.sites.get(site as usize)
    }

    /// Looks up `(shape_id, key)` at `site`.
    ///
    /// Returns `Some(slot)` on hit (updating `metrics.property_ic_hits`), or
    /// `None` on miss/megamorphic (updating `metrics.property_ic_misses`).
    pub fn lookup(
        &self,
        site: u32,
        shape_id: ShapeId,
        key: PropertyKeyId,
        metrics: &mut FastPathMetrics,
    ) -> Option<SlotIndex> {
        let state = self.sites.get(site as usize)?;
        match *state {
            IcState::Uninitialized | IcState::Megamorphic => {
                metrics.property_ic_misses = metrics.property_ic_misses.saturating_add(1);
                None
            }
            IcState::Monomorphic(entry) => {
                if entry.shape_id == shape_id && entry.key == key && entry.epoch == self.epoch {
                    metrics.property_ic_hits = metrics.property_ic_hits.saturating_add(1);
                    Some(entry.slot)
                } else {
                    metrics.property_ic_misses = metrics.property_ic_misses.saturating_add(1);
                    None
                }
            }
            IcState::Polymorphic { entries, len } => {
                let count = usize::from(len).min(MAX_POLY_ENTRIES);
                for slot_entry in entries.iter().take(count) {
                    if let Some(entry) = *slot_entry {
                        if entry.shape_id == shape_id
                            && entry.key == key
                            && entry.epoch == self.epoch
                        {
                            metrics.property_ic_hits = metrics.property_ic_hits.saturating_add(1);
                            return Some(entry.slot);
                        }
                    }
                }
                metrics.property_ic_misses = metrics.property_ic_misses.saturating_add(1);
                None
            }
        }
    }

    /// Records a resolved `(shape_id, key) -> slot` observation at `site`,
    /// advancing the [`IcState`] lattice when a new `(shape_id, key)` pair is seen.
    pub fn update(
        &mut self,
        site: u32,
        shape_id: ShapeId,
        key: PropertyKeyId,
        slot: SlotIndex,
        metrics: &mut FastPathMetrics,
    ) -> Result<IcTransition, FastPathError> {
        let idx = site as usize;
        if idx >= self.sites.len() {
            return Err(FastPathError::IcLimitExceeded {
                requested: idx.saturating_add(1),
                max: self.sites.len(),
            });
        }
        let new_entry = PropertyIcEntry {
            shape_id,
            key,
            slot,
            epoch: self.epoch,
        };
        let transition = match self.sites[idx] {
            IcState::Uninitialized => {
                self.sites[idx] = IcState::Monomorphic(new_entry);
                IcTransition::ToMonomorphic
            }
            IcState::Monomorphic(existing) => {
                if existing.epoch != self.epoch
                    || (existing.shape_id == shape_id && existing.key == key)
                {
                    self.sites[idx] = IcState::Monomorphic(new_entry);
                    IcTransition::Unchanged
                } else {
                    let mut entries = [None; MAX_POLY_ENTRIES];
                    entries[0] = Some(existing);
                    entries[1] = Some(new_entry);
                    self.sites[idx] = IcState::Polymorphic { entries, len: 2 };
                    IcTransition::ToPolymorphic
                }
            }
            IcState::Polymorphic { entries, len } => {
                // Compact live entries from the current epoch and update in place if present.
                let mut compacted = [None; MAX_POLY_ENTRIES];
                let mut write = 0usize;
                let mut replaced = false;
                let count = usize::from(len).min(MAX_POLY_ENTRIES);
                for item in entries.iter().take(count) {
                    if let Some(entry) = *item {
                        if entry.epoch == self.epoch {
                            if entry.shape_id == shape_id && entry.key == key {
                                compacted[write] = Some(new_entry);
                                replaced = true;
                            } else {
                                compacted[write] = Some(entry);
                            }
                            write += 1;
                        }
                    }
                }
                if replaced {
                    self.sites[idx] = if write == 1 {
                        IcState::Monomorphic(new_entry)
                    } else {
                        IcState::Polymorphic {
                            entries: compacted,
                            len: write as u8,
                        }
                    };
                    IcTransition::Unchanged
                } else if write == 0 {
                    self.sites[idx] = IcState::Monomorphic(new_entry);
                    IcTransition::ToMonomorphic
                } else if write < MAX_POLY_ENTRIES {
                    compacted[write] = Some(new_entry);
                    self.sites[idx] = IcState::Polymorphic {
                        entries: compacted,
                        len: (write + 1) as u8,
                    };
                    IcTransition::ToPolymorphic
                } else {
                    self.sites[idx] = IcState::Megamorphic;
                    IcTransition::ToMegamorphic
                }
            }
            IcState::Megamorphic => IcTransition::Unchanged,
        };
        if transition != IcTransition::Unchanged {
            metrics.property_ic_transitions = metrics.property_ic_transitions.saturating_add(1);
        }
        Ok(transition)
    }

    /// Invalidates every cached entry referencing `shape_id` and bumps the
    /// shape epoch so specialized [`QuickenedOp::GetPropSlot`] ops also de-quicken.
    pub fn invalidate_shape(&mut self, shape_id: ShapeId, metrics: &mut FastPathMetrics) {
        self.bump_epoch();
        metrics.property_ic_invalidations = metrics.property_ic_invalidations.saturating_add(1);
        for state in &mut self.sites {
            match *state {
                IcState::Uninitialized | IcState::Megamorphic => {}
                IcState::Monomorphic(mut entry) => {
                    if entry.shape_id == shape_id {
                        *state = IcState::Uninitialized;
                    } else {
                        entry.epoch = self.epoch;
                        *state = IcState::Monomorphic(entry);
                    }
                }
                IcState::Polymorphic { entries, len } => {
                    let mut kept = [None; MAX_POLY_ENTRIES];
                    let mut write = 0usize;
                    let count = usize::from(len).min(MAX_POLY_ENTRIES);
                    for item in entries.iter().take(count) {
                        if let Some(mut entry) = *item {
                            if entry.shape_id != shape_id {
                                entry.epoch = self.epoch;
                                kept[write] = Some(entry);
                                write += 1;
                            }
                        }
                    }
                    *state = match write {
                        0 => IcState::Uninitialized,
                        1 => match kept[0] {
                            Some(only) => IcState::Monomorphic(only),
                            None => IcState::Uninitialized,
                        },
                        n => IcState::Polymorphic {
                            entries: kept,
                            len: n as u8,
                        },
                    };
                }
            }
        }
    }

    /// Resets every property IC site to [`IcState::Uninitialized`] and bumps the epoch.
    pub fn invalidate_all(&mut self, metrics: &mut FastPathMetrics) {
        self.bump_epoch();
        metrics.property_ic_invalidations = metrics.property_ic_invalidations.saturating_add(1);
        self.sites.fill(IcState::Uninitialized);
    }

    fn bump_epoch(&mut self) {
        if let Some(next) = self.epoch.checked_add(1) {
            self.epoch = next;
        } else {
            // Exhausted u32 epoch: clear all sites and restart at epoch 1 so
            // no stale epoch can ever alias.
            self.sites.fill(IcState::Uninitialized);
            self.epoch = 1;
        }
    }
}

/// Entry stored in a [`CallIc`] site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallIcEntry {
    /// Observed callee identity.
    pub callee_id: CalleeId,
    /// Resolved target entry.
    pub target: TargetEntry,
}

/// Bounded table of call-site inline caches keyed by `CalleeId -> TargetEntry`.
#[derive(Clone, Debug)]
pub struct CallIc {
    sites: Vec<IcState<CallIcEntry>>,
    max_sites: usize,
}

impl CallIc {
    /// Creates a new bounded call IC table with `site_count` uninitialized sites.
    pub fn new(site_count: usize, limits: &FastPathLimits) -> Result<Self, FastPathError> {
        if site_count > limits.max_call_ic_sites {
            return Err(FastPathError::IcLimitExceeded {
                requested: site_count,
                max: limits.max_call_ic_sites,
            });
        }
        Ok(Self {
            sites: vec![IcState::Uninitialized; site_count],
            max_sites: limits.max_call_ic_sites,
        })
    }

    /// Returns the number of configured call IC sites.
    pub fn site_count(&self) -> usize {
        self.sites.len()
    }

    /// Returns the maximum sites allowed by this table.
    pub fn max_sites(&self) -> usize {
        self.max_sites
    }

    /// Returns the current [`IcState`] for `site`, if in bounds.
    pub fn state(&self, site: u32) -> Option<&IcState<CallIcEntry>> {
        self.sites.get(site as usize)
    }

    /// Looks up `callee_id` at `site`.
    pub fn lookup(
        &self,
        site: u32,
        callee_id: CalleeId,
        metrics: &mut FastPathMetrics,
    ) -> Option<TargetEntry> {
        let state = self.sites.get(site as usize)?;
        match *state {
            IcState::Uninitialized | IcState::Megamorphic => {
                metrics.call_ic_misses = metrics.call_ic_misses.saturating_add(1);
                None
            }
            IcState::Monomorphic(entry) => {
                if entry.callee_id == callee_id {
                    metrics.call_ic_hits = metrics.call_ic_hits.saturating_add(1);
                    Some(entry.target)
                } else {
                    metrics.call_ic_misses = metrics.call_ic_misses.saturating_add(1);
                    None
                }
            }
            IcState::Polymorphic { entries, len } => {
                let count = usize::from(len).min(MAX_POLY_ENTRIES);
                for item in entries.iter().take(count) {
                    if let Some(entry) = *item {
                        if entry.callee_id == callee_id {
                            metrics.call_ic_hits = metrics.call_ic_hits.saturating_add(1);
                            return Some(entry.target);
                        }
                    }
                }
                metrics.call_ic_misses = metrics.call_ic_misses.saturating_add(1);
                None
            }
        }
    }

    /// Records a resolved `callee_id -> target` observation at `site`.
    pub fn update(
        &mut self,
        site: u32,
        callee_id: CalleeId,
        target: TargetEntry,
        metrics: &mut FastPathMetrics,
    ) -> Result<IcTransition, FastPathError> {
        let idx = site as usize;
        if idx >= self.sites.len() {
            return Err(FastPathError::IcLimitExceeded {
                requested: idx.saturating_add(1),
                max: self.sites.len(),
            });
        }
        let new_entry = CallIcEntry { callee_id, target };
        let transition = match self.sites[idx] {
            IcState::Uninitialized => {
                self.sites[idx] = IcState::Monomorphic(new_entry);
                IcTransition::ToMonomorphic
            }
            IcState::Monomorphic(existing) => {
                if existing.callee_id == callee_id {
                    self.sites[idx] = IcState::Monomorphic(new_entry);
                    IcTransition::Unchanged
                } else {
                    let mut entries = [None; MAX_POLY_ENTRIES];
                    entries[0] = Some(existing);
                    entries[1] = Some(new_entry);
                    self.sites[idx] = IcState::Polymorphic { entries, len: 2 };
                    IcTransition::ToPolymorphic
                }
            }
            IcState::Polymorphic { mut entries, len } => {
                let count = usize::from(len).min(MAX_POLY_ENTRIES);
                for slot in entries.iter_mut().take(count) {
                    if let Some(existing) = *slot {
                        if existing.callee_id == callee_id {
                            *slot = Some(new_entry);
                            self.sites[idx] = IcState::Polymorphic { entries, len };
                            return Ok(IcTransition::Unchanged);
                        }
                    }
                }
                if count < MAX_POLY_ENTRIES {
                    entries[count] = Some(new_entry);
                    self.sites[idx] = IcState::Polymorphic {
                        entries,
                        len: (count + 1) as u8,
                    };
                    IcTransition::ToPolymorphic
                } else {
                    self.sites[idx] = IcState::Megamorphic;
                    IcTransition::ToMegamorphic
                }
            }
            IcState::Megamorphic => IcTransition::Unchanged,
        };
        if transition != IcTransition::Unchanged {
            metrics.call_ic_transitions = metrics.call_ic_transitions.saturating_add(1);
        }
        Ok(transition)
    }

    /// Resets all call IC sites to [`IcState::Uninitialized`].
    pub fn invalidate_all(&mut self) {
        self.sites.fill(IcState::Uninitialized);
    }
}

/// Register-bytecode instruction supporting adaptive quickening and
/// peephole-fused superinstructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickenedOp {
    /// Load `constants[const_idx]` into register `dst`.
    LoadConst {
        /// Destination register.
        dst: u16,
        /// Constant pool index.
        const_idx: u32,
    },
    /// Load local slot `local` into register `dst`.
    LoadLocal {
        /// Destination register.
        dst: u16,
        /// Local variable index.
        local: u16,
    },
    /// Store register `src` into local slot `local`.
    StoreLocal {
        /// Local variable index.
        local: u16,
        /// Source register.
        src: u16,
    },
    /// Load current `this` receiver into register `dst`.
    LoadThis {
        /// Destination register.
        dst: u16,
    },
    /// Generic `+` (numeric add or string concatenation).
    Add {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Generic `+ imm` against an immediate signed 32-bit integer.
    AddConst {
        /// Destination register.
        dst: u16,
        /// Source register.
        src: u16,
        /// Immediate signed 32-bit addend.
        imm: i32,
    },
    /// Generic `-`.
    Sub {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Generic `*`.
    Mul {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Generic `<`.
    Lt {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Increment `locals[local]` by `step` (with overflow fallback to `f64`).
    IncLocal {
        /// Local variable index.
        local: u16,
        /// Signed 32-bit step.
        step: i32,
    },
    /// Property load through [`PropertyIc`] site `ic_site`.
    GetProp {
        /// Destination register.
        dst: u16,
        /// Object register.
        object: u16,
        /// Property key.
        key: PropertyKeyId,
        /// Inline-cache site index.
        ic_site: u32,
    },
    /// Property store into `object[key] = value`.
    SetProp {
        /// Object register.
        object: u16,
        /// Property key.
        key: PropertyKeyId,
        /// Value register.
        value: u16,
    },
    /// Generic function call through [`CallIc`] site `ic_site`.
    Call {
        /// Destination register receiving return value.
        dst: u16,
        /// Register holding the callee closure.
        callee: u16,
        /// Starting register of contiguous call arguments.
        args_start: u16,
        /// Number of call arguments.
        argc: u16,
        /// Inline-cache site index.
        ic_site: u32,
    },
    /// Unconditional jump to `target`.
    Jump {
        /// Target instruction index.
        target: u32,
    },
    /// Conditional jump if `ToBoolean(regs[cond])` is true.
    JumpIfTrue {
        /// Condition register.
        cond: u16,
        /// Target instruction index.
        target: u32,
    },
    /// Conditional jump if `ToBoolean(regs[cond])` is false.
    JumpIfFalse {
        /// Condition register.
        cond: u16,
        /// Target instruction index.
        target: u32,
    },
    /// Conditional jump if `locals[local] < regs[limit_reg]`.
    JumpIfLocalLt {
        /// Local variable index.
        local: u16,
        /// Register holding the comparison upper bound.
        limit_reg: u16,
        /// Target instruction index.
        target: u32,
    },
    /// Return `regs[src]` from the current activation.
    Return {
        /// Source register.
        src: u16,
    },

    // --- Specialized quickened fast ops ---
    /// Specialized `Int32 + Int32` with checked overflow fallback to [`Self::Add`].
    AddInt32 {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Specialized `Int32 - Int32` with checked overflow fallback to [`Self::Sub`].
    SubInt32 {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Specialized `Int32 * Int32` with checked overflow and `-0.0` fallback to [`Self::Mul`].
    MulInt32 {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Specialized `Int32 < Int32` with fallback to [`Self::Lt`].
    LtInt32 {
        /// Destination register.
        dst: u16,
        /// Left operand register.
        lhs: u16,
        /// Right operand register.
        rhs: u16,
    },
    /// Quickened monomorphic property read guarded by `(shape_id, epoch)`.
    GetPropSlot {
        /// Destination register.
        dst: u16,
        /// Object register.
        object: u16,
        /// Property key (for fallback de-quickening).
        key: PropertyKeyId,
        /// Guarded receiver shape.
        shape_id: ShapeId,
        /// Direct slot offset in the receiver.
        slot: SlotIndex,
        /// Inline-cache site index (for fallback de-quickening).
        ic_site: u32,
        /// Shape epoch captured when quickened.
        epoch: u32,
    },
    /// Quickened monomorphic call guarded by `callee_id`.
    CallMono {
        /// Destination register.
        dst: u16,
        /// Callee register.
        callee: u16,
        /// Guarded callee identity.
        callee_id: CalleeId,
        /// Resolved target entry.
        target: TargetEntry,
        /// Starting register of call arguments.
        args_start: u16,
        /// Argument count.
        argc: u16,
        /// Inline-cache site index (for fallback de-quickening).
        ic_site: u32,
    },

    // --- Fused superinstructions ---
    /// Fused `LoadLocal { dst, local } + AddConst { dst, src: dst, imm }`.
    LoadLocalAddConst {
        /// Destination register.
        dst: u16,
        /// Local variable index.
        local: u16,
        /// Immediate signed 32-bit addend.
        imm: i32,
    },
    /// Fused `IncLocal { local, step } + JumpIfLocalLt { local, limit_reg, target }`.
    IncLocalLtJump {
        /// Local loop-counter slot.
        local: u16,
        /// Loop step.
        step: i32,
        /// Register holding the loop upper bound.
        limit_reg: u16,
        /// Jump target when incremented local `< regs[limit_reg]`.
        target: u32,
    },
    /// Fused `LoadLocal { dst, local } + GetProp { dst, object: dst, key, ic_site }`.
    LoadLocalGetProp {
        /// Destination register.
        dst: u16,
        /// Local holding the object receiver.
        local: u16,
        /// Property key.
        key: PropertyKeyId,
        /// Inline-cache site index.
        ic_site: u32,
    },
    /// Fused `LoadThis { dst } + GetProp { dst, object: dst, key, ic_site }`.
    LoadThisGetProp {
        /// Destination register.
        dst: u16,
        /// Property key.
        key: PropertyKeyId,
        /// Inline-cache site index.
        ic_site: u32,
    },
}

impl QuickenedOp {
    /// Returns the jump target of this instruction, if it is a branch or jump.
    pub fn jump_target(&self) -> Option<u32> {
        match *self {
            Self::Jump { target }
            | Self::JumpIfTrue { target, .. }
            | Self::JumpIfFalse { target, .. }
            | Self::JumpIfLocalLt { target, .. }
            | Self::IncLocalLtJump { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Returns a copy of this instruction with its jump target updated to `new_target`.
    fn with_jump_target(self, new_target: u32) -> Self {
        match self {
            Self::Jump { .. } => Self::Jump { target: new_target },
            Self::JumpIfTrue { cond, .. } => Self::JumpIfTrue {
                cond,
                target: new_target,
            },
            Self::JumpIfFalse { cond, .. } => Self::JumpIfFalse {
                cond,
                target: new_target,
            },
            Self::JumpIfLocalLt {
                local, limit_reg, ..
            } => Self::JumpIfLocalLt {
                local,
                limit_reg,
                target: new_target,
            },
            Self::IncLocalLtJump {
                local,
                step,
                limit_reg,
                ..
            } => Self::IncLocalLtJump {
                local,
                step,
                limit_reg,
                target: new_target,
            },
            other => other,
        }
    }

    /// Returns `true` if this instruction is a fused superinstruction.
    pub fn is_superinstruction(&self) -> bool {
        matches!(
            self,
            Self::LoadLocalAddConst { .. }
                | Self::IncLocalLtJump { .. }
                | Self::LoadLocalGetProp { .. }
                | Self::LoadThisGetProp { .. }
        )
    }

    /// Returns `true` if this instruction is a runtime-specialized quickened op.
    pub fn is_specialized(&self) -> bool {
        matches!(
            self,
            Self::AddInt32 { .. }
                | Self::SubInt32 { .. }
                | Self::MulInt32 { .. }
                | Self::LtInt32 { .. }
                | Self::GetPropSlot { .. }
                | Self::CallMono { .. }
        )
    }
}

/// A compiled bytecode program executable by both the reference interpreter and
/// [`QuickenedVm`].
#[derive(Clone, Debug, PartialEq)]
pub struct QuickenedProgram {
    /// Bytecode instructions.
    pub ops: Vec<QuickenedOp>,
    /// Constant pool referenced by [`QuickenedOp::LoadConst`].
    pub constants: Vec<FastValue>,
    /// Number of register slots required per frame.
    pub registers: u16,
    /// Number of local variable slots required per frame.
    pub locals: u16,
    /// Number of property IC sites referenced by this program.
    pub property_ic_sites: u32,
    /// Number of call IC sites referenced by this program.
    pub call_ic_sites: u32,
}

impl QuickenedProgram {
    /// Validates program bounds, operands, constant indices, IC sites, and jump targets.
    pub fn validate(&self, limits: &FastPathLimits) -> Result<(), FastPathError> {
        if self.ops.len() > limits.max_ops {
            return Err(FastPathError::OpsLimitExceeded {
                count: self.ops.len(),
                max: limits.max_ops,
            });
        }
        if self.registers > limits.max_registers {
            return Err(FastPathError::RegisterLimitExceeded {
                count: self.registers,
                max: limits.max_registers,
            });
        }
        if self.locals > limits.max_locals {
            return Err(FastPathError::LocalLimitExceeded {
                count: self.locals,
                max: limits.max_locals,
            });
        }
        if (self.property_ic_sites as usize) > limits.max_property_ic_sites {
            return Err(FastPathError::IcLimitExceeded {
                requested: self.property_ic_sites as usize,
                max: limits.max_property_ic_sites,
            });
        }
        if (self.call_ic_sites as usize) > limits.max_call_ic_sites {
            return Err(FastPathError::IcLimitExceeded {
                requested: self.call_ic_sites as usize,
                max: limits.max_call_ic_sites,
            });
        }

        let regs = self.registers;
        let locals = self.locals;
        let check_reg = |pc: usize, r: u16| -> Result<(), FastPathError> {
            if r >= regs {
                return Err(FastPathError::InvalidOperand {
                    pc,
                    detail: "register out of bounds",
                });
            }
            Ok(())
        };
        let check_local = |pc: usize, l: u16| -> Result<(), FastPathError> {
            if l >= locals {
                return Err(FastPathError::InvalidOperand {
                    pc,
                    detail: "local slot out of bounds",
                });
            }
            Ok(())
        };

        for (pc, op) in self.ops.iter().enumerate() {
            if let Some(target) = op.jump_target() {
                if (target as usize) >= self.ops.len() {
                    return Err(FastPathError::InvalidJumpTarget {
                        pc,
                        target,
                        len: self.ops.len(),
                    });
                }
            }
            match *op {
                QuickenedOp::LoadConst { dst, const_idx } => {
                    check_reg(pc, dst)?;
                    if (const_idx as usize) >= self.constants.len() {
                        return Err(FastPathError::InvalidOperand {
                            pc,
                            detail: "constant pool index out of bounds",
                        });
                    }
                }
                QuickenedOp::LoadLocal { dst, local } => {
                    check_reg(pc, dst)?;
                    check_local(pc, local)?;
                }
                QuickenedOp::StoreLocal { local, src } => {
                    check_local(pc, local)?;
                    check_reg(pc, src)?;
                }
                QuickenedOp::LoadThis { dst } => check_reg(pc, dst)?,
                QuickenedOp::Add { dst, lhs, rhs }
                | QuickenedOp::Sub { dst, lhs, rhs }
                | QuickenedOp::Mul { dst, lhs, rhs }
                | QuickenedOp::Lt { dst, lhs, rhs }
                | QuickenedOp::AddInt32 { dst, lhs, rhs }
                | QuickenedOp::SubInt32 { dst, lhs, rhs }
                | QuickenedOp::MulInt32 { dst, lhs, rhs }
                | QuickenedOp::LtInt32 { dst, lhs, rhs } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, lhs)?;
                    check_reg(pc, rhs)?;
                }
                QuickenedOp::AddConst { dst, src, .. } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, src)?;
                }
                QuickenedOp::IncLocal { local, .. } => check_local(pc, local)?,
                QuickenedOp::GetProp {
                    dst,
                    object,
                    ic_site,
                    ..
                }
                | QuickenedOp::GetPropSlot {
                    dst,
                    object,
                    ic_site,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, object)?;
                    if ic_site >= self.property_ic_sites {
                        return Err(FastPathError::InvalidOperand {
                            pc,
                            detail: "property IC site out of bounds",
                        });
                    }
                }
                QuickenedOp::SetProp { object, value, .. } => {
                    check_reg(pc, object)?;
                    check_reg(pc, value)?;
                }
                QuickenedOp::Call {
                    dst,
                    callee,
                    args_start,
                    argc,
                    ic_site,
                }
                | QuickenedOp::CallMono {
                    dst,
                    callee,
                    args_start,
                    argc,
                    ic_site,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_reg(pc, callee)?;
                    let end =
                        args_start
                            .checked_add(argc)
                            .ok_or(FastPathError::InvalidOperand {
                                pc,
                                detail: "call argument range overflow",
                            })?;
                    if end > regs {
                        return Err(FastPathError::InvalidOperand {
                            pc,
                            detail: "call arguments out of bounds",
                        });
                    }
                    if ic_site >= self.call_ic_sites {
                        return Err(FastPathError::InvalidOperand {
                            pc,
                            detail: "call IC site out of bounds",
                        });
                    }
                }
                QuickenedOp::Jump { .. } => {}
                QuickenedOp::JumpIfTrue { cond, .. } | QuickenedOp::JumpIfFalse { cond, .. } => {
                    check_reg(pc, cond)?;
                }
                QuickenedOp::JumpIfLocalLt {
                    local, limit_reg, ..
                }
                | QuickenedOp::IncLocalLtJump {
                    local, limit_reg, ..
                } => {
                    check_local(pc, local)?;
                    check_reg(pc, limit_reg)?;
                }
                QuickenedOp::Return { src } => check_reg(pc, src)?,
                QuickenedOp::LoadLocalAddConst { dst, local, .. } => {
                    check_reg(pc, dst)?;
                    check_local(pc, local)?;
                }
                QuickenedOp::LoadLocalGetProp {
                    dst,
                    local,
                    ic_site,
                    ..
                } => {
                    check_reg(pc, dst)?;
                    check_local(pc, local)?;
                    if ic_site >= self.property_ic_sites {
                        return Err(FastPathError::InvalidOperand {
                            pc,
                            detail: "property IC site out of bounds",
                        });
                    }
                }
                QuickenedOp::LoadThisGetProp { dst, ic_site, .. } => {
                    check_reg(pc, dst)?;
                    if ic_site >= self.property_ic_sites {
                        return Err(FastPathError::InvalidOperand {
                            pc,
                            detail: "property IC site out of bounds",
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

/// Output of [`SuperinstructionPass::optimize`].
#[derive(Clone, Debug, PartialEq)]
pub struct OptimizationReport {
    /// Optimized program with fused superinstructions and remapped jump targets.
    pub program: QuickenedProgram,
    /// Number of superinstructions fused during the pass.
    pub fused_count: usize,
}

/// Bounded single-pass peephole optimizer that fuses hot bytecode sequences into
/// [`QuickenedOp`] superinstructions while preserving basic-block leaders,
/// jump targets, and exact register/local effects.
#[derive(Clone, Copy, Debug, Default)]
pub struct SuperinstructionPass;

impl SuperinstructionPass {
    /// Creates a new superinstruction peephole pass.
    pub fn new() -> Self {
        Self
    }

    /// Runs a single bounded peephole fusion pass over `program`.
    ///
    /// Never fuses across a basic-block leader (any instruction targeted by a
    /// jump) and remaps all jump targets to their new compacted indices.
    pub fn optimize(
        &self,
        program: &QuickenedProgram,
        limits: &FastPathLimits,
    ) -> Result<OptimizationReport, FastPathError> {
        program.validate(limits)?;
        let len = program.ops.len();
        if len == 0 {
            return Ok(OptimizationReport {
                program: program.clone(),
                fused_count: 0,
            });
        }

        // Pass 0 (O(N)): identify all basic-block leaders (jump targets).
        let mut is_leader = vec![false; len];
        for op in &program.ops {
            if let Some(target) = op.jump_target() {
                is_leader[target as usize] = true;
            }
        }

        // Single peephole pass (O(N)): fuse adjacent pairs when the second
        // instruction is not a jump target and overwrites the same register so
        // no intermediate register value is observable.
        let mut new_ops = Vec::with_capacity(len);
        let mut old_to_new = vec![0u32; len];
        let mut fused_count = 0usize;
        let mut pc = 0usize;

        while pc < len {
            let new_pc =
                u32::try_from(new_ops.len()).map_err(|_| FastPathError::OpsLimitExceeded {
                    count: new_ops.len(),
                    max: limits.max_ops,
                })?;
            old_to_new[pc] = new_pc;

            if pc + 1 < len && !is_leader[pc + 1] {
                if let Some(fused) = try_fuse(program.ops[pc], program.ops[pc + 1]) {
                    old_to_new[pc + 1] = new_pc;
                    new_ops.push(fused);
                    fused_count += 1;
                    pc += 2;
                    continue;
                }
            }

            new_ops.push(program.ops[pc]);
            pc += 1;
        }

        // Remap all jump targets through `old_to_new`.
        for op in &mut new_ops {
            if let Some(old_target) = op.jump_target() {
                let remapped = old_to_new[old_target as usize];
                *op = op.with_jump_target(remapped);
            }
        }

        let optimized = QuickenedProgram {
            ops: new_ops,
            constants: program.constants.clone(),
            registers: program.registers,
            locals: program.locals,
            property_ic_sites: program.property_ic_sites,
            call_ic_sites: program.call_ic_sites,
        };
        optimized.validate(limits)?;

        Ok(OptimizationReport {
            program: optimized,
            fused_count,
        })
    }
}

fn try_fuse(first: QuickenedOp, second: QuickenedOp) -> Option<QuickenedOp> {
    match (first, second) {
        (
            QuickenedOp::LoadLocal { dst: r1, local },
            QuickenedOp::AddConst {
                dst: r2,
                src: r3,
                imm,
            },
        ) if r1 == r2 && r2 == r3 => Some(QuickenedOp::LoadLocalAddConst {
            dst: r1,
            local,
            imm,
        }),
        (
            QuickenedOp::IncLocal { local: l1, step },
            QuickenedOp::JumpIfLocalLt {
                local: l2,
                limit_reg,
                target,
            },
        ) if l1 == l2 => Some(QuickenedOp::IncLocalLtJump {
            local: l1,
            step,
            limit_reg,
            target,
        }),
        (
            QuickenedOp::LoadLocal { dst: r1, local },
            QuickenedOp::GetProp {
                dst: r2,
                object: r3,
                key,
                ic_site,
            },
        ) if r1 == r2 && r2 == r3 => Some(QuickenedOp::LoadLocalGetProp {
            dst: r1,
            local,
            key,
            ic_site,
        }),
        (
            QuickenedOp::LoadThis { dst: r1 },
            QuickenedOp::GetProp {
                dst: r2,
                object: r3,
                key,
                ic_site,
            },
        ) if r1 == r2 && r2 == r3 => Some(QuickenedOp::LoadThisGetProp {
            dst: r1,
            key,
            ic_site,
        }),
        _ => None,
    }
}

/// Object stored inside [`FastRuntime`].
#[derive(Clone, Debug, PartialEq)]
pub struct FastObject {
    /// Current hidden-class shape of this object.
    pub shape_id: ShapeId,
    /// Dense property storage indexed by [`SlotIndex`].
    pub slots: Vec<FastValue>,
}

/// Deterministic host function signature callable from [`QuickenedProgram`].
pub type FastHostFn = fn(&[FastValue]) -> FastValue;

/// Callable entry registered in [`FastRuntime`].
#[derive(Clone)]
pub enum FastCallable {
    /// Bytecode function executed in a child frame.
    Bytecode(QuickenedProgram),
    /// Deterministic native function.
    Host(FastHostFn),
}

impl fmt::Debug for FastCallable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytecode(prog) => f.debug_tuple("Bytecode").field(prog).finish(),
            Self::Host(_) => f.write_str("Host(<fn>)"),
        }
    }
}

/// Registered function metadata inside [`FastRuntime`].
#[derive(Clone, Debug)]
pub struct RegisteredFunction {
    /// Stable callee identity used by [`CallIc`].
    pub callee_id: CalleeId,
    /// Expected parameter count.
    pub expected_argc: u16,
    /// Function body.
    pub body: FastCallable,
}

/// Execution environment supplying shapes, objects, and callable functions for
/// differential reference and quickened execution.
#[derive(Clone, Debug, Default)]
pub struct FastRuntime {
    shapes: BTreeMap<ShapeId, BTreeMap<PropertyKeyId, SlotIndex>>,
    objects: Vec<FastObject>,
    functions: Vec<RegisteredFunction>,
    callee_index: BTreeMap<CalleeId, u32>,
}

impl FastRuntime {
    /// Creates an empty runtime.
    pub fn new() -> Self {
        Self::default()
    }

    /// Defines or replaces a shape mapping `PropertyKeyId -> SlotIndex`.
    pub fn define_shape(&mut self, shape_id: ShapeId, properties: &[(PropertyKeyId, SlotIndex)]) {
        let mut map = BTreeMap::new();
        for &(key, slot) in properties {
            map.insert(key, slot);
        }
        self.shapes.insert(shape_id, map);
    }

    /// Mutates an existing shape's slot layout (e.g., remapping or deleting a
    /// property) and invalidates `property_ic` if provided.
    pub fn mutate_shape(
        &mut self,
        shape_id: ShapeId,
        key: PropertyKeyId,
        new_slot: Option<SlotIndex>,
        property_ic: Option<(&mut PropertyIc, &mut FastPathMetrics)>,
    ) {
        let entry = self.shapes.entry(shape_id).or_default();
        match new_slot {
            Some(slot) => {
                entry.insert(key, slot);
            }
            None => {
                entry.remove(&key);
            }
        }
        if let Some((ic, metrics)) = property_ic {
            ic.invalidate_shape(shape_id, metrics);
        }
    }

    /// Allocates an object with the given `shape_id` and dense `slots`.
    pub fn alloc_object(&mut self, shape_id: ShapeId, slots: Vec<FastValue>) -> ObjectHandle {
        let handle = ObjectHandle(self.objects.len() as u32);
        self.objects.push(FastObject { shape_id, slots });
        handle
    }

    /// Returns a reference to an object by handle.
    pub fn object(&self, handle: ObjectHandle) -> Option<&FastObject> {
        self.objects.get(handle.0 as usize)
    }

    /// Returns a mutable reference to an object by handle.
    pub fn object_mut(&mut self, handle: ObjectHandle) -> Option<&mut FastObject> {
        self.objects.get_mut(handle.0 as usize)
    }

    /// Transitions an object to a new shape and slot layout.
    pub fn transition_object_shape(
        &mut self,
        handle: ObjectHandle,
        new_shape: ShapeId,
        new_slots: Vec<FastValue>,
    ) -> Result<(), FastPathError> {
        let obj = self
            .objects
            .get_mut(handle.0 as usize)
            .ok_or(FastPathError::InvalidObject(handle))?;
        obj.shape_id = new_shape;
        obj.slots = new_slots;
        Ok(())
    }

    /// Registers a deterministic host function and returns its [`TargetEntry`].
    pub fn register_host_fn(
        &mut self,
        callee_id: CalleeId,
        expected_argc: u16,
        func: FastHostFn,
    ) -> TargetEntry {
        let index = self.functions.len() as u32;
        self.functions.push(RegisteredFunction {
            callee_id,
            expected_argc,
            body: FastCallable::Host(func),
        });
        self.callee_index.insert(callee_id, index);
        TargetEntry {
            function_index: index,
            expected_argc,
        }
    }

    /// Registers a bytecode function and returns its [`TargetEntry`].
    pub fn register_bytecode_fn(
        &mut self,
        callee_id: CalleeId,
        expected_argc: u16,
        program: QuickenedProgram,
    ) -> TargetEntry {
        let index = self.functions.len() as u32;
        self.functions.push(RegisteredFunction {
            callee_id,
            expected_argc,
            body: FastCallable::Bytecode(program),
        });
        self.callee_index.insert(callee_id, index);
        TargetEntry {
            function_index: index,
            expected_argc,
        }
    }

    /// Resolves `(shape_id, key)` via the authoritative shape table.
    pub fn lookup_slot(&self, shape_id: ShapeId, key: PropertyKeyId) -> Option<SlotIndex> {
        self.shapes.get(&shape_id)?.get(&key).copied()
    }

    /// Resolves `callee_id` via the authoritative function table.
    pub fn lookup_callee(&self, callee_id: CalleeId) -> Option<TargetEntry> {
        let &function_index = self.callee_index.get(&callee_id)?;
        let func = self.functions.get(function_index as usize)?;
        Some(TargetEntry {
            function_index,
            expected_argc: func.expected_argc,
        })
    }

    /// Reads property `key` from `handle` using the authoritative shape table.
    pub fn get_property(
        &self,
        handle: ObjectHandle,
        key: PropertyKeyId,
    ) -> Result<FastValue, FastPathError> {
        let obj = self
            .objects
            .get(handle.0 as usize)
            .ok_or(FastPathError::InvalidObject(handle))?;
        match self.lookup_slot(obj.shape_id, key) {
            Some(slot) => Ok(obj
                .slots
                .get(slot.0 as usize)
                .cloned()
                .unwrap_or(FastValue::Undefined)),
            None => Ok(FastValue::Undefined),
        }
    }

    /// Writes `value` to property `key` on `handle` if the shape defines a slot for it.
    pub fn set_property(
        &mut self,
        handle: ObjectHandle,
        key: PropertyKeyId,
        value: FastValue,
    ) -> Result<(), FastPathError> {
        let shape_id = self
            .objects
            .get(handle.0 as usize)
            .ok_or(FastPathError::InvalidObject(handle))?
            .shape_id;
        if let Some(slot) = self.lookup_slot(shape_id, key) {
            let obj = &mut self.objects[handle.0 as usize];
            let idx = slot.0 as usize;
            if idx < obj.slots.len() {
                obj.slots[idx] = value;
            }
        }
        Ok(())
    }

    /// Direct slot read used after shape-guard validation.
    fn get_slot_unchecked_bounds(&self, handle: ObjectHandle, slot: SlotIndex) -> FastValue {
        match self.objects.get(handle.0 as usize) {
            Some(obj) => obj
                .slots
                .get(slot.0 as usize)
                .cloned()
                .unwrap_or(FastValue::Undefined),
            None => FastValue::Undefined,
        }
    }

    fn function_by_index(&self, index: u32) -> Option<&RegisteredFunction> {
        self.functions.get(index as usize)
    }
}

// --- Shared exact ECMAScript-like arithmetic semantics ---

fn generic_add(lhs: &FastValue, rhs: &FastValue) -> FastValue {
    if matches!(lhs, FastValue::Str(_)) || matches!(rhs, FastValue::Str(_)) {
        let mut out = lhs.to_js_string();
        out.push_str(&rhs.to_js_string());
        return FastValue::Str(out);
    }
    FastValue::Float64(lhs.to_f64() + rhs.to_f64())
}

fn generic_sub(lhs: &FastValue, rhs: &FastValue) -> FastValue {
    FastValue::Float64(lhs.to_f64() - rhs.to_f64())
}

fn generic_mul(lhs: &FastValue, rhs: &FastValue) -> FastValue {
    FastValue::Float64(lhs.to_f64() * rhs.to_f64())
}

fn generic_lt(lhs: &FastValue, rhs: &FastValue) -> FastValue {
    if let FastValue::Str(a) = lhs {
        if let FastValue::Str(b) = rhs {
            return FastValue::Bool(a < b);
        }
    }
    FastValue::Bool(lhs.to_f64() < rhs.to_f64())
}

/// Executes `program` using the deterministic unquickened reference interpreter
/// (no quickening, no inline caches, pure IEEE-754 numeric semantics).
pub fn execute_reference(
    program: &QuickenedProgram,
    runtime: &mut FastRuntime,
    this_val: FastValue,
    initial_locals: &[FastValue],
    limits: &FastPathLimits,
) -> Result<FastValue, FastPathError> {
    let mut steps = 0u64;
    execute_reference_inner(
        program,
        runtime,
        this_val,
        initial_locals,
        limits,
        0,
        &mut steps,
    )
}

fn execute_reference_inner(
    program: &QuickenedProgram,
    runtime: &mut FastRuntime,
    this_val: FastValue,
    initial_locals: &[FastValue],
    limits: &FastPathLimits,
    depth: usize,
    steps: &mut u64,
) -> Result<FastValue, FastPathError> {
    if depth >= limits.max_call_depth {
        return Err(FastPathError::CallDepthExceeded {
            max_depth: limits.max_call_depth,
        });
    }
    program.validate(limits)?;
    let mut regs = vec![FastValue::Undefined; usize::from(program.registers)];
    let mut locals = vec![FastValue::Undefined; usize::from(program.locals)];
    for (slot, val) in locals.iter_mut().zip(initial_locals.iter()) {
        *slot = val.clone();
    }

    let mut pc = 0usize;
    while pc < program.ops.len() {
        *steps = steps.saturating_add(1);
        if *steps > limits.max_steps {
            return Err(FastPathError::StepLimitExceeded {
                max_steps: limits.max_steps,
            });
        }
        match program.ops[pc] {
            QuickenedOp::LoadConst { dst, const_idx } => {
                regs[usize::from(dst)] = program.constants[const_idx as usize].clone();
                pc += 1;
            }
            QuickenedOp::LoadLocal { dst, local } => {
                regs[usize::from(dst)] = locals[usize::from(local)].clone();
                pc += 1;
            }
            QuickenedOp::StoreLocal { local, src } => {
                locals[usize::from(local)] = regs[usize::from(src)].clone();
                pc += 1;
            }
            QuickenedOp::LoadThis { dst } => {
                regs[usize::from(dst)] = this_val.clone();
                pc += 1;
            }
            QuickenedOp::Add { dst, lhs, rhs } | QuickenedOp::AddInt32 { dst, lhs, rhs } => {
                regs[usize::from(dst)] =
                    generic_add(&regs[usize::from(lhs)], &regs[usize::from(rhs)]);
                pc += 1;
            }
            QuickenedOp::AddConst { dst, src, imm } => {
                regs[usize::from(dst)] =
                    generic_add(&regs[usize::from(src)], &FastValue::Int32(imm));
                pc += 1;
            }
            QuickenedOp::Sub { dst, lhs, rhs } | QuickenedOp::SubInt32 { dst, lhs, rhs } => {
                regs[usize::from(dst)] =
                    generic_sub(&regs[usize::from(lhs)], &regs[usize::from(rhs)]);
                pc += 1;
            }
            QuickenedOp::Mul { dst, lhs, rhs } | QuickenedOp::MulInt32 { dst, lhs, rhs } => {
                regs[usize::from(dst)] =
                    generic_mul(&regs[usize::from(lhs)], &regs[usize::from(rhs)]);
                pc += 1;
            }
            QuickenedOp::Lt { dst, lhs, rhs } | QuickenedOp::LtInt32 { dst, lhs, rhs } => {
                regs[usize::from(dst)] =
                    generic_lt(&regs[usize::from(lhs)], &regs[usize::from(rhs)]);
                pc += 1;
            }
            QuickenedOp::IncLocal { local, step } => {
                locals[usize::from(local)] =
                    generic_add(&locals[usize::from(local)], &FastValue::Int32(step));
                pc += 1;
            }
            QuickenedOp::GetProp {
                dst, object, key, ..
            }
            | QuickenedOp::GetPropSlot {
                dst, object, key, ..
            } => {
                let val = match regs[usize::from(object)] {
                    FastValue::Object(handle) => runtime.get_property(handle, key)?,
                    _ => FastValue::Undefined,
                };
                regs[usize::from(dst)] = val;
                pc += 1;
            }
            QuickenedOp::SetProp { object, key, value } => {
                if let FastValue::Object(handle) = regs[usize::from(object)] {
                    let v = regs[usize::from(value)].clone();
                    runtime.set_property(handle, key, v)?;
                }
                pc += 1;
            }
            QuickenedOp::Call {
                dst,
                callee,
                args_start,
                argc,
                ..
            }
            | QuickenedOp::CallMono {
                dst,
                callee,
                args_start,
                argc,
                ..
            } => {
                let callee_id = match regs[usize::from(callee)] {
                    FastValue::Closure(id) => id,
                    _ => return Err(FastPathError::NotCallable),
                };
                let target = runtime
                    .lookup_callee(callee_id)
                    .ok_or(FastPathError::NotCallable)?;
                let start = usize::from(args_start);
                let end = start + usize::from(argc);
                let args: Vec<FastValue> = regs[start..end].to_vec();
                let func = runtime
                    .function_by_index(target.function_index)
                    .cloned()
                    .ok_or(FastPathError::NotCallable)?;
                let result = match func.body {
                    FastCallable::Host(f) => f(&args),
                    FastCallable::Bytecode(sub) => execute_reference_inner(
                        &sub,
                        runtime,
                        FastValue::Undefined,
                        &args,
                        limits,
                        depth + 1,
                        steps,
                    )?,
                };
                regs[usize::from(dst)] = result;
                pc += 1;
            }
            QuickenedOp::Jump { target } => {
                pc = target as usize;
            }
            QuickenedOp::JumpIfTrue { cond, target } => {
                if regs[usize::from(cond)].to_boolean() {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            QuickenedOp::JumpIfFalse { cond, target } => {
                if !regs[usize::from(cond)].to_boolean() {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            QuickenedOp::JumpIfLocalLt {
                local,
                limit_reg,
                target,
            } => {
                let cmp = generic_lt(&locals[usize::from(local)], &regs[usize::from(limit_reg)]);
                if cmp.to_boolean() {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            QuickenedOp::LoadLocalAddConst { dst, local, imm } => {
                regs[usize::from(dst)] =
                    generic_add(&locals[usize::from(local)], &FastValue::Int32(imm));
                pc += 1;
            }
            QuickenedOp::IncLocalLtJump {
                local,
                step,
                limit_reg,
                target,
            } => {
                let next = generic_add(&locals[usize::from(local)], &FastValue::Int32(step));
                locals[usize::from(local)] = next;
                let cmp = generic_lt(&locals[usize::from(local)], &regs[usize::from(limit_reg)]);
                if cmp.to_boolean() {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            QuickenedOp::LoadLocalGetProp {
                dst, local, key, ..
            } => {
                let val = match locals[usize::from(local)] {
                    FastValue::Object(handle) => runtime.get_property(handle, key)?,
                    _ => FastValue::Undefined,
                };
                regs[usize::from(dst)] = val;
                pc += 1;
            }
            QuickenedOp::LoadThisGetProp { dst, key, .. } => {
                let val = match this_val {
                    FastValue::Object(handle) => runtime.get_property(handle, key)?,
                    _ => FastValue::Undefined,
                };
                regs[usize::from(dst)] = val;
                pc += 1;
            }
            QuickenedOp::Return { src } => {
                return Ok(regs[usize::from(src)].clone());
            }
        }
    }
    Ok(FastValue::Undefined)
}

/// Fast-path interpreter executing quickened bytecode, superinstructions,
/// [`PropertyIc`], and [`CallIc`].
#[derive(Clone, Debug)]
pub struct QuickenedVm {
    /// Property inline-cache table.
    pub property_ic: PropertyIc,
    /// Call inline-cache table.
    pub call_ic: CallIc,
    /// Execution and inline-cache counters.
    pub metrics: FastPathMetrics,
    /// Execution bounds.
    pub limits: FastPathLimits,
}

impl QuickenedVm {
    /// Creates a new fast-path VM with bounded IC tables.
    pub fn new(
        property_ic_sites: usize,
        call_ic_sites: usize,
        limits: FastPathLimits,
    ) -> Result<Self, FastPathError> {
        let property_ic = PropertyIc::new(property_ic_sites, &limits)?;
        let call_ic = CallIc::new(call_ic_sites, &limits)?;
        Ok(Self {
            property_ic,
            call_ic,
            metrics: FastPathMetrics::default(),
            limits,
        })
    }

    /// Invalidates all property IC entries for `shape_id` and bumps the shape epoch.
    pub fn invalidate_shape(&mut self, shape_id: ShapeId) {
        self.property_ic
            .invalidate_shape(shape_id, &mut self.metrics);
    }

    /// Executes `program` with adaptive in-place quickening and inline caching.
    pub fn execute(
        &mut self,
        program: &mut QuickenedProgram,
        runtime: &mut FastRuntime,
        this_val: FastValue,
        initial_locals: &[FastValue],
    ) -> Result<FastValue, FastPathError> {
        let mut steps = 0u64;
        self.execute_inner(program, runtime, this_val, initial_locals, 0, &mut steps)
    }

    fn execute_inner(
        &mut self,
        program: &mut QuickenedProgram,
        runtime: &mut FastRuntime,
        this_val: FastValue,
        initial_locals: &[FastValue],
        depth: usize,
        steps: &mut u64,
    ) -> Result<FastValue, FastPathError> {
        if depth >= self.limits.max_call_depth {
            return Err(FastPathError::CallDepthExceeded {
                max_depth: self.limits.max_call_depth,
            });
        }
        program.validate(&self.limits)?;
        if (program.property_ic_sites as usize) > self.property_ic.site_count() {
            return Err(FastPathError::IcLimitExceeded {
                requested: program.property_ic_sites as usize,
                max: self.property_ic.site_count(),
            });
        }
        if (program.call_ic_sites as usize) > self.call_ic.site_count() {
            return Err(FastPathError::IcLimitExceeded {
                requested: program.call_ic_sites as usize,
                max: self.call_ic.site_count(),
            });
        }

        let mut regs = vec![FastValue::Undefined; usize::from(program.registers)];
        let mut locals = vec![FastValue::Undefined; usize::from(program.locals)];
        for (slot, val) in locals.iter_mut().zip(initial_locals.iter()) {
            *slot = val.clone();
        }

        let mut pc = 0usize;
        while pc < program.ops.len() {
            *steps = steps.saturating_add(1);
            if *steps > self.limits.max_steps {
                return Err(FastPathError::StepLimitExceeded {
                    max_steps: self.limits.max_steps,
                });
            }
            self.metrics.ops_executed = self.metrics.ops_executed.saturating_add(1);

            match program.ops[pc] {
                QuickenedOp::LoadConst { dst, const_idx } => {
                    regs[usize::from(dst)] = program.constants[const_idx as usize].clone();
                    pc += 1;
                }
                QuickenedOp::LoadLocal { dst, local } => {
                    regs[usize::from(dst)] = locals[usize::from(local)].clone();
                    pc += 1;
                }
                QuickenedOp::StoreLocal { local, src } => {
                    locals[usize::from(local)] = regs[usize::from(src)].clone();
                    pc += 1;
                }
                QuickenedOp::LoadThis { dst } => {
                    regs[usize::from(dst)] = this_val.clone();
                    pc += 1;
                }
                QuickenedOp::Add { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => match a.checked_add(*b) {
                            Some(sum) => {
                                program.ops[pc] = QuickenedOp::AddInt32 { dst, lhs, rhs };
                                self.metrics.quickenings =
                                    self.metrics.quickenings.saturating_add(1);
                                FastValue::Int32(sum)
                            }
                            None => {
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                FastValue::Float64(f64::from(*a) + f64::from(*b))
                            }
                        },
                        (a, b) => generic_add(a, b),
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::AddInt32 { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => match a.checked_add(*b) {
                            Some(sum) => {
                                self.metrics.quickened_hits =
                                    self.metrics.quickened_hits.saturating_add(1);
                                FastValue::Int32(sum)
                            }
                            None => {
                                program.ops[pc] = QuickenedOp::Add { dst, lhs, rhs };
                                self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                FastValue::Float64(f64::from(*a) + f64::from(*b))
                            }
                        },
                        (a, b) => {
                            program.ops[pc] = QuickenedOp::Add { dst, lhs, rhs };
                            self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                            generic_add(a, b)
                        }
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::AddConst { dst, src, imm } => {
                    let result = match &regs[usize::from(src)] {
                        FastValue::Int32(a) => match a.checked_add(imm) {
                            Some(sum) => FastValue::Int32(sum),
                            None => {
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                FastValue::Float64(f64::from(*a) + f64::from(imm))
                            }
                        },
                        other => generic_add(other, &FastValue::Int32(imm)),
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::Sub { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => match a.checked_sub(*b) {
                            Some(diff) => {
                                program.ops[pc] = QuickenedOp::SubInt32 { dst, lhs, rhs };
                                self.metrics.quickenings =
                                    self.metrics.quickenings.saturating_add(1);
                                FastValue::Int32(diff)
                            }
                            None => {
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                FastValue::Float64(f64::from(*a) - f64::from(*b))
                            }
                        },
                        (a, b) => generic_sub(a, b),
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::SubInt32 { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => match a.checked_sub(*b) {
                            Some(diff) => {
                                self.metrics.quickened_hits =
                                    self.metrics.quickened_hits.saturating_add(1);
                                FastValue::Int32(diff)
                            }
                            None => {
                                program.ops[pc] = QuickenedOp::Sub { dst, lhs, rhs };
                                self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                FastValue::Float64(f64::from(*a) - f64::from(*b))
                            }
                        },
                        (a, b) => {
                            program.ops[pc] = QuickenedOp::Sub { dst, lhs, rhs };
                            self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                            generic_sub(a, b)
                        }
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::Mul { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => {
                            if (*a == 0 && *b < 0) || (*b == 0 && *a < 0) {
                                // Preserve IEEE-754 `-0.0`.
                                FastValue::Float64(-0.0)
                            } else {
                                match a.checked_mul(*b) {
                                    Some(prod) => {
                                        program.ops[pc] = QuickenedOp::MulInt32 { dst, lhs, rhs };
                                        self.metrics.quickenings =
                                            self.metrics.quickenings.saturating_add(1);
                                        FastValue::Int32(prod)
                                    }
                                    None => {
                                        self.metrics.overflow_fallbacks =
                                            self.metrics.overflow_fallbacks.saturating_add(1);
                                        FastValue::Float64(f64::from(*a) * f64::from(*b))
                                    }
                                }
                            }
                        }
                        (a, b) => generic_mul(a, b),
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::MulInt32 { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => {
                            if (*a == 0 && *b < 0) || (*b == 0 && *a < 0) {
                                program.ops[pc] = QuickenedOp::Mul { dst, lhs, rhs };
                                self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                                FastValue::Float64(-0.0)
                            } else {
                                match a.checked_mul(*b) {
                                    Some(prod) => {
                                        self.metrics.quickened_hits =
                                            self.metrics.quickened_hits.saturating_add(1);
                                        FastValue::Int32(prod)
                                    }
                                    None => {
                                        program.ops[pc] = QuickenedOp::Mul { dst, lhs, rhs };
                                        self.metrics.dequickens =
                                            self.metrics.dequickens.saturating_add(1);
                                        self.metrics.overflow_fallbacks =
                                            self.metrics.overflow_fallbacks.saturating_add(1);
                                        FastValue::Float64(f64::from(*a) * f64::from(*b))
                                    }
                                }
                            }
                        }
                        (a, b) => {
                            program.ops[pc] = QuickenedOp::Mul { dst, lhs, rhs };
                            self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                            generic_mul(a, b)
                        }
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::Lt { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => {
                            program.ops[pc] = QuickenedOp::LtInt32 { dst, lhs, rhs };
                            self.metrics.quickenings = self.metrics.quickenings.saturating_add(1);
                            FastValue::Bool(*a < *b)
                        }
                        (a, b) => generic_lt(a, b),
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::LtInt32 { dst, lhs, rhs } => {
                    let result = match (&regs[usize::from(lhs)], &regs[usize::from(rhs)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => {
                            self.metrics.quickened_hits =
                                self.metrics.quickened_hits.saturating_add(1);
                            FastValue::Bool(*a < *b)
                        }
                        (a, b) => {
                            program.ops[pc] = QuickenedOp::Lt { dst, lhs, rhs };
                            self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                            generic_lt(a, b)
                        }
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::IncLocal { local, step } => {
                    let next = match &locals[usize::from(local)] {
                        FastValue::Int32(a) => match a.checked_add(step) {
                            Some(sum) => FastValue::Int32(sum),
                            None => {
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                FastValue::Float64(f64::from(*a) + f64::from(step))
                            }
                        },
                        other => generic_add(other, &FastValue::Int32(step)),
                    };
                    locals[usize::from(local)] = next;
                    pc += 1;
                }
                QuickenedOp::GetProp {
                    dst,
                    object,
                    key,
                    ic_site,
                } => {
                    let val = self.get_prop_ic(
                        &regs[usize::from(object)],
                        key,
                        ic_site,
                        runtime,
                        Some((&mut program.ops[pc], dst, object)),
                    )?;
                    regs[usize::from(dst)] = val;
                    pc += 1;
                }
                QuickenedOp::GetPropSlot {
                    dst,
                    object,
                    key,
                    shape_id,
                    slot,
                    ic_site,
                    epoch,
                } => {
                    let mut fast_hit = None;
                    if epoch == self.property_ic.epoch() {
                        if let FastValue::Object(handle) = regs[usize::from(object)] {
                            if let Some(obj) = runtime.object(handle) {
                                if obj.shape_id == shape_id {
                                    self.metrics.quickened_hits =
                                        self.metrics.quickened_hits.saturating_add(1);
                                    self.metrics.property_ic_hits =
                                        self.metrics.property_ic_hits.saturating_add(1);
                                    fast_hit =
                                        Some(runtime.get_slot_unchecked_bounds(handle, slot));
                                }
                            }
                        }
                    }
                    let val = match fast_hit {
                        Some(v) => v,
                        None => {
                            // Guard failed (shape changed or epoch invalidated): de-quicken!
                            program.ops[pc] = QuickenedOp::GetProp {
                                dst,
                                object,
                                key,
                                ic_site,
                            };
                            self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                            self.get_prop_ic(
                                &regs[usize::from(object)],
                                key,
                                ic_site,
                                runtime,
                                None,
                            )?
                        }
                    };
                    regs[usize::from(dst)] = val;
                    pc += 1;
                }
                QuickenedOp::SetProp { object, key, value } => {
                    if let FastValue::Object(handle) = regs[usize::from(object)] {
                        let v = regs[usize::from(value)].clone();
                        runtime.set_property(handle, key, v)?;
                    }
                    pc += 1;
                }
                QuickenedOp::Call {
                    dst,
                    callee,
                    args_start,
                    argc,
                    ic_site,
                } => {
                    let callee_id = match regs[usize::from(callee)] {
                        FastValue::Closure(id) => id,
                        _ => return Err(FastPathError::NotCallable),
                    };
                    let target = match self.call_ic.lookup(ic_site, callee_id, &mut self.metrics) {
                        Some(t) => {
                            // If site is monomorphic, specialize op to CallMono!
                            let is_mono = self
                                .call_ic
                                .state(ic_site)
                                .map(IcState::is_monomorphic)
                                .unwrap_or(false);
                            if is_mono {
                                program.ops[pc] = QuickenedOp::CallMono {
                                    dst,
                                    callee,
                                    callee_id,
                                    target: t,
                                    args_start,
                                    argc,
                                    ic_site,
                                };
                                self.metrics.quickenings =
                                    self.metrics.quickenings.saturating_add(1);
                            }
                            t
                        }
                        None => {
                            let resolved = runtime
                                .lookup_callee(callee_id)
                                .ok_or(FastPathError::NotCallable)?;
                            self.call_ic
                                .update(ic_site, callee_id, resolved, &mut self.metrics)?;
                            resolved
                        }
                    };
                    let result =
                        self.invoke_target(target, &regs, args_start, argc, runtime, depth, steps)?;
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::CallMono {
                    dst,
                    callee,
                    callee_id,
                    target,
                    args_start,
                    argc,
                    ic_site,
                } => {
                    let observed_id = match regs[usize::from(callee)] {
                        FastValue::Closure(id) => id,
                        _ => return Err(FastPathError::NotCallable),
                    };
                    let resolved = if observed_id == callee_id {
                        self.metrics.quickened_hits = self.metrics.quickened_hits.saturating_add(1);
                        self.metrics.call_ic_hits = self.metrics.call_ic_hits.saturating_add(1);
                        target
                    } else {
                        // Monomorphic callee guard failed: de-quicken and update CallIc.
                        program.ops[pc] = QuickenedOp::Call {
                            dst,
                            callee,
                            args_start,
                            argc,
                            ic_site,
                        };
                        self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                        match self.call_ic.lookup(ic_site, observed_id, &mut self.metrics) {
                            Some(t) => t,
                            None => {
                                let t = runtime
                                    .lookup_callee(observed_id)
                                    .ok_or(FastPathError::NotCallable)?;
                                self.call_ic
                                    .update(ic_site, observed_id, t, &mut self.metrics)?;
                                t
                            }
                        }
                    };
                    let result = self
                        .invoke_target(resolved, &regs, args_start, argc, runtime, depth, steps)?;
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::Jump { target } => {
                    pc = target as usize;
                }
                QuickenedOp::JumpIfTrue { cond, target } => {
                    if regs[usize::from(cond)].to_boolean() {
                        pc = target as usize;
                    } else {
                        pc += 1;
                    }
                }
                QuickenedOp::JumpIfFalse { cond, target } => {
                    if !regs[usize::from(cond)].to_boolean() {
                        pc = target as usize;
                    } else {
                        pc += 1;
                    }
                }
                QuickenedOp::JumpIfLocalLt {
                    local,
                    limit_reg,
                    target,
                } => {
                    let taken = match (&locals[usize::from(local)], &regs[usize::from(limit_reg)]) {
                        (FastValue::Int32(a), FastValue::Int32(b)) => *a < *b,
                        (a, b) => generic_lt(a, b).to_boolean(),
                    };
                    if taken {
                        pc = target as usize;
                    } else {
                        pc += 1;
                    }
                }
                QuickenedOp::LoadLocalAddConst { dst, local, imm } => {
                    self.metrics.superinstruction_hits =
                        self.metrics.superinstruction_hits.saturating_add(1);
                    let result = match &locals[usize::from(local)] {
                        FastValue::Int32(a) => match a.checked_add(imm) {
                            Some(sum) => FastValue::Int32(sum),
                            None => {
                                self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                FastValue::Float64(f64::from(*a) + f64::from(imm))
                            }
                        },
                        other => {
                            self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                            generic_add(other, &FastValue::Int32(imm))
                        }
                    };
                    regs[usize::from(dst)] = result;
                    pc += 1;
                }
                QuickenedOp::IncLocalLtJump {
                    local,
                    step,
                    limit_reg,
                    target,
                } => {
                    self.metrics.superinstruction_hits =
                        self.metrics.superinstruction_hits.saturating_add(1);
                    let taken = match (&locals[usize::from(local)], &regs[usize::from(limit_reg)]) {
                        (FastValue::Int32(a), FastValue::Int32(limit)) => match a.checked_add(step)
                        {
                            Some(next) => {
                                locals[usize::from(local)] = FastValue::Int32(next);
                                next < *limit
                            }
                            None => {
                                self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                                self.metrics.overflow_fallbacks =
                                    self.metrics.overflow_fallbacks.saturating_add(1);
                                let next_f = f64::from(*a) + f64::from(step);
                                locals[usize::from(local)] = FastValue::Float64(next_f);
                                next_f < f64::from(*limit)
                            }
                        },
                        _ => {
                            self.metrics.dequickens = self.metrics.dequickens.saturating_add(1);
                            let next =
                                generic_add(&locals[usize::from(local)], &FastValue::Int32(step));
                            locals[usize::from(local)] = next;
                            generic_lt(&locals[usize::from(local)], &regs[usize::from(limit_reg)])
                                .to_boolean()
                        }
                    };
                    if taken {
                        pc = target as usize;
                    } else {
                        pc += 1;
                    }
                }
                QuickenedOp::LoadLocalGetProp {
                    dst,
                    local,
                    key,
                    ic_site,
                } => {
                    self.metrics.superinstruction_hits =
                        self.metrics.superinstruction_hits.saturating_add(1);
                    let val =
                        self.get_prop_ic(&locals[usize::from(local)], key, ic_site, runtime, None)?;
                    regs[usize::from(dst)] = val;
                    pc += 1;
                }
                QuickenedOp::LoadThisGetProp { dst, key, ic_site } => {
                    self.metrics.superinstruction_hits =
                        self.metrics.superinstruction_hits.saturating_add(1);
                    let val = self.get_prop_ic(&this_val, key, ic_site, runtime, None)?;
                    regs[usize::from(dst)] = val;
                    pc += 1;
                }
                QuickenedOp::Return { src } => {
                    return Ok(regs[usize::from(src)].clone());
                }
            }
        }
        Ok(FastValue::Undefined)
    }

    fn get_prop_ic(
        &mut self,
        receiver: &FastValue,
        key: PropertyKeyId,
        ic_site: u32,
        runtime: &FastRuntime,
        quicken_slot: Option<(&mut QuickenedOp, u16, u16)>,
    ) -> Result<FastValue, FastPathError> {
        let handle = match *receiver {
            FastValue::Object(h) => h,
            _ => return Ok(FastValue::Undefined),
        };
        let obj = runtime
            .object(handle)
            .ok_or(FastPathError::InvalidObject(handle))?;
        let shape_id = obj.shape_id;

        if let Some(slot) = self
            .property_ic
            .lookup(ic_site, shape_id, key, &mut self.metrics)
        {
            if let Some((op_slot, dst, object)) = quicken_slot {
                let is_mono = self
                    .property_ic
                    .state(ic_site)
                    .map(IcState::is_monomorphic)
                    .unwrap_or(false);
                if is_mono {
                    *op_slot = QuickenedOp::GetPropSlot {
                        dst,
                        object,
                        key,
                        shape_id,
                        slot,
                        ic_site,
                        epoch: self.property_ic.epoch(),
                    };
                    self.metrics.quickenings = self.metrics.quickenings.saturating_add(1);
                }
            }
            return Ok(runtime.get_slot_unchecked_bounds(handle, slot));
        }

        match runtime.lookup_slot(shape_id, key) {
            Some(slot) => {
                self.property_ic
                    .update(ic_site, shape_id, key, slot, &mut self.metrics)?;
                Ok(runtime.get_slot_unchecked_bounds(handle, slot))
            }
            None => Ok(FastValue::Undefined),
        }
    }

    #[allow(clippy::too_many_arguments, reason = "call dispatch state")]
    fn invoke_target(
        &mut self,
        target: TargetEntry,
        regs: &[FastValue],
        args_start: u16,
        argc: u16,
        runtime: &mut FastRuntime,
        depth: usize,
        steps: &mut u64,
    ) -> Result<FastValue, FastPathError> {
        let start = usize::from(args_start);
        let end = start + usize::from(argc);
        let args: Vec<FastValue> = regs[start..end].to_vec();
        let func = runtime
            .function_by_index(target.function_index)
            .cloned()
            .ok_or(FastPathError::NotCallable)?;
        match func.body {
            FastCallable::Host(f) => Ok(f(&args)),
            FastCallable::Bytecode(mut sub) => self.execute_inner(
                &mut sub,
                runtime,
                FastValue::Undefined,
                &args,
                depth + 1,
                steps,
            ),
        }
    }
}

/// Result of a differential equivalence run comparing the unquickened reference
/// interpreter against the superinstruction-optimized quickened + IC VM.
#[derive(Clone, Debug)]
pub struct DifferentialOutcome {
    /// Value returned by the unquickened reference interpreter.
    pub reference_value: FastValue,
    /// Value returned by the quickened + IC fast path.
    pub quickened_value: FastValue,
    /// Number of superinstructions fused by [`SuperinstructionPass`].
    pub fused_superinstructions: usize,
    /// Metrics recorded by [`QuickenedVm`].
    pub metrics: FastPathMetrics,
}

/// Runs `program` through both [`execute_reference`] and [`QuickenedVm`]
/// (after [`SuperinstructionPass::optimize`]) on cloned runtimes and verifies
/// bit-exact observable result equivalence across `iterations` invocations.
pub fn run_differential_equivalence(
    program: &QuickenedProgram,
    runtime: &FastRuntime,
    this_val: FastValue,
    initial_locals: &[FastValue],
    iterations: usize,
    limits: &FastPathLimits,
) -> Result<DifferentialOutcome, FastPathError> {
    let report = SuperinstructionPass::new().optimize(program, limits)?;
    let mut optimized = report.program;
    let mut vm = QuickenedVm::new(
        program.property_ic_sites as usize,
        program.call_ic_sites as usize,
        *limits,
    )?;
    vm.metrics.fused_superinstructions = report.fused_count as u64;

    let mut last_ref = FastValue::Undefined;
    let mut last_fast = FastValue::Undefined;

    let runs = iterations.max(1);
    for _ in 0..runs {
        let mut ref_runtime = runtime.clone();
        let mut fast_runtime = runtime.clone();
        last_ref = execute_reference(
            program,
            &mut ref_runtime,
            this_val.clone(),
            initial_locals,
            limits,
        )?;
        last_fast = vm.execute(
            &mut optimized,
            &mut fast_runtime,
            this_val.clone(),
            initial_locals,
        )?;
        if !last_ref.bit_eq(&last_fast) {
            return Err(FastPathError::DifferentialMismatch);
        }
    }

    Ok(DifferentialOutcome {
        reference_value: last_ref,
        quickened_value: last_fast,
        fused_superinstructions: report.fused_count,
        metrics: vm.metrics,
    })
}
