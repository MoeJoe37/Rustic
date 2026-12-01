//! Type equivalence and subtyping shared by validation and execution.
//!
//! Types are compared iso-recursively: two defined types are equivalent when
//! they sit at the same position of equivalent recursion groups. Within a
//! module, each type gets the index of the first type equivalent to it
//! (`canon`). Instantiated modules also intern their recursion groups into a
//! process-wide canonical registry (`CanonicalTypeId`) so cross-instance casts,
//! function references, and concrete typed global/table imports share exact
//! iso-recursive identity.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Mutex, OnceLock};

use crate::{CompositeType, Declaration, FunctionType, StorageType, SubType, ValueType};

pub(crate) const FUNC: i64 = -16;
pub(crate) const EXTERN: i64 = -17;
pub(crate) const ANY: i64 = -18;
pub(crate) const EQ: i64 = -19;
pub(crate) const I31: i64 = -20;
pub(crate) const STRUCT: i64 = -21;
pub(crate) const ARRAY: i64 = -22;
pub(crate) const EXN: i64 = -23;
pub(crate) const NONE: i64 = -15;
pub(crate) const NOEXTERN: i64 = -14;
pub(crate) const NOFUNC: i64 = -13;
pub(crate) const NOEXN: i64 = -12;

/// Whether an abstract heap type code is known.
pub(crate) const fn is_abstract(heap: i64) -> bool {
    matches!(heap, -23..=-12)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Function,
    Struct,
    Array,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Top {
    Func,
    Extern,
    Any,
    Exn,
}

/// A process-wide iso-recursive canonical type identity shared across
/// instances for cross-instance casts and concrete typed imports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalTypeId(NonZeroU32);

impl CanonicalTypeId {
    /// Raw non-zero identifier value.
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    /// Whether this canonical type is equal to `expected` or declares it as a
    /// transitive supertype.
    pub fn is_subtype_of(self, expected: Self) -> bool {
        canonical_matches(self, expected)
    }
}

#[derive(Clone, Copy)]
struct CanonicalInfo {
    kind: Kind,
    supertype: Option<CanonicalTypeId>,
}

#[derive(Default)]
struct CanonicalRegistry {
    groups: HashMap<Vec<i64>, u32>,
    infos: Vec<CanonicalInfo>,
}

static REGISTRY: OnceLock<Mutex<CanonicalRegistry>> = OnceLock::new();

fn registry() -> &'static Mutex<CanonicalRegistry> {
    REGISTRY.get_or_init(|| Mutex::new(CanonicalRegistry::default()))
}

/// Return the composite kind of a globally canonicalized type.
pub(crate) fn canonical_kind(id: CanonicalTypeId) -> Option<Kind> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.infos
        .get((id.0.get() - 1) as usize)
        .map(|info| info.kind)
}

/// Whether globally canonicalized type `actual` is `expected` or declares it as
/// a transitive supertype.
pub(crate) fn canonical_matches(actual: CanonicalTypeId, expected: CanonicalTypeId) -> bool {
    if actual == expected {
        return true;
    }
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let limit = reg.infos.len();
    let mut current = Some(actual);
    for _ in 0..=limit {
        let Some(id) = current else {
            return false;
        };
        if id == expected {
            return true;
        }
        current = reg
            .infos
            .get((id.0.get() - 1) as usize)
            .and_then(|info| info.supertype);
    }
    false
}

/// Canonical type identities, declared supertypes and kinds by type index.
#[derive(Clone, Debug, Default)]
pub(crate) struct TypeTable {
    canon: Vec<u32>,
    global_canon: Vec<CanonicalTypeId>,
    supers: Vec<Option<u32>>,
    kinds: Vec<Kind>,
}

/// A failure while building the table at a type index: the work budget ran
/// out or an allocation failed.
pub(crate) struct TableError {
    pub(crate) index: usize,
}

impl TypeTable {
    /// Build a module-local table (for validation, without mutating global state).
    pub(crate) fn new(
        types: &[Declaration<FunctionType>],
        subtypes: &[SubType],
        spend: impl FnMut(usize, usize) -> bool,
    ) -> Result<Self, TableError> {
        Self::build(types, subtypes, false, spend)
    }

