//! The GC heap of one instance: structs, arrays, mark-sweep collection,
//! host root registration, and cross-instance canonical reference casts.
//!
//! Objects live in a slot table owned by the instance and are reclaimed by
//! bounded iterative mark-sweep collection when allocations reach
//! [`InstanceLimits::gc_slots`] or when [`Instance::collect_gc_garbage`] is
//! invoked (TD-254). Every live object counts one slot plus one per field or
//! element against `gc_slots`. Each heap has a unique identity and each slot
//! carries a monotonic generation counter so stale handles never alias newly
//! allocated objects. Cross-instance `ref.test`, `ref.cast`, `br_on_cast`,
//! and field/element accesses resolve iso-recursive canonical type identities
//! across instances on the same thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};

use super::exception;
use super::*;
use crate::types::{self, CanonicalTypeId, Kind, TypeTable};
use crate::{CompositeType, FieldType, StorageType};

static HEAPS: AtomicU32 = AtomicU32::new(1);

thread_local! {
    static LIVE_HEAPS: RefCell<HashMap<NonZeroU32, Weak<RefCell<Heap>>>> =
        RefCell::new(HashMap::new());
    static OWNER_FUNCTIONS: RefCell<HashMap<NonZeroU32, (NonZeroU32, Vec<CanonicalTypeId>)>> =
        RefCell::new(HashMap::new());
}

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

fn lookup_heap(id: NonZeroU32) -> Option<Rc<RefCell<Heap>>> {
    LIVE_HEAPS.with(|cell| cell.borrow().get(&id).and_then(Weak::upgrade))
}

pub(super) fn register_function_owner(
    owner: NonZeroU32,
    heap_id: NonZeroU32,
    canons: Vec<CanonicalTypeId>,
) {
    OWNER_FUNCTIONS.with(|cell| {
        let mut map = cell.borrow_mut();
        if map.try_reserve(1).is_ok() {
            map.insert(owner, (heap_id, canons));
        }
    });
}

pub(super) fn foreign_function_canonical(owner: NonZeroU32, index: u32) -> Option<CanonicalTypeId> {
    OWNER_FUNCTIONS.with(|cell| {
        cell.borrow()
            .get(&owner)
            .and_then(|(_, list)| list.get(index as usize).copied())
    })
}

/// Snapshot of an instance's GC heap usage and collection history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcStats {
    /// Currently live structs and arrays in this heap.
    pub live_objects: usize,
    /// Currently occupied slots (one per live object plus one per field or element).
    pub live_slots: usize,
    /// Configured slot ceiling ([`InstanceLimits::gc_slots`]).
    pub limit_slots: usize,
    /// Number of mark-sweep collection cycles completed on this heap.
    pub collections: usize,
}

#[derive(Default)]
pub(super) struct Heap {
    id: Option<NonZeroU32>,
    types: TypeTable,
    composites: Vec<CompositeType>,
    objects: Vec<Option<Object>>,
    generations: Vec<u32>,
    free_list: Vec<u32>,
    owned_exceptions: Vec<u32>,
    host_roots: HashMap<(u32, u32), usize>,
    slots: usize,
    live_objects: usize,
    collections: usize,
    limit: usize,
    function_owner: Option<NonZeroU32>,
}

struct Object {
    ty: u32,
    canon_ty: CanonicalTypeId,
    values: Vec<Slot>,
}

impl Drop for Heap {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            let _ = LIVE_HEAPS.try_with(|cell| {
                cell.borrow_mut().remove(&id);
            });
            if let Some(owner) = self.function_owner {
                let _ = OWNER_FUNCTIONS.try_with(|cell| {
                    let mut map = cell.borrow_mut();
                    if map.get(&owner).is_some_and(|(heap_id, _)| *heap_id == id) {
                        map.remove(&owner);
                    }
                });
            }
        }
        exception::detach_heap_exceptions(&self.owned_exceptions);
    }
}

