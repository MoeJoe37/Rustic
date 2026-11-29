//! The GC heap of one instance: structs and arrays, and reference casts.
//!
//! Objects live in an arena owned by the instance and are never collected
//! while it lives (TD-245). Every object counts one slot plus one per field
//! or element against [`InstanceLimits::gc_slots`]. Each heap has its own
//! identity, so an object that reaches another instance through `externref`
//! stays opaque there: it matches only `any` and `eq`.

use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::types::{self, Kind, TypeTable};
use crate::{CompositeType, FieldType, StorageType};

static HEAPS: AtomicU32 = AtomicU32::new(1);

/// A fresh heap identity. Identities are never reused, so an object can
/// never be mistaken for one in a later heap.
fn next_heap() -> Option<NonZeroU32> {
    let mut current = HEAPS.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(1)?;
        match HEAPS.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return NonZeroU32::new(current),
            Err(actual) => current = actual,
        }
    }
}

#[derive(Default)]
pub(super) struct Heap {
    id: Option<NonZeroU32>,
    types: TypeTable,
    composites: Vec<CompositeType>,
    objects: Vec<Object>,
    slots: usize,
    limit: usize,
}

struct Object {
    ty: u32,
    values: Vec<Slot>,
}

impl Heap {
    pub(super) fn new(
        declarations: &Declarations<'_>,
        limit: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Self, ExecutionError> {
        let mut failure = None;
        let table = TypeTable::new(
            &declarations.types,
            &declarations.subtypes,
            |index, work| match budget.spend(declarations.types[index].offset, work) {
                Ok(()) => true,
                Err(stop) => {
                    failure = Some(stop);
                    false
                }
            },
        );
        let types = match table {
            Ok(types) => types,
            Err(stop) => {
                let offset = declarations.types.get(stop.index).map_or(0, |e| e.offset);
                return Err(failure.unwrap_or_else(|| error(offset, Fault::LimitExceeded)));
            }
        };
        let mut composites = Vec::new();
        let gc = declarations
            .subtypes
            .iter()
            .any(|subtype| !matches!(subtype.composite, CompositeType::Function));
        if gc {
            composites
                .try_reserve_exact(declarations.subtypes.len())
                .map_err(|_| error(0, Fault::LimitExceeded))?;
            for (subtype, entry) in declarations.subtypes.iter().zip(&declarations.types) {
                budget.spend(entry.offset, 1)?;
                let mut composite = CompositeType::Function;
                if let CompositeType::Struct(fields) = &subtype.composite {
                    let mut copy = Vec::new();
                    copy.try_reserve_exact(fields.len())
                        .map_err(|_| error(entry.offset, Fault::LimitExceeded))?;
                    copy.extend_from_slice(fields);
                    composite = CompositeType::Struct(copy);
                } else if let CompositeType::Array(field) = subtype.composite {
                    composite = CompositeType::Array(field);
                }
                composites.push(composite);
            }
        }
        let id = next_heap().ok_or_else(|| error(0, Fault::LimitExceeded))?;
        Ok(Self {
            id: Some(id),
            types,
            composites,
            objects: Vec::new(),
            slots: 0,
            limit,
        })
    }

    pub(super) fn struct_fields(&self, ty: u32) -> &[FieldType] {
        match &self.composites[ty as usize] {
            CompositeType::Struct(fields) => fields,
            _ => unreachable!("validated struct type"),
        }
    }

    pub(super) fn array_field(&self, ty: u32) -> FieldType {
        match self.composites[ty as usize] {
            CompositeType::Array(field) => field,
            _ => unreachable!("validated array type"),
        }
    }

    /// Reserve room for `values` slots and one object header.
    pub(super) fn admit(&self, values: u64, offset: usize) -> Result<usize, ExecutionError> {
        usize::try_from(values)
            .ok()
            .filter(|&count| {
                count
                    .checked_add(1)
                    .and_then(|needed| self.slots.checked_add(needed))
                    .is_some_and(|total| total <= self.limit)
            })
            .ok_or_else(|| error(offset, Fault::LimitExceeded))
    }

    /// Allocate an object whose values are already packed for its fields.
    pub(super) fn allocate(
        &mut self,
        ty: u32,
        values: Vec<Slot>,
        offset: usize,
    ) -> Result<Reference, ExecutionError> {
        self.admit(values.len() as u64, offset)?;
        let heap = self.id.expect("instantiated heap");
        let index =
            u32::try_from(self.objects.len()).map_err(|_| error(offset, Fault::LimitExceeded))?;
        self.slots += 1 + values.len();
        append(&mut self.objects, Object { ty, values }, offset)?;
        Ok(Reference::Any(AnyReference::Object(GcObject {
            heap,
            index,
        })))
    }

    fn object_index(&self, reference: Reference, offset: usize) -> Result<usize, ExecutionError> {
        match reference {
            Reference::Any(AnyReference::Object(object)) if Some(object.heap) == self.id => {
                Ok(object.index as usize)
            }
            reference if reference.is_null() => Err(error(offset, Fault::NullReference)),
            _ => Err(error(offset, Fault::CastFailure)),
        }
    }

    pub(super) fn values(
        &self,
        reference: Reference,
        offset: usize,
    ) -> Result<&[Slot], ExecutionError> {
        let index = self.object_index(reference, offset)?;
        Ok(&self.objects[index].values)
    }

    pub(super) fn values_mut(
        &mut self,
        reference: Reference,
        offset: usize,
    ) -> Result<&mut Vec<Slot>, ExecutionError> {
        let index = self.object_index(reference, offset)?;
        Ok(&mut self.objects[index].values)
    }

    /// Two distinct arrays, or one array twice, for `array.copy`.
    pub(super) fn copy(
        &mut self,
        destination: Reference,
        at: usize,
        source: Reference,
        from: usize,
        count: usize,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let target = self.object_index(destination, offset)?;
        let origin = self.object_index(source, offset)?;
        let fits =
            |len: usize, start: usize| start.checked_add(count).is_some_and(|end| end <= len);
        if !fits(self.objects[target].values.len(), at)
            || !fits(self.objects[origin].values.len(), from)
        {
            return Err(error(offset, Fault::ArrayOutOfBounds));
        }
        if target == origin {
            self.objects[target]
                .values
                .copy_within(from..from + count, at);
        } else {
            let (low, high) = self.objects.split_at_mut(target.max(origin));
            let (destination, source) = if target < origin {
                (&mut low[target], &high[0])
            } else {
                (&mut high[0], &low[origin])
            };
            destination.values[at..at + count].copy_from_slice(&source.values[from..from + count]);
        }
        Ok(())
    }

    /// Whether `reference` belongs to `(ref null? heap)`. `function_type`
    /// gives the type index of a function defined or imported here.
    pub(super) fn matches(
        &self,
        reference: Reference,
        nullable: bool,
        heap: i64,
        function_type: impl Fn(FunctionAddress) -> Option<u32>,
    ) -> bool {
        if reference.is_null() {
            return nullable;
        }
        match reference {
            Reference::Function(address) => match heap {
                types::FUNC => true,
                0.. => function_type(address)
                    .is_some_and(|actual| self.types.concrete_matches(actual, heap as u32)),
                _ => false,
            },
            Reference::Extern(_) | Reference::Externalized(_) => heap == types::EXTERN,
            Reference::Exception(_) => heap == types::EXN,
            Reference::Any(any) => match (heap, any) {
                (types::ANY, _) => true,
                (types::EQ, AnyReference::Object(_) | AnyReference::I31(_)) => true,
                (types::I31, AnyReference::I31(_)) => true,
                (types::STRUCT | types::ARRAY | 0.., AnyReference::Object(object))
                    if Some(object.heap) == self.id =>
                {
                    let Some(actual) = self.objects.get(object.index as usize).map(|o| o.ty) else {
                        return false;
                    };
                    match heap {
                        types::STRUCT => self.types.kind(actual) == Some(Kind::Struct),
                        types::ARRAY => self.types.kind(actual) == Some(Kind::Array),
                        _ => self.types.concrete_matches(actual, heap as u32),
                    }
                }
                _ => false,
            },
            Reference::NullFunction
            | Reference::NullExtern
            | Reference::NullException
            | Reference::NullAny => unreachable!("null handled above"),
        }
    }

    /// Visit host identities held in object fields.
    pub(super) fn visit_reference_roots(&self, visitor: &mut dyn FnMut(ReferenceRoot)) {
        for object in &self.objects {
            for root in object.values.iter().filter_map(Slot::host_root) {
                visitor(root);
            }
        }
    }
}

/// Store an operand in a field: packed fields keep their low bits.
pub(super) fn pack(storage: StorageType, value: Slot) -> Slot {
    match storage {
        StorageType::I8 => Slot::Number(Value::I32(value.i32() & 0xff)),
        StorageType::I16 => Slot::Number(Value::I32(value.i32() & 0xffff)),
        StorageType::Value(_) => value,
    }
}

/// Read a field as an operand, sign-extending packed values when `signed`.
pub(super) fn unpack(storage: StorageType, value: Slot, signed: bool) -> Slot {
    let bits = match storage {
        StorageType::I8 => 8,
        StorageType::I16 => 16,
        StorageType::Value(_) => return value,
    };
    let raw = value.i32();
    let shift = 32 - bits;
    Slot::Number(Value::I32(if signed {
        (raw << shift) >> shift
    } else {
        raw
    }))
}

/// The default value of a field.
pub(super) fn default(field: FieldType) -> Slot {
    Slot::zero(field.storage.unpacked())
}

/// Bytes one element of `storage` occupies in a data segment.
pub(super) fn byte_width(storage: StorageType) -> usize {
    match storage {
        StorageType::I8 => 1,
        StorageType::I16 => 2,
        StorageType::Value(ValueType::I32 | ValueType::F32) => 4,
        StorageType::Value(ValueType::I64 | ValueType::F64) => 8,
        StorageType::Value(ValueType::V128) => 16,
        StorageType::Value(ValueType::Ref { .. }) => unreachable!("validated numeric array"),
    }
}

/// Read one little-endian element of `storage` from data bytes.
pub(super) fn read_element(storage: StorageType, bytes: &[u8]) -> Slot {
    let mut wide = [0u8; 16];
    wide[..bytes.len()].copy_from_slice(bytes);
    let bits = u128::from_le_bytes(wide);
    Slot::Number(match storage {
        StorageType::I8 | StorageType::I16 | StorageType::Value(ValueType::I32) => {
            Value::I32(bits as u32 as i32)
        }
        StorageType::Value(ValueType::I64) => Value::I64(bits as u64 as i64),
        StorageType::Value(ValueType::F32) => Value::F32(bits as u32),
        StorageType::Value(ValueType::F64) => Value::F64(bits as u64),
        StorageType::Value(ValueType::V128) => Value::V128(bits),
        StorageType::Value(ValueType::Ref { .. }) => unreachable!("validated numeric array"),
    })
}

/// `any.convert_extern`.
pub(super) fn internalize(reference: Reference) -> Reference {
    match reference {
        Reference::Extern(host) => Reference::Any(AnyReference::Host(host)),
        Reference::Externalized(any) => Reference::Any(any),
        _ => Reference::NullAny,
    }
}

/// `extern.convert_any`.
pub(super) fn externalize(reference: Reference) -> Reference {
    match reference {
        Reference::Any(AnyReference::Host(host)) => Reference::Extern(host),
        Reference::Any(any) => Reference::Externalized(any),
        _ => Reference::NullExtern,
    }
}

/// `ref.i31`: keep the low 31 bits.
pub(super) fn i31(value: i32) -> Reference {
    Reference::Any(AnyReference::I31(value as u32 & 0x7fff_ffff))
}

/// `i31.get_s` and `i31.get_u`.
pub(super) fn i31_value(
    reference: Reference,
    signed: bool,
    offset: usize,
) -> Result<i32, ExecutionError> {
    let Reference::Any(AnyReference::I31(bits)) = reference else {
        return Err(error(offset, Fault::NullReference));
    };
    Ok(if signed {
        ((bits << 1) as i32) >> 1
    } else {
        bits as i32
    })
}

/// `ref.eq`: identity for objects, value for `i31`, and nulls are equal.
pub(super) fn equal(first: Reference, second: Reference) -> bool {
    (first.is_null() && second.is_null()) || first == second
}