    /// Build a table and intern every recursion group into the process-wide
    /// canonical registry for cross-instance identity checks.
    pub(crate) fn new_canonical(
        types: &[Declaration<FunctionType>],
        subtypes: &[SubType],
        spend: impl FnMut(usize, usize) -> bool,
    ) -> Result<Self, TableError> {
        Self::build(types, subtypes, true, spend)
    }

    fn build(
        types: &[Declaration<FunctionType>],
        subtypes: &[SubType],
        intern_global: bool,
        mut spend: impl FnMut(usize, usize) -> bool,
    ) -> Result<Self, TableError> {
        let mut table = Self::default();
        let count = subtypes.len().min(types.len());
        let alloc = |index| TableError { index };
        table.canon.try_reserve_exact(count).map_err(|_| alloc(0))?;
        if intern_global {
            table
                .global_canon
                .try_reserve_exact(count)
                .map_err(|_| alloc(0))?;
        }
        table
            .supers
            .try_reserve_exact(count)
            .map_err(|_| alloc(0))?;
        table.kinds.try_reserve_exact(count).map_err(|_| alloc(0))?;
        let mut groups: HashMap<Vec<i64>, u32> = HashMap::new();
        let mut start = 0;
        while start < count {
            let len = (subtypes[start].group_len as usize).clamp(1, count - start);
            let mut key = Vec::new();
            let mut global_key = Vec::new();
            for index in start..start + len {
                let subtype = &subtypes[index];
                let signature = &types[index].value;
                let size = signature.params.len() + signature.results.len() + fields(subtype);
                if !spend(index, 1 + size) {
                    return Err(TableError { index });
                }
                encode_subtype_key(
                    &mut key,
                    subtype,
                    signature,
                    start,
                    len,
                    |heap| i64::from(table.canon.get(heap).copied().unwrap_or(u32::MAX)),
                    index,
                )?;
                if intern_global {
                    encode_subtype_key(
                        &mut global_key,
                        subtype,
                        signature,
                        start,
                        len,
                        |heap| {
                            table
                                .global_canon
                                .get(heap)
                                .map_or(i64::from(u32::MAX), |id| i64::from(id.get()))
                        },
                        index,
                    )?;
                }
            }
            groups.try_reserve(1).map_err(|_| alloc(start))?;
            let first = *groups.entry(key).or_insert(start as u32);
            let global_first = if intern_global {
                let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(&existing) = reg.groups.get(&global_key) {
                    Some(existing)
                } else {
                    let base = u32::try_from(reg.infos.len() + 1).map_err(|_| alloc(start))?;
                    let end = base.checked_add(len as u32).ok_or_else(|| alloc(start))?;
                    let _ = end;
                    reg.infos.try_reserve(len).map_err(|_| alloc(start))?;
                    reg.groups.try_reserve(1).map_err(|_| alloc(start))?;
                    for (offset, subtype) in subtypes[start..start + len].iter().enumerate() {
                        let kind = subtype_kind(subtype);
                        let supertype = subtype.supertype.and_then(|sup| {
                            let sup = sup as usize;
                            if (start..start + len).contains(&sup) {
                                NonZeroU32::new(base + (sup - start) as u32).map(CanonicalTypeId)
                            } else {
                                table.global_canon.get(sup).copied()
                            }
                        });
                        let _ = offset;
                        reg.infos.push(CanonicalInfo { kind, supertype });
                    }
                    reg.groups.insert(global_key, base);
                    Some(base)
                }
            } else {
                None
            };
            for (offset, subtype) in subtypes[start..start + len].iter().enumerate() {
                table.canon.push(first + offset as u32);
                if let Some(base) = global_first {
                    let id = NonZeroU32::new(base + offset as u32).ok_or_else(|| alloc(start))?;
                    table.global_canon.push(CanonicalTypeId(id));
                }
                table.supers.push(subtype.supertype);
                table.kinds.push(subtype_kind(subtype));
            }
            start += len;
        }
        Ok(table)
    }

    pub(crate) fn len(&self) -> usize {
        self.kinds.len()
    }

    pub(crate) fn kind(&self, index: u32) -> Option<Kind> {
        self.kinds.get(index as usize).copied()
    }

    /// The process-wide canonical identity for a concrete type index.
    pub(crate) fn canonical_id(&self, index: u32) -> Option<CanonicalTypeId> {
        self.global_canon.get(index as usize).copied()
    }