impl Heap {
    pub(super) fn new_shared(
        declarations: &Declarations<'_>,
        function_owner: Option<NonZeroU32>,
        limit: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Rc<RefCell<Self>>, ExecutionError> {
        let mut failure = None;
        let table = TypeTable::new_canonical(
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
        let heap = Rc::new(RefCell::new(Self {
            id: Some(id),
            types,
            composites,
            objects: Vec::new(),
            generations: Vec::new(),
            free_list: Vec::new(),
            owned_exceptions: Vec::new(),
            host_roots: HashMap::new(),
            slots: 0,
            live_objects: 0,
            collections: 0,
            limit,
            function_owner,
        }));
        LIVE_HEAPS.with(|cell| {
            let mut map = cell.borrow_mut();
            if map.try_reserve(1).is_ok() {
                map.insert(id, Rc::downgrade(&heap));
            }
        });
        Ok(heap)
    }

    pub(super) fn id(&self) -> Option<NonZeroU32> {
        self.id
    }

    pub(super) fn types(&self) -> &TypeTable {
        &self.types
    }

    pub(super) fn stats(&self) -> GcStats {
        GcStats {
            live_objects: self.live_objects,
            live_slots: self.slots,
            limit_slots: self.limit,
            collections: self.collections,
        }
    }

    pub(super) fn track_exception(&mut self, id: u32, offset: usize) -> Result<(), ExecutionError> {
        append(&mut self.owned_exceptions, id, offset)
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

    /// Check whether `values` slots plus one object header fit within `limit`
    /// without triggering collection.
    pub(super) fn can_admit(&self, values: u64) -> Option<usize> {
        usize::try_from(values).ok().filter(|&count| {
            count
                .checked_add(1)
                .and_then(|needed| self.slots.checked_add(needed))
                .is_some_and(|total| total <= self.limit)
        })
    }

    /// Reserve room for `values` slots and one object header.
    pub(super) fn admit(&self, values: u64, offset: usize) -> Result<usize, ExecutionError> {
        self.can_admit(values)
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
        let canon_ty = self
            .types
            .canonical_id(ty)
            .ok_or_else(|| error(offset, Fault::LimitExceeded))?;
        let needed_slots = 1 + values.len();
        let object = Object {
            ty,
            canon_ty,
            values,
        };
        let (index, generation) = if let Some(slot_index) = self.free_list.pop() {
            let idx = slot_index as usize;
            let generation = self.generations[idx];
            self.objects[idx] = Some(object);
            (slot_index, generation)
        } else {
            let index = u32::try_from(self.objects.len())
                .map_err(|_| error(offset, Fault::LimitExceeded))?;
            self.objects
                .try_reserve(1)
                .map_err(|_| error(offset, Fault::LimitExceeded))?;
            self.generations
                .try_reserve(1)
                .map_err(|_| error(offset, Fault::LimitExceeded))?;
            self.objects.push(Some(object));
            self.generations.push(0);
            (index, 0)
        };
        self.slots += needed_slots;
        self.live_objects += 1;
        Ok(Reference::Any(AnyReference::Object(GcObject {
            heap,
            index,
            generation,
        })))
    }

    fn local_object_index(&self, object: GcObject, offset: usize) -> Result<usize, ExecutionError> {
        let index = object.index as usize;
        if Some(object.heap) == self.id
            && self.generations.get(index) == Some(&object.generation)
            && self.objects.get(index).is_some_and(Option::is_some)
        {
            Ok(index)
        } else {
            Err(error(offset, Fault::CastFailure))
        }
    }

    pub(super) fn object_exists(&self, object: GcObject) -> bool {
        self.local_object_index(object, 0).is_ok()
    }

    pub(super) fn object_type(&self, object: GcObject) -> Option<u32> {
        let index = self.local_object_index(object, 0).ok()?;
        self.objects[index].as_ref().map(|obj| obj.ty)
    }

    pub(super) fn object_canonical_type(&self, object: GcObject) -> Option<CanonicalTypeId> {
        let index = self.local_object_index(object, 0).ok()?;
        self.objects[index].as_ref().map(|obj| obj.canon_ty)
    }

    /// Register an external host root for `object`. Returns `false` if the
    /// object does not belong to this heap or is no longer live.
    pub(super) fn root_object(&mut self, object: GcObject) -> bool {
        if self.local_object_index(object, 0).is_err() {
            return false;
        }
        let key = (object.index, object.generation);
        if let Some(count) = self.host_roots.get_mut(&key) {
            let Some(next) = count.checked_add(1) else {
                return false;
            };
            *count = next;
            return true;
        }
        if self.host_roots.try_reserve(1).is_err() {
            return false;
        }
        self.host_roots.insert(key, 1);
        true
    }

    /// Release one external host root for `object`. Returns `false` if not rooted.
    pub(super) fn unroot_object(&mut self, object: GcObject) -> bool {
        if Some(object.heap) != self.id {
            return false;
        }
        let key = (object.index, object.generation);
        let remove = match self.host_roots.get_mut(&key) {
            Some(count) if *count > 1 => {
                *count -= 1;
                return true;
            }
            Some(_) => true,
            None => return false,
        };
        if remove {
            self.host_roots.remove(&key);
        }
        true
    }

    /// Read a field of a local struct object for host inspection, unpacking i8/i16 unsigned.
    pub(super) fn host_struct_get(&self, object: GcObject, field: u32) -> Option<HostValue> {
        let index = self.local_object_index(object, 0).ok()?;
        let obj = self.objects[index].as_ref()?;
        let CompositeType::Struct(fields) = self.composites.get(obj.ty as usize)? else {
            return None;
        };
        let field_ty = *fields.get(field as usize)?;
        let raw = *obj.values.get(field as usize)?;
        Some(unpack(field_ty.storage, raw, false))
    }

    /// Mutate a mutable field of a local struct object from the host.
    pub(super) fn host_struct_set(
        &mut self,
        object: GcObject,
        field: u32,
        value: HostValue,
    ) -> bool {
        let Ok(index) = self.local_object_index(object, 0) else {
            return false;
        };
        let Some(obj_ty) = self.objects[index].as_ref().map(|obj| obj.ty) else {
            return false;
        };
        let Some(CompositeType::Struct(fields)) = self.composites.get(obj_ty as usize) else {
            return false;
        };
        let Some(&field_ty) = fields.get(field as usize) else {
            return false;
        };
        if !field_ty.mutable || !self.host_value_matches_storage(value, field_ty.storage) {
            return false;
        }
        let packed = pack(field_ty.storage, value);
        if let Some(obj) = self.objects[index].as_mut() {
            obj.values[field as usize] = packed;
            true
        } else {
            false
        }
    }

    /// Read the length of a local array object for host inspection.
    pub(super) fn host_array_len(&self, object: GcObject) -> Option<u32> {
        let index = self.local_object_index(object, 0).ok()?;
        let obj = self.objects[index].as_ref()?;
        matches!(
            self.composites.get(obj.ty as usize),
            Some(CompositeType::Array(_))
        )
        .then(|| obj.values.len() as u32)
    }

    /// Read an element of a local array object for host inspection.
    pub(super) fn host_array_get(&self, object: GcObject, at: u32) -> Option<HostValue> {
        let index = self.local_object_index(object, 0).ok()?;
        let obj = self.objects[index].as_ref()?;
        let CompositeType::Array(field_ty) = *self.composites.get(obj.ty as usize)? else {
            return None;
        };
        let raw = *obj.values.get(at as usize)?;
        Some(unpack(field_ty.storage, raw, false))
    }

    /// Mutate an element of a mutable local array object from the host.
    pub(super) fn host_array_set(&mut self, object: GcObject, at: u32, value: HostValue) -> bool {
        let Ok(index) = self.local_object_index(object, 0) else {
            return false;
        };
        let Some(obj_ty) = self.objects[index].as_ref().map(|obj| obj.ty) else {
            return false;
        };
        let Some(&CompositeType::Array(field_ty)) = self.composites.get(obj_ty as usize) else {
            return false;
        };
        if !field_ty.mutable || !self.host_value_matches_storage(value, field_ty.storage) {
            return false;
        }
        let packed = pack(field_ty.storage, value);
        if let Some(obj) = self.objects[index].as_mut() {
            if let Some(slot) = obj.values.get_mut(at as usize) {
                *slot = packed;
                return true;
            }
        }
        false
    }

    fn host_value_matches_storage(&self, value: HostValue, storage: StorageType) -> bool {
        match storage {
            StorageType::I8 | StorageType::I16 => matches!(value, HostValue::Number(Value::I32(_))),
            StorageType::Value(ValueType::Ref {
                nullable,
                heap_type,
            }) => match value {
                HostValue::Ref(reference) => self.matches(reference, nullable, heap_type, |_| None),
                HostValue::Number(_) => false,
            },
            StorageType::Value(ty) => value.value_type() == ty,
        }
    }

    /// Bounded iterative mark-sweep collection with a per-object sweep hook
    /// invoked for each reclaimed [`GcObject`] handle before its slot
    /// generation advances.
    pub(super) fn collect_garbage_with(
        &mut self,
        seed_roots: impl FnOnce(&mut MarkRoots<'_>),
        mut on_sweep: impl FnMut(GcObject),
    ) -> usize {
        let Some(heap_id) = self.id else {
            return 0;
        };
        let count = self.objects.len();
        let mut marked_objs = Vec::new();
        if marked_objs.try_reserve_exact(count).is_err() {
            return 0;
        }
        marked_objs.resize(count, false);
        let mut worklist = Vec::new();
        let mut marked_exns = HashSet::new();
        let mut exn_worklist = Vec::new();

        {
            let mut roots = MarkRoots {
                heap_id,
                objects: &self.objects,
                generations: &self.generations,
                marked_objs: &mut marked_objs,
                worklist: &mut worklist,
                marked_exns: &mut marked_exns,
                exn_worklist: &mut exn_worklist,
            };
            // Seed host-registered GC roots first.
            for &(index, generation) in self.host_roots.keys() {
                roots.mark_local(index, generation);
            }
            seed_roots(&mut roots);
        }

        // Iterative mark phase: bounded by live object and exception counts.
        while !worklist.is_empty() || !exn_worklist.is_empty() {
            while let Some(index) = worklist.pop() {
                if let Some(obj) = &self.objects[index as usize] {
                    for &slot in &obj.values {
                        mark_slot(
                            slot,
                            heap_id,
                            &self.objects,
                            &self.generations,
                            &mut marked_objs,
                            &mut worklist,
                            &mut marked_exns,
                            &mut exn_worklist,
                        );
                    }
                }
            }
            while let Some(exn_id) = exn_worklist.pop() {
                let _ = exception::with_payload(exn_id, |_, values, _| {
                    for &slot in values {
                        mark_slot(
                            slot,
                            heap_id,
                            &self.objects,
                            &self.generations,
                            &mut marked_objs,
                            &mut worklist,
                            &mut marked_exns,
                            &mut exn_worklist,
                        );
                    }
                });
            }
        }

        // Sweep dead GC objects and recycle slots with incremented generations.
        let mut reclaimed_slots = 0usize;
        for (index, is_marked) in marked_objs.iter().enumerate() {
            if *is_marked {
                continue;
            }
            if let Some(obj) = self.objects[index].take() {
                let generation = self.generations[index];
                on_sweep(GcObject {
                    heap: heap_id,
                    index: index as u32,
                    generation,
                });
                let freed = 1 + obj.values.len();
                self.slots -= freed;
                self.live_objects -= 1;
                reclaimed_slots += freed;
                if let Some(next_gen) = generation.checked_add(1) {
                    self.generations[index] = next_gen;
                    if self.free_list.try_reserve(1).is_ok() {
                        self.free_list.push(index as u32);
                    }
                }
            }
        }

        // Sweep unreachable unpinned exception handles owned by this instance.
        self.owned_exceptions
            .retain(|&id| marked_exns.contains(&id) || !exception::remove_if_unpinned(id));

        self.collections = self.collections.saturating_add(1);
        reclaimed_slots
    }

    pub(super) fn read_slot(
        &self,
        reference: Reference,
        field_index: usize,
        offset: usize,
    ) -> Result<Slot, ExecutionError> {
        match reference {
            Reference::Any(AnyReference::Object(object)) => {
                if Some(object.heap) == self.id {
                    let idx = self.local_object_index(object, offset)?;
                    Ok(self.objects[idx].as_ref().expect("live object").values[field_index])
                } else {
                    let foreign = lookup_heap(object.heap)
                        .ok_or_else(|| error(offset, Fault::CastFailure))?;
                    let heap = foreign.borrow();
                    let idx = heap.local_object_index(object, offset)?;
                    Ok(heap.objects[idx].as_ref().expect("live object").values[field_index])
                }
            }
            reference if reference.is_null() => Err(error(offset, Fault::NullReference)),
            _ => Err(error(offset, Fault::CastFailure)),
        }
    }

    pub(super) fn write_slot(
        &mut self,
        reference: Reference,
        field_index: usize,
        value: Slot,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        match reference {
            Reference::Any(AnyReference::Object(object)) => {
                if Some(object.heap) == self.id {
                    let idx = self.local_object_index(object, offset)?;
                    self.objects[idx].as_mut().expect("live object").values[field_index] = value;
                    Ok(())
                } else {
                    let foreign = lookup_heap(object.heap)
                        .ok_or_else(|| error(offset, Fault::CastFailure))?;
                    let mut heap = foreign.borrow_mut();
                    let idx = heap.local_object_index(object, offset)?;
                    heap.objects[idx].as_mut().expect("live object").values[field_index] = value;
                    Ok(())
                }
            }
            reference if reference.is_null() => Err(error(offset, Fault::NullReference)),
            _ => Err(error(offset, Fault::CastFailure)),
        }
    }

    pub(super) fn array_len(
        &self,
        reference: Reference,
        offset: usize,
    ) -> Result<usize, ExecutionError> {
        match reference {
            Reference::Any(AnyReference::Object(object)) => {
                if Some(object.heap) == self.id {
                    let idx = self.local_object_index(object, offset)?;
                    Ok(self.objects[idx]
                        .as_ref()
                        .expect("live object")
                        .values
                        .len())
                } else {
                    let foreign = lookup_heap(object.heap)
                        .ok_or_else(|| error(offset, Fault::CastFailure))?;
                    let heap = foreign.borrow();
                    let idx = heap.local_object_index(object, offset)?;
                    Ok(heap.objects[idx]
                        .as_ref()
                        .expect("live object")
                        .values
                        .len())
                }
            }
            reference if reference.is_null() => Err(error(offset, Fault::NullReference)),
            _ => Err(error(offset, Fault::CastFailure)),
        }
    }

    pub(super) fn array_write_slice(
        &mut self,
        reference: Reference,
        start: usize,
        values: &[Slot],
        offset: usize,
    ) -> Result<(), ExecutionError> {
        match reference {
            Reference::Any(AnyReference::Object(object)) => {
                if Some(object.heap) == self.id {
                    let idx = self.local_object_index(object, offset)?;
                    let dst = &mut self.objects[idx].as_mut().expect("live object").values;
                    dst[start..start + values.len()].copy_from_slice(values);
                    Ok(())
                } else {
                    let foreign = lookup_heap(object.heap)
                        .ok_or_else(|| error(offset, Fault::CastFailure))?;
                    let mut heap = foreign.borrow_mut();
                    let idx = heap.local_object_index(object, offset)?;
                    let dst = &mut heap.objects[idx].as_mut().expect("live object").values;
                    dst[start..start + values.len()].copy_from_slice(values);
                    Ok(())
                }
            }
            reference if reference.is_null() => Err(error(offset, Fault::NullReference)),
            _ => Err(error(offset, Fault::CastFailure)),
        }
    }

    pub(super) fn array_fill(
        &mut self,
        reference: Reference,
        start: usize,
        count: usize,
        value: Slot,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        match reference {
            Reference::Any(AnyReference::Object(object)) => {
                if Some(object.heap) == self.id {
                    let idx = self.local_object_index(object, offset)?;
                    let dst = &mut self.objects[idx].as_mut().expect("live object").values;
                    dst[start..start + count].fill(value);
                    Ok(())
                } else {
                    let foreign = lookup_heap(object.heap)
                        .ok_or_else(|| error(offset, Fault::CastFailure))?;
                    let mut heap = foreign.borrow_mut();
                    let idx = heap.local_object_index(object, offset)?;
                    let dst = &mut heap.objects[idx].as_mut().expect("live object").values;
                    dst[start..start + count].fill(value);
                    Ok(())
                }
            }
            reference if reference.is_null() => Err(error(offset, Fault::NullReference)),
            _ => Err(error(offset, Fault::CastFailure)),
        }
    }

    /// Two distinct arrays (same or different heaps), or one array twice, for `array.copy`.
    pub(super) fn copy(
        &mut self,
        destination: Reference,
        at: usize,
        source: Reference,
        from: usize,
        count: usize,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let dst_obj = match destination {
            Reference::Any(AnyReference::Object(obj)) => obj,
            reference if reference.is_null() => return Err(error(offset, Fault::NullReference)),
            _ => return Err(error(offset, Fault::CastFailure)),
        };
        let src_obj = match source {
            Reference::Any(AnyReference::Object(obj)) => obj,
            reference if reference.is_null() => return Err(error(offset, Fault::NullReference)),
            _ => return Err(error(offset, Fault::CastFailure)),
        };
        let fits =
            |len: usize, start: usize| start.checked_add(count).is_some_and(|end| end <= len);

        if dst_obj.heap == src_obj.heap {
            if Some(dst_obj.heap) == self.id {
                return self.copy_local(dst_obj, at, src_obj, from, count, offset);
            }
            let foreign =
                lookup_heap(dst_obj.heap).ok_or_else(|| error(offset, Fault::CastFailure))?;
            return foreign
                .borrow_mut()
                .copy_local(dst_obj, at, src_obj, from, count, offset);
        }

        // Cross-heap copy: destination and source live in distinct heaps.
        let read_src = |src_heap: &Heap| -> Result<Vec<Slot>, ExecutionError> {
            let origin = src_heap.local_object_index(src_obj, offset)?;
            let src_vals = &src_heap.objects[origin].as_ref().expect("live").values;
            if !fits(src_vals.len(), from) {
                return Err(error(offset, Fault::ArrayOutOfBounds));
            }
            let mut tmp = Vec::new();
            tmp.try_reserve_exact(count)
                .map_err(|_| error(offset, Fault::LimitExceeded))?;
            tmp.extend_from_slice(&src_vals[from..from + count]);
            Ok(tmp)
        };

        let dst_len = self.array_len(destination, offset)?;
        if !fits(dst_len, at) {
            return Err(error(offset, Fault::ArrayOutOfBounds));
        }
        let copied = if Some(src_obj.heap) == self.id {
            read_src(self)?
        } else {
            let foreign =
                lookup_heap(src_obj.heap).ok_or_else(|| error(offset, Fault::CastFailure))?;
            let guard = foreign.borrow();
            read_src(&guard)?
        };
        self.array_write_slice(destination, at, &copied, offset)
    }

    fn copy_local(
        &mut self,
        dst_obj: GcObject,
        at: usize,
        src_obj: GcObject,
        from: usize,
        count: usize,
        offset: usize,
    ) -> Result<(), ExecutionError> {
        let target = self.local_object_index(dst_obj, offset)?;
        let origin = self.local_object_index(src_obj, offset)?;
        let fits =
            |len: usize, start: usize| start.checked_add(count).is_some_and(|end| end <= len);
        let target_len = self.objects[target].as_ref().expect("live").values.len();
        let origin_len = self.objects[origin].as_ref().expect("live").values.len();
        if !fits(target_len, at) || !fits(origin_len, from) {
            return Err(error(offset, Fault::ArrayOutOfBounds));
        }
        if target == origin {
            self.objects[target]
                .as_mut()
                .expect("live")
                .values
                .copy_within(from..from + count, at);
        } else {
            let (low, high) = self.objects.split_at_mut(target.max(origin));
            let (destination, source) = if target < origin {
                (
                    low[target].as_mut().expect("live"),
                    high[0].as_ref().expect("live"),
                )
            } else {
                (
                    high[0].as_mut().expect("live"),
                    low[origin].as_ref().expect("live"),
                )
            };
            destination.values[at..at + count].copy_from_slice(&source.values[from..from + count]);
        }
        Ok(())
    }

    /// Whether `reference` belongs to `(ref null? heap)` using iso-recursive
    /// canonical type identity across both local and foreign instances.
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
                0.. => {
                    if let Some(actual) = function_type(address) {
                        self.types.concrete_matches(actual, heap as u32)
                    } else if let (Some(owner), Some(expected_canon)) =
                        (address.owner(), self.types.canonical_id(heap as u32))
                    {
                        foreign_function_canonical(owner, address.index()).is_some_and(
                            |actual_canon| types::canonical_matches(actual_canon, expected_canon),
                        )
                    } else {
                        false
                    }
                }
                _ => false,
            },
            Reference::Extern(_) | Reference::Externalized(_) => heap == types::EXTERN,
            Reference::Exception(id) => heap == types::EXN && exception::exists(id),
            Reference::Any(any) => match (heap, any) {
                (types::ANY, _) => true,
                (types::EQ, AnyReference::Object(_) | AnyReference::I31(_)) => true,
                (types::I31, AnyReference::I31(_)) => true,
                (types::STRUCT | types::ARRAY | 0.., AnyReference::Object(object)) => {
                    if Some(object.heap) == self.id {
                        let Ok(idx) = self.local_object_index(object, 0) else {
                            return false;
                        };
                        let Some(actual) = self.objects[idx].as_ref().map(|o| o.ty) else {
                            return false;
                        };
                        match heap {
                            types::STRUCT => self.types.kind(actual) == Some(Kind::Struct),
                            types::ARRAY => self.types.kind(actual) == Some(Kind::Array),
                            _ => self.types.concrete_matches(actual, heap as u32),
                        }
                    } else {
                        let Some(foreign) = lookup_heap(object.heap) else {
                            return false;
                        };
                        let foreign_guard = foreign.borrow();
                        let Some(actual_canon) = foreign_guard.object_canonical_type(object) else {
                            return false;
                        };
                        match heap {
                            types::STRUCT => {
                                types::canonical_kind(actual_canon) == Some(Kind::Struct)
                            }
                            types::ARRAY => {
                                types::canonical_kind(actual_canon) == Some(Kind::Array)
                            }
                            _ => {
                                self.types
                                    .canonical_id(heap as u32)
                                    .is_some_and(|expected_canon| {
                                        types::canonical_matches(actual_canon, expected_canon)
                                    })
                            }
                        }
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

    /// Visit host identities held in live object fields (including nested exceptions).
    pub(super) fn visit_reference_roots(
        &self,
        visited_exns: &mut HashSet<u32>,
        visitor: &mut dyn FnMut(ReferenceRoot),
    ) {
        for object in self.objects.iter().flatten() {
            for &slot in &object.values {
                if let Some(root) = slot.host_root() {
                    visitor(root);
                }
                if let Slot::Ref(Reference::Exception(id)) = slot {
                    exception::visit_exception_roots(id, visited_exns, visitor);
                }
            }
        }
    }
}

/// Collector root feeder used by [`Heap::collect_garbage`].
pub(super) struct MarkRoots<'a> {
    heap_id: NonZeroU32,
    objects: &'a [Option<Object>],
    generations: &'a [u32],
    marked_objs: &'a mut [bool],
    worklist: &'a mut Vec<u32>,
    marked_exns: &'a mut HashSet<u32>,
    exn_worklist: &'a mut Vec<u32>,
}

impl MarkRoots<'_> {
    pub(super) fn mark_slot(&mut self, slot: Slot) {
        mark_slot(
            slot,
            self.heap_id,
            self.objects,
            self.generations,
            self.marked_objs,
            self.worklist,
            self.marked_exns,
            self.exn_worklist,
        );
    }

    pub(super) fn mark_reference(&mut self, reference: Reference) {
        self.mark_slot(Slot::Ref(reference));
    }

    fn mark_local(&mut self, index: u32, generation: u32) {
        let idx = index as usize;
        if self.generations.get(idx) == Some(&generation)
            && self.objects.get(idx).is_some_and(Option::is_some)
            && !self.marked_objs[idx]
        {
            self.marked_objs[idx] = true;
            if self.worklist.try_reserve(1).is_ok() {
                self.worklist.push(index);
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "borrows disjoint Heap fields during iterative mark traversal"
)]
fn mark_slot(
    slot: Slot,
    heap_id: NonZeroU32,
    objects: &[Option<Object>],
    generations: &[u32],
    marked_objs: &mut [bool],
    worklist: &mut Vec<u32>,
    marked_exns: &mut HashSet<u32>,
    exn_worklist: &mut Vec<u32>,
) {
    match slot {
        Slot::Ref(
            Reference::Any(AnyReference::Object(obj))
            | Reference::Externalized(AnyReference::Object(obj)),
        ) if obj.heap == heap_id => {
            let idx = obj.index as usize;
            if generations.get(idx) == Some(&obj.generation)
                && objects.get(idx).is_some_and(Option::is_some)
                && !marked_objs[idx]
            {
                marked_objs[idx] = true;
                if worklist.try_reserve(1).is_ok() {
                    worklist.push(obj.index);
                }
            }
        }
        Slot::Ref(Reference::Exception(exn_id))
            if marked_exns.try_reserve(1).is_ok()
                && marked_exns.insert(exn_id)
                && exn_worklist.try_reserve(1).is_ok() =>
        {
            exn_worklist.push(exn_id);
        }
        _ => {}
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
