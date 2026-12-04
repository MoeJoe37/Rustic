//! Shared, copy-on-write storage for a style's longhand values (PERF-10,
//! ADR 0119).
//!
//! A specified or computed style holds one value for every longhand in
//! [`PropertyId::ALL`]. Stored flat, that is 214 values of
//! `size_of::<PropertyValue>()` bytes per style, twice per element (the
//! specified and the computed style), however few properties differ from
//! their parent's or initial values. [`StyleValues`] stores the values in
//! fixed groups of [`GROUP_LEN`] longhands instead: inherited longhands
//! first, then the reset ones, each in [`PropertyId::ALL`] order. Every
//! group is an `Arc` shared between styles whose values for those
//! longhands are equal, so
//!
//! - a child that sets no inherited property shares its parent's
//!   inherited groups (the "inherited struct" of other engines);
//! - an element whose reset properties keep their initial values shares
//!   the initial groups;
//! - elements styled alike (every `<p class=item>` in a list) share groups
//!   through a small per-thread [sharing cache](purge_sharing_cache); and
//! - an element's computed style shares every group whose values computing
//!   did not change with its specified style.
//!
//! Writing a value ([`StyleValues::set`]) copies only its group, and only
//! when the group is shared and the value actually changes. Values are
//! compared with `PartialEq`, so sharing never changes what a style reads:
//! a dump of a shared style is byte-for-byte the dump of an unshared one.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use rustic_css::{PropertyId, PropertyValue};

/// Longhands per shared group. Smaller groups share more often and cost
/// more pointers per style; 16 keeps the pointer table at 14 entries for
/// the 214 longhands while an element that changes one reset longhand
/// holds one group of its own rather than all of them.
pub const GROUP_LEN: usize = 16;

/// Entries per group in the per-thread sharing cache.
const CACHE_WAYS: usize = 4;

/// Where each longhand lives: its group and the index within it.
struct Layout {
    /// `(group, offset)` by `property as usize`.
    slots: Vec<(u16, u16)>,
    /// The longhands of each group, in storage order.
    groups: Vec<Vec<PropertyId>>,
}

fn layout() -> &'static Layout {
    static LAYOUT: OnceLock<Layout> = OnceLock::new();
    LAYOUT.get_or_init(|| {
        let mut groups: Vec<Vec<PropertyId>> = Vec::new();
        for inherited in [true, false] {
            let members = PropertyId::ALL
                .iter()
                .copied()
                .filter(|p| p.inherited() == inherited);
            for property in members {
                match groups.last_mut() {
                    Some(group)
                        if group.len() < GROUP_LEN
                            && group.first().is_some_and(|p| p.inherited() == inherited) =>
                    {
                        group.push(property);
                    }
                    _ => groups.push(vec![property]),
                }
            }
        }
        let mut slots = vec![(u16::MAX, u16::MAX); PropertyId::ALL.len()];
        for (g, group) in groups.iter().enumerate() {
            for (o, &property) in group.iter().enumerate() {
                // Bounded: 214 longhands in at most 214 groups of 16.
                slots[property_index(property)] = (g as u16, o as u16);
            }
        }
        Layout { slots, groups }
    })
}

/// A longhand's index in [`PropertyId::ALL`]. The enum is declared in the
/// order of `ALL`, so its discriminant is the index (checked by a test).
pub(crate) fn property_index(property: PropertyId) -> usize {
    property as usize
}

type Group = Arc<[PropertyValue]>;

/// Every longhand's value of one style, in shared groups.
#[derive(Clone)]
pub(crate) struct StyleValues {
    groups: Box<[Group]>,
}

impl std::fmt::Debug for StyleValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl PartialEq for StyleValues {
    fn eq(&self, other: &Self) -> bool {
        self.groups
            .iter()
            .zip(other.groups.iter())
            .all(|(a, b)| Arc::ptr_eq(a, b) || a[..] == b[..])
    }
}

impl StyleValues {
    /// Store `values`, given in [`PropertyId::ALL`] order, sharing every
    /// group equal to the same group of one of `candidates` (tried in
    /// order), of the initial values, or of a recently built style on this
    /// thread.
    ///
    /// # Panics
    ///
    /// If `values` does not hold one value per longhand.
    pub fn from_values(values: Vec<PropertyValue>, candidates: &[&StyleValues]) -> Self {
        assert_eq!(
            values.len(),
            PropertyId::ALL.len(),
            "one value per longhand"
        );
        let layout = layout();
        let mut values: Vec<Option<PropertyValue>> = values.into_iter().map(Some).collect();
        let initial = initial_values();
        let groups = layout
            .groups
            .iter()
            .enumerate()
            .map(|(g, members)| {
                let group: Vec<PropertyValue> = members
                    .iter()
                    .map(|&p| {
                        values[property_index(p)]
                            .take()
                            .expect("each longhand once")
                    })
                    .collect();
                share_group(g, group, candidates, &initial)
            })
            .collect();
        Self { groups }
    }

