//! Type equivalence and subtyping shared by validation and execution.
//!
//! Types are compared iso-recursively: two defined types are equivalent when
//! they sit at the same position of equivalent recursion groups. Each type
//! gets the index of the first type equivalent to it (`canon`). Concrete
//! subtyping follows declared supertypes.

use std::collections::HashMap;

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

/// Canonical type identities, declared supertypes and kinds by type index.
#[derive(Clone, Debug, Default)]
pub(crate) struct TypeTable {
    canon: Vec<u32>,
    supers: Vec<Option<u32>>,
    kinds: Vec<Kind>,
}

/// A failure while building the table at a type index: the work budget ran
/// out or an allocation failed.
pub(crate) struct TableError {
    pub(crate) index: usize,
}

impl TypeTable {
    /// Build the table. `spend` charges work and may stop the build.
    pub(crate) fn new(
        types: &[Declaration<FunctionType>],
        subtypes: &[SubType],
        mut spend: impl FnMut(usize, usize) -> bool,
    ) -> Result<Self, TableError> {
        let mut table = Self::default();
        let count = subtypes.len().min(types.len());
        let alloc = |index| TableError { index };
        table.canon.try_reserve_exact(count).map_err(|_| alloc(0))?;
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
            for index in start..start + len {
                let subtype = &subtypes[index];
                let signature = &types[index].value;
                let size = signature.params.len() + signature.results.len() + fields(subtype);
                if !spend(index, 1 + size) {
                    return Err(TableError { index });
                }
                key.try_reserve(8 + 2 * size).map_err(|_| alloc(index))?;
                let reference = |heap: u32| -> i64 {
                    let heap = heap as usize;
                    if (start..start + len).contains(&heap) {
                        // Group-relative references are encoded above any
                        // canonical index.
                        i64::from(u32::MAX) + (heap - start) as i64
                    } else {
                        i64::from(table.canon.get(heap).copied().unwrap_or(u32::MAX))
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
                            value(&mut key, ty);
                        }
                        key.push(signature.results.len() as i64);
                        for &ty in &signature.results {
                            value(&mut key, ty);
                        }
                    }
                    CompositeType::Struct(fields) => {
                        key.push(-11);
                        key.push(fields.len() as i64);
                        for &item in fields {
                            field(&mut key, item);
                        }
                    }
                    CompositeType::Array(item) => {
                        key.push(-12);
                        field(&mut key, *item);
                    }
                }
            }
            groups.try_reserve(1).map_err(|_| alloc(start))?;
            let first = *groups.entry(key).or_insert(start as u32);
            for (offset, subtype) in subtypes[start..start + len].iter().enumerate() {
                table.canon.push(first + offset as u32);
                table.supers.push(subtype.supertype);
                table.kinds.push(match subtype.composite {
                    CompositeType::Function => Kind::Function,
                    CompositeType::Struct(_) => Kind::Struct,
                    CompositeType::Array(_) => Kind::Array,
                });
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

fn fields(subtype: &SubType) -> usize {
    match &subtype.composite {
        CompositeType::Struct(fields) => fields.len(),
        CompositeType::Function | CompositeType::Array(_) => 1,
    }
}
