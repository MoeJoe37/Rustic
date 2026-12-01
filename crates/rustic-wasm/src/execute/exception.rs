//! Exception tag identities, heap-backed `exnref` storage, and exceptions
//! that cross the host boundary.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::rc::Rc;

use super::{ExternalReference, HostValue, Reference, ReferenceRoot};
use crate::ValueType;

/// Maximum number of simultaneously live heap-backed exception records on one thread.
const MAX_LIVE_EXCEPTIONS: usize = 1 << 20;

use crate::types::CanonicalTypeId;

#[derive(Debug)]
struct TagInner {
    params: Box<[ValueType]>,
    canonical_type: Option<CanonicalTypeId>,
}

/// An exception tag with its own identity. A module-defined tag gets a new
/// identity per instance; an imported tag keeps the identity it was given.
/// Two tags match only when they are the same identity.
#[derive(Clone, Debug)]
pub struct ExceptionTag(Rc<TagInner>);

impl ExceptionTag {
    /// Allocate a fresh tag whose payload has these parameter types.
    pub fn new(params: &[ValueType]) -> Self {
        Self::with_canonical_type(params, None)
    }

    pub(super) fn with_canonical_type(
        params: &[ValueType],
        canonical_type: Option<CanonicalTypeId>,
    ) -> Self {
        Self(Rc::new(TagInner {
            params: params.into(),
            canonical_type,
        }))
    }

    /// The payload's value types.
    pub fn params(&self) -> &[ValueType] {
        &self.0.params
    }

    /// Process-wide canonical type identity when defined inside a module.
    pub fn canonical_type(&self) -> Option<CanonicalTypeId> {
        self.0.canonical_type
    }

    /// Whether both handles name the same tag.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Heap bytes retained by a tag with `params` parameters.
    pub const fn storage_bytes(params: usize) -> usize {
        2 * size_of::<usize>() + size_of::<TagInner>() + params * size_of::<ValueType>()
    }
}

/// An exception that leaves an invocation uncaught, or that a host raises
/// into the instance that called it.
///
/// `origin` is the host's identity for the exception (for example its
/// `WebAssembly.Exception` object). The interpreter keeps it while the
/// exception is in flight and hands it back unchanged, so rethrowing an
/// exception preserves its identity. Embedders trace references in
/// `values` and `origin` while they hold one.
#[derive(Clone, Debug)]
pub struct ThrownException {
    /// The exception's tag.
    pub tag: ExceptionTag,
    /// The payload, matching the tag's parameter types.
    pub values: Vec<HostValue>,
    /// The host identity of the exception, when the host created it.
    pub origin: Option<ExternalReference>,
}

impl ThrownException {
    /// Whether the payload matches the tag's parameter types.
    pub fn is_well_typed(&self) -> bool {
        self.values.len() == self.tag.params().len()
            && self
                .values
                .iter()
                .zip(self.tag.params())
                .all(|(value, &ty)| match (*value, ty) {
                    (
                        HostValue::Ref(reference),
                        ValueType::Ref {
                            nullable,
                            heap_type,
                        },
                    ) => {
                        if reference.is_null() {
                            nullable
                                && value.value_type()
                                    == ValueType::Ref {
                                        nullable: true,
                                        heap_type,
                                    }
                                || (nullable
                                    && matches!(
                                        (reference, heap_type),
                                        (Reference::NullFunction, -16 | -13 | 0..)
                                            | (Reference::NullExtern, -17 | -14)
                                            | (Reference::NullException, -23 | -12)
                                            | (Reference::NullAny, -22..=-18 | -15 | 0..)
                                    ))
                        } else {
                            value.value_type()
                                == ValueType::Ref {
                                    nullable: true,
                                    heap_type,
                                }
                                || matches!(
                                    (reference, heap_type),
                                    (Reference::Function(_), -16 | 0..)
                                        | (Reference::Extern(_) | Reference::Externalized(_), -17)
                                        | (Reference::Exception(_), -23)
                                        | (Reference::Any(_), -22..=-18 | 0..)
                                )
                        }
                    }
                    (val, expected) => val.value_type() == expected,
                })
    }
}

struct ExceptionRecord {
    tag: ExceptionTag,
    values: Vec<HostValue>,
    origin: Option<ExternalReference>,
    owner_heap: Option<NonZeroU32>,
    pins: usize,
}

struct ExceptionStore {
    next_id: u32,
    entries: HashMap<u32, ExceptionRecord>,
}

impl Default for ExceptionStore {
    fn default() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
        }
    }
}

thread_local! {
    static EXCEPTIONS: RefCell<ExceptionStore> = RefCell::new(ExceptionStore::default());
}

/// Allocate a heap-backed exception record and return its unique handle.
pub(super) fn allocate(
    owner_heap: Option<NonZeroU32>,
    tag: ExceptionTag,
    values: Vec<HostValue>,
    origin: Option<ExternalReference>,
    pin: bool,
) -> Option<u32> {
    EXCEPTIONS.with(|cell| {
        let mut store = cell.borrow_mut();
        if store.entries.len() >= MAX_LIVE_EXCEPTIONS {
            return None;
        }
        let id = store.next_id;
        store.next_id = id.checked_add(1)?;
        store.entries.try_reserve(1).ok()?;
        store.entries.insert(
            id,
            ExceptionRecord {
                tag,
                values,
                origin,
                owner_heap,
                pins: usize::from(pin),
            },
        );
        Some(id)
    })
}