    /// The initial value of every longhand (shared by every caller).
    pub fn initial() -> Self {
        initial_values()
    }

    /// The value of `property`.
    pub fn get(&self, property: PropertyId) -> &PropertyValue {
        let (group, offset) = layout().slots[property_index(property)];
        &self.groups[usize::from(group)][usize::from(offset)]
    }

    /// Replace the value of `property`, copying its group first when it is
    /// shared. Writing an equal value changes nothing and keeps the group
    /// shared.
    pub fn set(&mut self, property: PropertyId, value: PropertyValue) {
        let (group, offset) = layout().slots[property_index(property)];
        let (group, offset) = (usize::from(group), usize::from(offset));
        if self.groups[group][offset] == value {
            return;
        }
        let shared = &mut self.groups[group];
        if let Some(values) = Arc::get_mut(shared) {
            values[offset] = value;
            return;
        }
        let mut copy = shared.to_vec();
        copy[offset] = value;
        *shared = copy.into();
    }

    /// Every value in [`PropertyId::ALL`] order.
    pub fn iter(&self) -> impl Iterator<Item = &PropertyValue> + '_ {
        PropertyId::ALL.iter().map(|&p| self.get(p))
    }

    /// Add this style's groups to `memory`, counting each shared group
    /// once (by identity) across everything added to it.
    pub(crate) fn account(
        &self,
        memory: &mut StyleMemory,
        seen: &mut std::collections::HashSet<usize>,
    ) {
        memory.unshared_bytes += PropertyId::ALL.len() * size_of::<PropertyValue>();
        memory.held_bytes += self.groups.len() * size_of::<Group>();
        memory.groups += self.groups.len();
        for group in self.groups.iter() {
            if seen.insert(Arc::as_ptr(group).cast::<()>() as usize) {
                memory.distinct_groups += 1;
                memory.held_bytes += group.len() * size_of::<PropertyValue>()
                    // An `Arc`'s two reference counts.
                    + 2 * size_of::<usize>();
            }
        }
    }
}

/// What the styles given to [`crate::style_memory`] hold in longhand values.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StyleMemory {
    /// Bytes the values would take stored flat, one full array per style.
    pub unshared_bytes: usize,
    /// Bytes held: each style's group pointers, plus each distinct group
    /// once.
    pub held_bytes: usize,
    /// Group pointers across all styles.
    pub groups: usize,
    /// Distinct groups among them.
    pub distinct_groups: usize,
}

/// The longhand storage `styles` hold: their specified, computed and
/// pseudo-element styles, each shared value group counted once.
pub fn style_memory<'a>(styles: impl IntoIterator<Item = &'a crate::ElementStyle>) -> StyleMemory {
    let mut memory = StyleMemory::default();
    let mut seen = std::collections::HashSet::new();
    for style in styles {
        style.specified.values.account(&mut memory, &mut seen);
        let computed = [Some(&style.computed), style.before(), style.after()];
        for computed in computed.into_iter().flatten() {
            computed.values.account(&mut memory, &mut seen);
        }
    }
    memory
}

/// Bumped by [`purge_sharing_cache`]; each thread's cache empties itself
/// when it sees a newer value.
static PURGE_EPOCH: AtomicU64 = AtomicU64::new(0);

struct SharingCache {
    epoch: u64,
    /// Most recently used first, per group.
    ways: Vec<Vec<Group>>,
    initial: Option<StyleValues>,
}

thread_local! {
    static CACHE: RefCell<SharingCache> = const {
        RefCell::new(SharingCache {
            epoch: 0,
            ways: Vec::new(),
            initial: None,
        })
    };
}

fn with_cache<T>(f: impl FnOnce(&mut SharingCache) -> T) -> Option<T> {
    CACHE
        .try_with(|cache| {
            let mut cache = cache.borrow_mut();
            let epoch = PURGE_EPOCH.load(Ordering::Acquire);
            if cache.epoch != epoch {
                cache.epoch = epoch;
                cache.ways.clear();
                cache.ways.shrink_to_fit();
            }
            f(&mut cache)
        })
        .ok()
}

/// The shared initial values of this thread (built once per thread).
fn initial_values() -> StyleValues {
    if let Some(Some(initial)) = with_cache(|cache| cache.initial.clone()) {
        return initial;
    }
    let layout = layout();
    let all: Vec<PropertyValue> = PropertyId::ALL.iter().map(|p| p.initial_value()).collect();
    let groups = layout
        .groups
        .iter()
        .map(|members| {
            members
                .iter()
                .map(|&p| all[property_index(p)].clone())
                .collect::<Vec<_>>()
                .into()
        })
        .collect();
    let initial = StyleValues { groups };
    with_cache(|cache| cache.initial = Some(initial.clone()));
    initial
}

