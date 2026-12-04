use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DOCUMENT_ID: IdSequence = IdSequence::new();

/// A process-local identity sequence that never wraps or reissues a value.
pub struct IdSequence(AtomicU64);

impl IdSequence {
    /// A fresh identity domain, starting at one.
    pub const fn new() -> Self {
        Self(AtomicU64::new(1))
    }

    /// Allocate the next identity, failing permanently on exhaustion.
    pub fn allocate(&self) -> Result<NonZeroU64, IdExhausted> {
        // Relaxed is sufficient for uniqueness; IDs do not publish other memory.
        let mut value = self.0.load(Ordering::Relaxed);
        loop {
            let next = value.checked_add(1).ok_or(IdExhausted)?;
            match self
                .0
                .compare_exchange_weak(value, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return NonZeroU64::new(value).ok_or(IdExhausted),
                Err(actual) => value = actual,
            }
        }
    }
}

impl Default for IdSequence {
    fn default() -> Self {
        Self::new()
    }
}

/// A process-local document identity that is never reused, including after drop.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DocumentId(NonZeroU64);

impl DocumentId {
    /// Allocate a unique identity, failing permanently if the counter is exhausted.
    pub fn allocate() -> Result<Self, IdExhausted> {
        NEXT_DOCUMENT_ID.allocate().map(Self)
    }
}

/// A node's document, storage slot, and slot generation.
///
/// The owning document must validate all three fields on every lookup. Constructing
/// an ID does not create a node, keep one alive, or grant access to a document.
///
/// The fields are packed to 4-byte alignment (PERF-10, ADR 0119): 20 bytes
/// instead of 24, and an `Option<NodeId>` is 20 bytes too (the generation
/// is never zero). Every DOM node holds seven such links. Field order, and
/// so the derived ordering, is unchanged; the fields are only ever copied.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(C, packed(4))]
pub struct NodeId {
    document: DocumentId,
    slot: u32,
    generation: NonZeroU64,
}

impl NodeId {
    /// Construct a storage identity; the owner remains responsible for validation.
    pub const fn from_parts(document: DocumentId, slot: u32, generation: NonZeroU64) -> Self {
        Self {
            document,
            slot,
            generation,
        }
    }

    /// The document that owns this storage identity.
    pub const fn document(self) -> DocumentId {
        self.document
    }

    /// Storage slot; this is not valid without checking document and generation.
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// Generation of the slot when this identity was created.
    pub const fn generation(self) -> NonZeroU64 {
        self.generation
    }
}

/// The process-local identity space has been exhausted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IdExhausted;

impl fmt::Display for IdExhausted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("identity space exhausted")
    }
}

impl std::error::Error for IdExhausted {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_ids_are_packed_and_keep_their_order() {
        assert_eq!(size_of::<NodeId>(), 20);
        assert_eq!(size_of::<Option<NodeId>>(), 20);
        let document = DocumentId(NonZeroU64::MIN);
        let id = |slot, generation| {
            NodeId::from_parts(document, slot, NonZeroU64::new(generation).unwrap())
        };
        assert!(id(1, 9) < id(2, 1));
        assert!(id(1, 1) < id(1, 2));
        assert_eq!(id(3, 4).slot(), 3);
        assert_eq!(id(3, 4).generation().get(), 4);
        assert_eq!(id(3, 4).document(), document);
    }

    #[test]
    fn exhaustion_does_not_wrap_or_reuse_an_identity() {
        let counter = IdSequence(AtomicU64::new(u64::MAX - 1));
        assert_eq!(counter.allocate().unwrap().get(), u64::MAX - 1);
        assert_eq!(counter.allocate(), Err(IdExhausted));
        assert_eq!(counter.allocate(), Err(IdExhausted));
        assert_eq!(counter.0.load(Ordering::Relaxed), u64::MAX);
    }

    #[test]
    fn allocation_is_unique_across_threads() {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..128)
                        .map(|_| DocumentId::allocate().unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let ids: std::collections::HashSet<_> = threads
            .into_iter()
            .flat_map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(ids.len(), 1024);
    }
}