/// Whether an exception handle refers to a live heap-backed exception record.
pub(super) fn exists(id: u32) -> bool {
    EXCEPTIONS.with(|cell| cell.borrow().entries.contains_key(&id))
}

/// Read the tag of a live exception record.
pub(super) fn tag(id: u32) -> Option<ExceptionTag> {
    EXCEPTIONS.with(|cell| cell.borrow().entries.get(&id).map(|e| e.tag.clone()))
}

/// Borrow the tag, payload, and host origin of a live exception record.
pub(super) fn with_payload<R>(
    id: u32,
    f: impl FnOnce(&ExceptionTag, &[HostValue], Option<ExternalReference>) -> R,
) -> Option<R> {
    EXCEPTIONS.with(|cell| {
        let store = cell.borrow();
        let entry = store.entries.get(&id)?;
        Some(f(&entry.tag, &entry.values, entry.origin))
    })
}

/// Clone a live exception record into a [`ThrownException`].
pub(super) fn clone_thrown(id: u32) -> Option<Result<ThrownException, ()>> {
    EXCEPTIONS.with(|cell| {
        let store = cell.borrow();
        let entry = store.entries.get(&id)?;
        let mut values = Vec::new();
        if values.try_reserve_exact(entry.values.len()).is_err() {
            return Some(Err(()));
        }
        values.extend_from_slice(&entry.values);
        Some(Ok(ThrownException {
            tag: entry.tag.clone(),
            values,
            origin: entry.origin,
        }))
    })
}

/// Pin a live exception record so it outlives its allocating instance/GC.
pub(super) fn pin(id: u32) -> bool {
    EXCEPTIONS.with(|cell| {
        let mut store = cell.borrow_mut();
        let Some(entry) = store.entries.get_mut(&id) else {
            return false;
        };
        if let Some(next) = entry.pins.checked_add(1) {
            entry.pins = next;
            true
        } else {
            false
        }
    })
}

/// Release one external pin on an exception record. If it is no longer owned
/// by a live heap and has zero pins, reclaim it immediately.
pub(super) fn unpin(id: u32) -> bool {
    EXCEPTIONS.with(|cell| {
        let mut store = cell.borrow_mut();
        let remove = {
            let Some(entry) = store.entries.get_mut(&id) else {
                return false;
            };
            if entry.pins == 0 {
                return false;
            }
            entry.pins -= 1;
            entry.pins == 0 && entry.owner_heap.is_none()
        };
        if remove {
            store.entries.remove(&id);
        }
        true
    })
}

/// Reclaim an unpinned exception record (used by GC sweep and immediate
/// non-ref catches). Returns `true` if the record is no longer present.
pub(super) fn remove_if_unpinned(id: u32) -> bool {
    EXCEPTIONS.with(|cell| {
        let mut store = cell.borrow_mut();
        match store.entries.get(&id) {
            Some(entry) if entry.pins == 0 => {
                store.entries.remove(&id);
                true
            }
            Some(_) => false,
            None => true,
        }
    })
}

/// Called when an instance's GC heap is dropped: reclaim unpinned exceptions
/// and detach pinned ones so cross-instance/shared holders remain valid.
pub(super) fn detach_heap_exceptions(ids: &[u32]) {
    if ids.is_empty() {
        return;
    }
    let _ = EXCEPTIONS.try_with(|cell| {
        let mut store = cell.borrow_mut();
        for &id in ids {
            let remove = match store.entries.get_mut(&id) {
                Some(entry) if entry.pins == 0 => true,
                Some(entry) => {
                    entry.owner_heap = None;
                    false
                }
                None => false,
            };
            if remove {
                store.entries.remove(&id);
            }
        }
    });
}

/// Pin if `reference` is a non-null exception handle.
pub(super) fn pin_ref(reference: Reference) {
    if let Reference::Exception(id) = reference {
        let _ = pin(id);
    }
}

/// Unpin if `reference` is a non-null exception handle.
pub(super) fn unpin_ref(reference: Reference) {
    if let Reference::Exception(id) = reference {
        let _ = unpin(id);
    }
}

/// Pin if `slot` holds a non-null exception reference.
pub(super) fn pin_slot(slot: HostValue) {
    if let HostValue::Ref(reference) = slot {
        pin_ref(reference);
    }
}

/// Unpin if `slot` holds a non-null exception reference.
pub(super) fn unpin_slot(slot: HostValue) {
    if let HostValue::Ref(reference) = slot {
        unpin_ref(reference);
    }
}

/// Iteratively visit all host reference roots reachable from an exception
/// record's origin and payload (including nested exception references).
pub(super) fn visit_exception_roots(
    start_id: u32,
    visited: &mut HashSet<u32>,
    visitor: &mut dyn FnMut(ReferenceRoot),
) {
    let mut stack = Vec::new();
    if visited.insert(start_id) {
        stack.push(start_id);
    }
    while let Some(id) = stack.pop() {
        let mut found_roots = Vec::new();
        let mut nested = Vec::new();
        let _ = with_payload(id, |_, values, origin| {
            if let Some(ext) = origin {
                found_roots.push(ReferenceRoot::External(ext));
            }
            for &slot in values {
                if let Some(root) = slot.host_root() {
                    found_roots.push(root);
                }
                if let HostValue::Ref(Reference::Exception(child)) = slot {
                    nested.push(child);
                }
            }
        });
        for root in found_roots {
            visitor(root);
        }
        for child in nested {
            if visited.insert(child) {
                stack.push(child);
            }
        }
    }
}