fn share_group(
    index: usize,
    group: Vec<PropertyValue>,
    candidates: &[&StyleValues],
    initial: &StyleValues,
) -> Group {
    for candidate in candidates.iter().copied().chain([initial]) {
        if let Some(shared) = candidate.groups.get(index) {
            if shared[..] == group[..] {
                return Arc::clone(shared);
            }
        }
    }
    let mut group = Some(group);
    let found = with_cache(|cache| {
        let group = group.take().expect("taken once");
        if cache.ways.len() <= index {
            cache.ways.resize_with(index + 1, Vec::new);
        }
        let ways = &mut cache.ways[index];
        if let Some(at) = ways.iter().position(|shared| shared[..] == group[..]) {
            let shared = ways.remove(at);
            ways.insert(0, Arc::clone(&shared));
            return shared;
        }
        let made: Group = group.into();
        ways.insert(0, Arc::clone(&made));
        ways.truncate(CACHE_WAYS);
        made
    });
    // Without the cache (this thread's locals are being destroyed) the
    // group is stored unshared.
    found.unwrap_or_else(|| group.take().expect("not taken").into())
}

/// Empty every thread's style sharing cache (memory pressure, ADR 0119).
/// Threads drop their cached groups the next time they style an element;
/// the calling thread drops its own now. Styles keep the groups they hold.
pub fn purge_sharing_cache() {
    PURGE_EPOCH.fetch_add(1, Ordering::AcqRel);
    let _ = with_cache(|_| ());
}

/// Groups the calling thread's sharing cache holds (for tests and reports).
pub fn sharing_cache_len() -> usize {
    with_cache(|cache| cache.ways.iter().map(Vec::len).sum()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discriminants_are_indexes_in_all() {
        for (i, &p) in PropertyId::ALL.iter().enumerate() {
            assert_eq!(property_index(p), i, "{}", p.name());
        }
    }

    #[test]
    fn layout_places_every_longhand_once_and_groups_by_inheritance() {
        let layout = layout();
        let mut seen = vec![false; PropertyId::ALL.len()];
        for group in &layout.groups {
            assert!(!group.is_empty() && group.len() <= GROUP_LEN);
            let inherited = group[0].inherited();
            assert!(group.iter().all(|p| p.inherited() == inherited));
            for &p in group {
                assert!(!std::mem::replace(&mut seen[property_index(p)], true));
            }
        }
        assert!(seen.into_iter().all(|s| s));
    }

    #[test]
    fn values_round_trip_and_equal_groups_are_shared() {
        let all: Vec<PropertyValue> = PropertyId::ALL.iter().map(|p| p.initial_value()).collect();
        let a = StyleValues::from_values(all.clone(), &[]);
        let initial = StyleValues::initial();
        for (&p, value) in PropertyId::ALL.iter().zip(a.iter()) {
            assert_eq!(value, &p.initial_value());
        }
        for (x, y) in a.groups.iter().zip(initial.groups.iter()) {
            assert!(Arc::ptr_eq(x, y), "initial groups are shared");
        }
    }

    #[test]
    fn set_copies_only_the_written_group_and_equal_writes_keep_sharing() {
        let base = StyleValues::initial();
        let mut copy = base.clone();
        copy.set(PropertyId::Display, PropertyId::Display.initial_value());
        assert!(
            copy.groups
                .iter()
                .zip(base.groups.iter())
                .all(|(a, b)| Arc::ptr_eq(a, b))
        );
        copy.set(PropertyId::MarginTop, PropertyValue::Number(7.0));
        let unshared = copy
            .groups
            .iter()
            .zip(base.groups.iter())
            .filter(|(a, b)| !Arc::ptr_eq(a, b))
            .count();
        assert_eq!(unshared, 1);
        assert_eq!(copy.get(PropertyId::MarginTop), &PropertyValue::Number(7.0));
        assert_eq!(
            base.get(PropertyId::MarginTop),
            &PropertyId::MarginTop.initial_value()
        );
        assert_ne!(copy, base);
    }

    #[test]
    fn similar_styles_share_through_the_cache_and_purge_empties_it() {
        let mut values: Vec<PropertyValue> =
            PropertyId::ALL.iter().map(|p| p.initial_value()).collect();
        values[property_index(PropertyId::MarginTop)] = PropertyValue::Number(3.0);
        let a = StyleValues::from_values(values.clone(), &[]);
        let b = StyleValues::from_values(values, &[]);
        assert!(
            a.groups
                .iter()
                .zip(b.groups.iter())
                .all(|(x, y)| Arc::ptr_eq(x, y))
        );
        assert!(sharing_cache_len() > 0);
        purge_sharing_cache();
        assert_eq!(sharing_cache_len(), 0);
        // Styles keep what they hold.
        assert_eq!(a.get(PropertyId::MarginTop), &PropertyValue::Number(3.0));
    }
}