    /// Whether a value of type `(actual_ty, actual_canon)` matches `expected_ty`
    /// in this module's type table, supporting cross-instance canonical types.
    pub(crate) fn matches_external(
        &self,
        actual_ty: ValueType,
        actual_canon: Option<CanonicalTypeId>,
        expected_ty: ValueType,
        exact: bool,
    ) -> bool {
        match (actual_ty, expected_ty) {
            (
                ValueType::Ref {
                    nullable: a_null,
                    heap_type: a_heap,
                },
                ValueType::Ref {
                    nullable: b_null,
                    heap_type: b_heap,
                },
            ) => {
                if exact && a_null != b_null {
                    return false;
                }
                if !exact && a_null && !b_null {
                    return false;
                }
                let expected_canon = (b_heap >= 0)
                    .then(|| self.canonical_id(b_heap as u32))
                    .flatten();
                if exact {
                    if a_heap >= 0 || b_heap >= 0 {
                        a_heap >= 0
                            && b_heap >= 0
                            && actual_canon.is_some()
                            && actual_canon == expected_canon
                    } else {
                        a_heap == b_heap
                    }
                } else {
                    self.heap_matches_external(a_heap, actual_canon, b_heap, expected_canon)
                }
            }
            (a, b) => a == b,
        }
    }

    fn heap_matches_external(
        &self,
        actual: i64,
        actual_canon: Option<CanonicalTypeId>,
        expected: i64,
        expected_canon: Option<CanonicalTypeId>,
    ) -> bool {
        if actual < 0 && expected < 0 {
            return self.heap_matches(actual, expected);
        }
        let actual_top = if actual >= 0 {
            match actual_canon.and_then(canonical_kind) {
                Some(Kind::Function) => Some(Top::Func),
                Some(Kind::Struct | Kind::Array) => Some(Top::Any),
                None => None,
            }
        } else {
            self.top(actual)
        };
        let expected_top = self.top(expected);
        let (Some(a), Some(b)) = (actual_top, expected_top) else {
            return false;
        };
        if a != b {
            return false;
        }
        match expected {
            FUNC | EXTERN | ANY | EXN => true,
            _ if matches!(actual, NOFUNC | NOEXTERN | NONE | NOEXN) => true,
            EQ => {
                matches!(actual, I31 | STRUCT | ARRAY)
                    || (actual >= 0
                        && matches!(
                            actual_canon.and_then(canonical_kind),
                            Some(Kind::Struct | Kind::Array)
                        ))
            }
            STRUCT => actual >= 0 && actual_canon.and_then(canonical_kind) == Some(Kind::Struct),
            ARRAY => actual >= 0 && actual_canon.and_then(canonical_kind) == Some(Kind::Array),
            0.. => {
                actual >= 0
                    && match (actual_canon, expected_canon) {
                        (Some(a), Some(b)) => canonical_matches(a, b),
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    /// The top heap type of `heap`'s hierarchy.
    pub(crate) fn top_heap(&self, heap: i64) -> Option<i64> {
        Some(match self.top(heap)? {
            Top::Func => FUNC,
            Top::Extern => EXTERN,
            Top::Any => ANY,
            Top::Exn => EXN,
        })
    }

    fn top(&self, heap: i64) -> Option<Top> {
        Some(match heap {
            FUNC | NOFUNC => Top::Func,
            EXTERN | NOEXTERN => Top::Extern,
            EXN | NOEXN => Top::Exn,
            ANY | EQ | I31 | STRUCT | ARRAY | NONE => Top::Any,
            0.. => match self.kind(u32::try_from(heap).ok()?)? {
                Kind::Function => Top::Func,
                Kind::Struct | Kind::Array => Top::Any,
            },
            _ => return None,
        })
    }

    /// Whether concrete type `actual` is `expected` or declares it as a
    /// (transitive) supertype, up to equivalence.
    pub(crate) fn concrete_matches(&self, actual: u32, expected: u32) -> bool {
        let Some(&target) = self.canon.get(expected as usize) else {
            return false;
        };
        let mut current = Some(actual);
        // Supertypes have smaller indices, so the chain is at most `len` long.
        for _ in 0..=self.len() {
            let Some(index) = current else {
                return false;
            };
            if self.canon.get(index as usize) == Some(&target) {
                return true;
            }
            current = self.supers.get(index as usize).copied().flatten();
        }
        false
    }

    pub(crate) fn heap_matches(&self, actual: i64, expected: i64) -> bool {
        if actual == expected {
            return true;
        }
        let (Some(a), Some(b)) = (self.top(actual), self.top(expected)) else {
            return false;
        };
        if a != b {
            return false;
        }
        let concrete = |heap: i64| heap >= 0;
        match expected {
            FUNC | EXTERN | ANY | EXN => true,
            _ if matches!(actual, NOFUNC | NOEXTERN | NONE | NOEXN) => true,
            EQ => matches!(actual, I31 | STRUCT | ARRAY) || concrete(actual),
            STRUCT => concrete(actual) && self.kind(actual as u32) == Some(Kind::Struct),
            ARRAY => concrete(actual) && self.kind(actual as u32) == Some(Kind::Array),
            _ if concrete(actual) && concrete(expected) => {
                self.concrete_matches(actual as u32, expected as u32)
            }
            _ => false,
        }
    }

    pub(crate) fn matches(&self, actual: ValueType, expected: ValueType) -> bool {
        match (actual, expected) {
            (
                ValueType::Ref {
                    heap_type: a,
                    nullable: actual_null,
                },
                ValueType::Ref {
                    heap_type: b,
                    nullable: expected_null,
                },
            ) => (!actual_null || expected_null) && self.heap_matches(a, b),
            (actual, expected) => actual == expected,
        }
    }
}

fn subtype_kind(subtype: &SubType) -> Kind {
    match subtype.composite {
        CompositeType::Function => Kind::Function,
        CompositeType::Struct(_) => Kind::Struct,
        CompositeType::Array(_) => Kind::Array,
    }
}

fn encode_subtype_key(
    key: &mut Vec<i64>,
    subtype: &SubType,
    signature: &FunctionType,
    start: usize,
    len: usize,
    resolve_outer: impl Fn(usize) -> i64,
    index: usize,
) -> Result<(), TableError> {
    let size = signature.params.len() + signature.results.len() + fields(subtype);
    key.try_reserve(8 + 2 * size)
        .map_err(|_| TableError { index })?;
    let reference = |heap: u32| -> i64 {
        let heap = heap as usize;
        if (start..start + len).contains(&heap) {
            // Group-relative references are encoded above any canonical index.
            i64::from(u32::MAX) + (heap - start) as i64
        } else {
            resolve_outer(heap)
        }
    };
    let value = |key: &mut Vec<i64>, ty: ValueType| match ty {
        ValueType::I32 => key.push(-1),
        ValueType::I64 => key.push(-2),
        ValueType::F32 => key.push(-3),
        ValueType::F64 => key.push(-4),
        ValueType::V128 => key.push(-5),
        ValueType::Ref {
            nullable,
            heap_type,
        } => {
            key.push(if nullable { -6 } else { -7 });
            key.push(if heap_type >= 0 {
                reference(heap_type as u32)
            } else {
                heap_type
            });
        }
    };
    let field = |key: &mut Vec<i64>, field: crate::FieldType| {
        key.push(i64::from(field.mutable));
        match field.storage {
            StorageType::I8 => key.push(-8),
            StorageType::I16 => key.push(-9),
            StorageType::Value(ty) => value(key, ty),
        }
    };
    key.push(i64::from(subtype.is_final));
    key.push(subtype.supertype.map_or(-1, reference));
    match &subtype.composite {
        CompositeType::Function => {
            key.push(-10);
            key.push(signature.params.len() as i64);
            for &ty in &signature.params {
                value(key, ty);
            }
            key.push(signature.results.len() as i64);
            for &ty in &signature.results {
                value(key, ty);
            }
        }
        CompositeType::Struct(fields) => {
            key.push(-11);
            key.push(fields.len() as i64);
            for &item in fields {
                field(key, item);
            }
        }
        CompositeType::Array(item) => {
            key.push(-12);
            field(key, *item);
        }
    }
    Ok(())
}

fn fields(subtype: &SubType) -> usize {
    match &subtype.composite {
        CompositeType::Struct(fields) => fields.len(),
        CompositeType::Function | CompositeType::Array(_) => 1,
    }
}
