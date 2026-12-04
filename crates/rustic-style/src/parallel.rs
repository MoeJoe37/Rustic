//! Parallel style resolution, ancestor Bloom filtering and style-sharing cache
//! (`perf.style`, PERF-06).
//!
//! Three orthogonal accelerators compose without changing observable CSS
//! semantics:
//!
//! 1. [`AncestorBloomFilter`] maintains a compact 256-bit counting Bloom
//!    filter of ASCII-folded tag, ID and class hashes along the element's
//!    ancestor chain so descendant and child selectors whose required
//!    ancestor simple selectors cannot be present reject in O(1) with zero
//!    false negatives.
//! 2. [`StyleMatchCache`] caches shared [`ElementStyle`] entries under a
//!    bounded capacity ([`StyleCacheLimits`]) keyed by [`StyleShareKey`],
//!    recording hits, misses, evictions and stylesheet-mutation invalidations
//!    in [`StylePerfStats`].
//! 3. [`resolve_style_parallel`] partitions independent sibling subtrees at
//!    top-down levels across a bounded [`std::thread::scope`] worker pool
//!    ([`ParallelStyleConfig`]) and merges computed styles deterministically
//!    in flat-tree preorder, producing results identical to
//!    [`crate::style_tree`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use rustic_css::{
    Combinator, ComplexSelector, CssParser, Display, ElementState, PropertyId, PropertyValue,
    PseudoClass, PseudoElement, SelectorList, SimpleSelector,
};
use rustic_dom::{Document, DomError, NodeId, TopLayer};

use crate::cascade::CascadeCore;
use crate::matching::MatchCache;
use crate::sheet::parse_style_attribute_with_extras;
use crate::text::is_html_whitespace;
use crate::{
    Cascade, ComputeContext, ComputedStyle, ContainerInfo, ContainerSize, DomElement, ElementStyle,
    ElementView, MatchContext, StyleInputs, TreeContext, TreeScope, parse_style_attribute,
    resolve_declaration_urls, shadow_tree_context,
};

/// Upper bound on worker threads spawned by [`resolve_style_parallel`].
pub const MAX_STYLE_THREADS: usize = 64;

/// Default capacity for [`StyleCacheLimits::max_entries`].
pub const DEFAULT_STYLE_CACHE_ENTRIES: usize = 4096;

/// Default minimum subtree size for [`ParallelStyleConfig::min_subtree_nodes`].
pub const DEFAULT_MIN_SUBTREE_NODES: usize = 32;

const BLOOM_BITS: usize = 256;
const TAG_DOMAIN: u64 = 0x5441_475f_4841_5348;
const ID_DOMAIN: u64 = 0x4944_5f5f_4841_5348;
const CLASS_DOMAIN: u64 = 0x434c_535f_4841_5348;
const FNV_OFFSET_1: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME_1: u64 = 0x0000_0100_0000_01b3;
const FNV_OFFSET_2: u64 = 0x8422_2325_cbf2_9ce4;
const FNV_PRIME_2: u64 = 0x0000_01b3_0000_0100;

#[inline]
fn fold_ascii_u16(unit: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
        unit + 32
    } else {
        unit
    }
}

/// Two independent 8-bit Bloom indices for an ASCII-folded UTF-16 token.
fn bloom_indices_units(domain: u64, units: &[u16]) -> (usize, usize) {
    let mut h1 = FNV_OFFSET_1 ^ domain;
    let mut h2 = FNV_OFFSET_2 ^ domain.rotate_left(17);
    for &unit in units {
        let folded = fold_ascii_u16(unit);
        let lo = (folded & 0xff) as u8;
        let hi = (folded >> 8) as u8;
        h1 ^= u64::from(lo);
        h1 = h1.wrapping_mul(FNV_PRIME_1);
        h1 ^= u64::from(hi);
        h1 = h1.wrapping_mul(FNV_PRIME_1);
        h2 ^= u64::from(hi);
        h2 = h2.wrapping_mul(FNV_PRIME_2);
        h2 ^= u64::from(lo);
        h2 = h2.wrapping_mul(FNV_PRIME_2);
    }
    h1 ^= h1 >> 33;
    h2 ^= h2 >> 29;
    let b1 = (h1 as usize) & (BLOOM_BITS - 1);
    let b2 = (h2 as usize) & (BLOOM_BITS - 1);
    (b1, b2)
}

/// Two independent 8-bit Bloom indices for an ASCII-folded UTF-8 string,
/// encoded as UTF-16 code units so they match [`bloom_indices_units`] identically.
fn bloom_indices_str(domain: u64, text: &str) -> (usize, usize) {
    let mut h1 = FNV_OFFSET_1 ^ domain;
    let mut h2 = FNV_OFFSET_2 ^ domain.rotate_left(17);
    for unit in text.encode_utf16() {
        let folded = fold_ascii_u16(unit);
        let lo = (folded & 0xff) as u8;
        let hi = (folded >> 8) as u8;
        h1 ^= u64::from(lo);
        h1 = h1.wrapping_mul(FNV_PRIME_1);
        h1 ^= u64::from(hi);
        h1 = h1.wrapping_mul(FNV_PRIME_1);
        h2 ^= u64::from(hi);
        h2 = h2.wrapping_mul(FNV_PRIME_2);
        h2 ^= u64::from(lo);
        h2 = h2.wrapping_mul(FNV_PRIME_2);
    }
    h1 ^= h1 >> 33;
    h2 ^= h2 >> 29;
    let b1 = (h1 as usize) & (BLOOM_BITS - 1);
    let b2 = (h2 as usize) & (BLOOM_BITS - 1);
    (b1, b2)
}

/// Compact 256-bit counting Bloom filter tracking ancestor tags, IDs and
/// classes along a DOM walk.
///
/// Counters saturate at `u8::MAX` and saturated counters are never
/// decremented on pop, guaranteeing **zero false negatives** regardless of
/// tree depth or hash collisions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AncestorBloomFilter {
    bits: [u64; 4],
    counts: [u8; BLOOM_BITS],
    depth: usize,
}

impl Default for AncestorBloomFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl AncestorBloomFilter {
    /// An empty filter representing no ancestors.
    pub fn new() -> Self {
        Self {
            bits: [0; 4],
            counts: [0; BLOOM_BITS],
            depth: 0,
        }
    }

    /// Clear every counter and bit.
    pub fn clear(&mut self) {
        self.bits = [0; 4];
        self.counts = [0; BLOOM_BITS];
        self.depth = 0;
    }

    /// Number of ancestor elements currently pushed into the filter.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Raw 256-bit occupancy summary mask (four 64-bit words).
    pub fn bitmask(&self) -> [u64; 4] {
        self.bits
    }

    #[inline]
    fn inc_bit(&mut self, index: usize) {
        let count = &mut self.counts[index];
        *count = count.saturating_add(1);
        self.bits[index / 64] |= 1u64 << (index % 64);
    }

    #[inline]
    fn dec_bit(&mut self, index: usize) {
        let count = &mut self.counts[index];
        // Saturated counters stay pinned so a pop can never create a false negative.
        if *count > 0 && *count < u8::MAX {
            *count -= 1;
            if *count == 0 {
                self.bits[index / 64] &= !(1u64 << (index % 64));
            }
        }
    }

    #[inline]
    fn has_bits(&self, b1: usize, b2: usize) -> bool {
        let m1 = 1u64 << (b1 % 64);
        let m2 = 1u64 << (b2 % 64);
        (self.bits[b1 / 64] & m1) != 0 && (self.bits[b2 / 64] & m2) != 0
    }

    /// Insert a tag local name hash into the filter.
    pub fn push_tag(&mut self, tag: &str) {
        let (b1, b2) = bloom_indices_str(TAG_DOMAIN, tag);
        self.inc_bit(b1);
        self.inc_bit(b2);
    }

    /// Remove a previously inserted tag local name hash.
    pub fn pop_tag(&mut self, tag: &str) {
        let (b1, b2) = bloom_indices_str(TAG_DOMAIN, tag);
        self.dec_bit(b1);
        self.dec_bit(b2);
    }

    /// Insert an ID string hash into the filter.
    pub fn push_id(&mut self, id: &str) {
        let (b1, b2) = bloom_indices_str(ID_DOMAIN, id);
        self.inc_bit(b1);
        self.inc_bit(b2);
    }

    /// Remove a previously inserted ID string hash.
    pub fn pop_id(&mut self, id: &str) {
        let (b1, b2) = bloom_indices_str(ID_DOMAIN, id);
        self.dec_bit(b1);
        self.dec_bit(b2);
    }

    /// Insert a UTF-16 ID value hash into the filter.
    pub fn push_id_units(&mut self, id: &[u16]) {
        let (b1, b2) = bloom_indices_units(ID_DOMAIN, id);
        self.inc_bit(b1);
        self.inc_bit(b2);
    }

    /// Remove a previously inserted UTF-16 ID value hash.
    pub fn pop_id_units(&mut self, id: &[u16]) {
        let (b1, b2) = bloom_indices_units(ID_DOMAIN, id);
        self.dec_bit(b1);
        self.dec_bit(b2);
    }

    /// Insert a class token hash into the filter.
    pub fn push_class(&mut self, class: &str) {
        let (b1, b2) = bloom_indices_str(CLASS_DOMAIN, class);
        self.inc_bit(b1);
        self.inc_bit(b2);
    }

    /// Remove a previously inserted class token hash.
    pub fn pop_class(&mut self, class: &str) {
        let (b1, b2) = bloom_indices_str(CLASS_DOMAIN, class);
        self.dec_bit(b1);
        self.dec_bit(b2);
    }

    /// Insert a UTF-16 class token hash into the filter.
    pub fn push_class_units(&mut self, class: &[u16]) {
        let (b1, b2) = bloom_indices_units(CLASS_DOMAIN, class);
        self.inc_bit(b1);
        self.inc_bit(b2);
    }

    /// Remove a previously inserted UTF-16 class token hash.
    pub fn pop_class_units(&mut self, class: &[u16]) {
        let (b1, b2) = bloom_indices_units(CLASS_DOMAIN, class);
        self.dec_bit(b1);
        self.dec_bit(b2);
    }

    /// Push `element`'s tag name, `id` attribute and whitespace-separated
    /// `class` tokens onto the ancestor filter.
    pub fn push_element<E: ElementView>(&mut self, element: E) {
        self.push_tag(element.local_name());
        for attr in element.attributes() {
            if attr.namespace.is_some() {
                continue;
            }
            if attr.local == "id" {
                self.push_id_units(attr.value);
            } else if attr.local == "class" {
                for token in attr.value.split(|&u| is_html_whitespace(u)) {
                    if !token.is_empty() {
                        self.push_class_units(token);
                    }
                }
            }
        }
        self.depth = self.depth.saturating_add(1);
    }

    /// Pop `element`'s tag name, `id` attribute and whitespace-separated
    /// `class` tokens from the ancestor filter.
    pub fn pop_element<E: ElementView>(&mut self, element: E) {
        self.pop_tag(element.local_name());
        for attr in element.attributes() {
            if attr.namespace.is_some() {
                continue;
            }
            if attr.local == "id" {
                self.pop_id_units(attr.value);
            } else if attr.local == "class" {
                for token in attr.value.split(|&u| is_html_whitespace(u)) {
                    if !token.is_empty() {
                        self.pop_class_units(token);
                    }
                }
            }
        }
        self.depth = self.depth.saturating_sub(1);
    }

    /// Build a filter containing every strict ancestor element of `element`.
    pub fn from_ancestors<E: ElementView>(element: E) -> Self {
        let mut filter = Self::new();
        let mut current = element.parent_element();
        while let Some(ancestor) = current {
            filter.push_element(ancestor);
            current = ancestor.parent_element();
        }
        filter
    }

    /// Whether an ancestor with tag `tag` might exist in the filter.
    #[inline]
    pub fn might_contain_tag(&self, tag: &str) -> bool {
        let (b1, b2) = bloom_indices_str(TAG_DOMAIN, tag);
        self.has_bits(b1, b2)
    }

    /// Whether an ancestor with ID `id` might exist in the filter.
    #[inline]
    pub fn might_contain_id(&self, id: &str) -> bool {
        let (b1, b2) = bloom_indices_str(ID_DOMAIN, id);
        self.has_bits(b1, b2)
    }

    /// Whether an ancestor with class `class` might exist in the filter.
    #[inline]
    pub fn might_contain_class(&self, class: &str) -> bool {
        let (b1, b2) = bloom_indices_str(CLASS_DOMAIN, class);
        self.has_bits(b1, b2)
    }

    /// Fast O(1) ancestor rejection for `selector`.
    ///
    /// Returns `false` only when at least one required ancestor compound
    /// (reached via a child `>` or descendant ` ` combinator) demands a tag,
    /// ID or class that is provably absent from this filter. Never returns
    /// `false` for a selector that could match an element whose strict
    /// ancestors are recorded in `self`.
    pub fn might_match_ancestors(&self, selector: &ComplexSelector) -> bool {
        let compounds = selector.compounds();
        if compounds.len() <= 1 {
            return true;
        }
        let combinators = selector.combinators();
        // Walk right-to-left from the subject compound (`compounds.len() - 1`).
        // Crossing `>` or ` ` lands on a guaranteed ancestor of the subject
        // (even after any number of sibling combinators, because siblings share
        // the same parent). Crossing `+` or `~` lands on a sibling, not an
        // ancestor, so we do not test that compound against the ancestor filter.
        let mut idx = compounds.len() - 1;
        while idx > 0 {
            let comb = combinators[idx - 1];
            idx -= 1;
            if matches!(comb, Combinator::Child | Combinator::Descendant) {
                if self.depth == 0 {
                    return false;
                }
                for simple in compounds[idx].simple_selectors() {
                    match simple {
                        SimpleSelector::Type { local, .. } if !self.might_contain_tag(local) => {
                            return false;
                        }
                        SimpleSelector::Id(id) if !self.might_contain_id(id) => {
                            return false;
                        }
                        SimpleSelector::Class(class) if !self.might_contain_class(class) => {
                            return false;
                        }
                        _ => {}
                    }
                }
            }
        }
        true
    }
}

/// Capacity bounds for [`StyleMatchCache`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StyleCacheLimits {
    /// Maximum number of retained shared-style entries.
    pub max_entries: usize,
}

impl Default for StyleCacheLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_STYLE_CACHE_ENTRIES,
        }
    }
}

impl StyleCacheLimits {
    /// Return limits with `max_entries` replaced.
    #[must_use]
    pub const fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }
}

/// Counters measuring cache reuse, Bloom rejection and parallel execution.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StylePerfStats {
    /// Shared-style cache hits.
    pub hits: u64,
    /// Shared-style cache misses.
    pub misses: u64,
    /// Cache entries evicted to stay within [`StyleCacheLimits::max_entries`].
    pub evictions: u64,
    /// Full cache invalidations triggered by stylesheet mutations.
    pub invalidations: u64,
    /// Complex selectors fast-rejected by [`AncestorBloomFilter`].
    pub bloom_rejections: u64,
    /// Total elements styled during resolution.
    pub elements_styled: u64,
    /// Number of threads participating in style resolution (`1` for sequential).
    pub threads_used: usize,
}

impl StylePerfStats {
    /// Fold another worker's counters into `self` with saturating arithmetic.
    pub fn merge(&mut self, other: &Self) {
        self.hits = self.hits.saturating_add(other.hits);
        self.misses = self.misses.saturating_add(other.misses);
        self.evictions = self.evictions.saturating_add(other.evictions);
        self.invalidations = self.invalidations.saturating_add(other.invalidations);
        self.bloom_rejections = self.bloom_rejections.saturating_add(other.bloom_rejections);
        self.elements_styled = self.elements_styled.saturating_add(other.elements_styled);
        self.threads_used = self.threads_used.max(other.threads_used);
    }
}

/// Element sharing key for [`StyleMatchCache`].
///
/// Captures tag, ID, sorted classes, attribute fingerprint, pseudo-state mask,
/// parent computed-style hash and tree/ancestor context so two elements with
/// equal keys in a shareable cascade resolve identical styles.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct StyleShareKey {
    /// Element local tag name.
    pub tag: String,
    /// Optional `id` attribute value.
    pub id: Option<String>,
    /// Sorted class tokens from the `class` attribute.
    pub sorted_classes: Vec<String>,
    /// Deterministic 64-bit fingerprint of all attributes (names, namespaces,
    /// values and count).
    pub attr_fingerprint: u64,
    /// Bitmask of element user-action / top-layer pseudo-states.
    pub pseudo_state: u64,
    /// Deterministic 64-bit hash of the parent's computed style.
    pub parent_style_hash: u64,
    /// Optional XML/HTML element namespace URL.
    pub namespace: Option<String>,
    /// Deterministic hash of the element's ancestor chain signature.
    pub ancestor_chain_hash: u64,
    /// Tree scope context identifier.
    pub tree_context: u64,
    /// Whether this element is the root element.
    pub is_root: bool,
}

impl StyleShareKey {
    /// Construct a sharing key from the primary style-sharing tuple.
    pub fn new(
        tag: impl Into<String>,
        id: Option<String>,
        mut sorted_classes: Vec<String>,
        attr_fingerprint: u64,
        pseudo_state: u64,
        parent_style_hash: u64,
    ) -> Self {
        sorted_classes.sort();
        Self {
            tag: tag.into(),
            id,
            sorted_classes,
            attr_fingerprint,
            pseudo_state,
            parent_style_hash,
            namespace: None,
            ancestor_chain_hash: 0,
            tree_context: TreeContext::DOCUMENT.0,
            is_root: false,
        }
    }

    /// Build a complete sharing key from a DOM element and its styling context.
    pub fn from_element<E: ElementView>(
        element: E,
        parent_style_hash: u64,
        ancestor_chain_hash: u64,
        tree_context: TreeContext,
        is_root: bool,
    ) -> Self {
        let mut id = None;
        let mut sorted_classes = Vec::new();
        let mut attrs: Vec<(Option<&str>, &str, &[u16])> = Vec::new();
        for attr in element.attributes() {
            if attr.namespace.is_none() {
                if attr.local == "id" {
                    id = Some(String::from_utf16_lossy(attr.value));
                } else if attr.local == "class" {
                    for token in attr.value.split(|&u| is_html_whitespace(u)) {
                        if !token.is_empty() {
                            sorted_classes.push(String::from_utf16_lossy(token));
                        }
                    }
                }
            }
            attrs.push((attr.namespace, attr.local, attr.value));
        }
        sorted_classes.sort();
        attrs.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        let attr_fingerprint = hash_attributes(&attrs);
        let pseudo_state = element_pseudo_state(element);
        Self {
            tag: element.local_name().to_owned(),
            id,
            sorted_classes,
            attr_fingerprint,
            pseudo_state,
            parent_style_hash,
            namespace: element.namespace().map(str::to_owned),
            ancestor_chain_hash,
            tree_context: tree_context.0,
            is_root,
        }
    }
}

/// Bounded shared selector-matching and computed-style cache.
///
/// Maps [`StyleShareKey`] to a dense shared-style slot index (`usize`) inside
/// a fixed-ceiling table (`len() <= limits.max_entries`). Eviction is
/// deterministic FIFO so peak memory and results are reproducible.
#[derive(Clone, Debug)]
pub struct StyleMatchCache {
    limits: StyleCacheLimits,
    generation: u64,
    entries: HashMap<StyleShareKey, usize>,
    styles: Vec<Option<ElementStyle>>,
    free_slots: Vec<usize>,
    order: VecDeque<StyleShareKey>,
    stats: StylePerfStats,
}

impl Default for StyleMatchCache {
    fn default() -> Self {
        Self::new(StyleCacheLimits::default())
    }
}

impl StyleMatchCache {
    /// Create an empty cache bounded by `limits`.
    pub fn new(limits: StyleCacheLimits) -> Self {
        Self {
            limits,
            generation: 0,
            entries: HashMap::new(),
            styles: Vec::new(),
            free_slots: Vec::new(),
            order: VecDeque::new(),
            stats: StylePerfStats::default(),
        }
    }

    /// Configured capacity bounds.
    pub fn limits(&self) -> StyleCacheLimits {
        self.limits
    }

    /// Current number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Maximum number of entries allowed by [`StyleCacheLimits::max_entries`].
    pub fn capacity(&self) -> usize {
        self.limits.max_entries
    }

    /// Monotonic invalidation generation counter.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Recorded cache hit, miss, eviction and invalidation metrics.
    pub fn stats(&self) -> StylePerfStats {
        self.stats
    }

    /// Look up the shared-style index for `key`, updating hit/miss counters.
    pub fn get(&mut self, key: &StyleShareKey) -> Option<usize> {
        if let Some(&slot) = self.entries.get(key) {
            self.stats.hits = self.stats.hits.saturating_add(1);
            Some(slot)
        } else {
            self.stats.misses = self.stats.misses.saturating_add(1);
            None
        }
    }

    /// Look up the cached [`ElementStyle`] for `key`, updating hit/miss counters.
    pub fn get_style(&mut self, key: &StyleShareKey) -> Option<&ElementStyle> {
        let slot = self.get(key)?;
        self.styles.get(slot).and_then(Option::as_ref)
    }

    /// Retrieve the stored [`ElementStyle`] for a slot index returned by
    /// [`Self::get`] or [`Self::insert`].
    pub fn style_at(&self, index: usize) -> Option<&ElementStyle> {
        self.styles.get(index).and_then(Option::as_ref)
    }

    /// Insert or replace `style` under `key`, evicting the oldest entry when
    /// at [`StyleCacheLimits::max_entries`]. Returns `None` if `max_entries == 0`.
    pub fn insert(&mut self, key: StyleShareKey, style: ElementStyle) -> Option<usize> {
        if self.limits.max_entries == 0 {
            return None;
        }
        if let Some(&slot) = self.entries.get(&key) {
            self.styles[slot] = Some(style);
            return Some(slot);
        }
        while self.entries.len() >= self.limits.max_entries {
            let Some(evicted_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted_slot) = self.entries.remove(&evicted_key) {
                self.styles[evicted_slot] = None;
                self.free_slots.push(evicted_slot);
                self.stats.evictions = self.stats.evictions.saturating_add(1);
            }
        }
        let slot = if let Some(reused) = self.free_slots.pop() {
            self.styles[reused] = Some(style);
            reused
        } else {
            let next = self.styles.len();
            self.styles.push(Some(style));
            next
        };
        self.order.push_back(key.clone());
        self.entries.insert(key, slot);
        Some(slot)
    }

    /// Invalidate all cached entries (for example after a stylesheet mutation).
    pub fn invalidate(&mut self) {
        self.entries.clear();
        self.styles.clear();
        self.free_slots.clear();
        self.order.clear();
        self.generation = self.generation.saturating_add(1);
        self.stats.invalidations = self.stats.invalidations.saturating_add(1);
    }
}

/// Configuration for [`resolve_style_parallel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParallelStyleConfig {
    /// Maximum worker threads (clamped to `1..=MAX_STYLE_THREADS`).
    pub max_threads: usize,
    /// Minimum total nodes in the parallel frontier before dispatching worker
    /// threads.
    pub min_subtree_nodes: usize,
    /// Per-worker bounded [`StyleMatchCache`] limits.
    pub cache_limits: StyleCacheLimits,
}

impl Default for ParallelStyleConfig {
    fn default() -> Self {
        Self {
            max_threads: 4,
            min_subtree_nodes: DEFAULT_MIN_SUBTREE_NODES,
            cache_limits: StyleCacheLimits::default(),
        }
    }
}

impl ParallelStyleConfig {
    /// Return a configuration with `max_threads` replaced.
    #[must_use]
    pub const fn with_max_threads(mut self, max_threads: usize) -> Self {
        self.max_threads = max_threads;
        self
    }

    /// Return a configuration with `min_subtree_nodes` replaced.
    #[must_use]
    pub const fn with_min_subtree_nodes(mut self, min_subtree_nodes: usize) -> Self {
        self.min_subtree_nodes = min_subtree_nodes;
        self
    }

    /// Return a configuration with `cache_limits` replaced.
    #[must_use]
    pub const fn with_cache_limits(mut self, cache_limits: StyleCacheLimits) -> Self {
        self.cache_limits = cache_limits;
        self
    }

    fn effective_threads(self) -> usize {
        self.max_threads.clamp(1, MAX_STYLE_THREADS)
    }
}

/// Output of [`resolve_style_parallel`]: flat-tree styles plus telemetry.
#[derive(Clone, Debug, PartialEq)]
pub struct ParallelStyleResult {
    /// Resolved element styles in exact flat-tree preorder, matching
    /// [`crate::style_tree`].
    pub styles: Vec<ElementStyle>,
    /// Aggregated cache, Bloom-filter and threading statistics.
    pub stats: StylePerfStats,
}

/// One element in the flat-tree preorder table.
#[derive(Clone, Copy, Debug)]
struct FlatElement {
    id: NodeId,
    depth: usize,
    parent_idx: Option<usize>,
    subtree_end: usize,
    scope_context: TreeContext,
    scope_host: Option<NodeId>,
    scope_depth: u32,
}

/// Send+Sync extraction of [`MatchContext`] for worker threads.
#[derive(Clone, Copy, Debug)]
struct MatchConfig {
    html_document: bool,
    quirks: bool,
    scope_id: Option<NodeId>,
}

impl MatchConfig {
    fn into_context<'a>(self, document: &'a Document) -> MatchContext<DomElement<'a>> {
        MatchContext {
            html_document: self.html_document,
            quirks: self.quirks,
            scope: self.scope_id.and_then(|id| DomElement::new(document, id)),
        }
    }
}

/// Read-only bundle passed to every worker thread inside `std::thread::scope`.
struct WorkerContext<'a> {
    document: &'a Document,
    nodes: &'a [FlatElement],
    prefix_styles: &'a [Option<ElementStyle>],
    prefix_parent_hashes: &'a [u64],
    prefix_ancestor_hashes: &'a [u64],
    root_style: &'a ComputedStyle,
    cascade: &'a CascadeCore,
    parser: &'a CssParser,
    match_config: MatchConfig,
    compute: &'a ComputeContext,
    sizes: &'a HashMap<NodeId, ContainerSize>,
    blocked_inline: &'a HashSet<NodeId>,
    bloom_enabled: bool,
    can_share: bool,
    container_queries: bool,
    cache_limits: StyleCacheLimits,
}

/// Resolve styles for every element in the flat tree rooted at `root` using
/// [`AncestorBloomFilter`], [`StyleMatchCache`] and bounded top-down subtree
/// parallelism across [`std::thread::scope`].
///
/// The returned `styles` vector matches [`crate::style_tree`] identically in
/// element order, specified styles, computed styles, inline diagnostics and
/// generated `::before`/`::after` pseudo-elements.
pub fn resolve_style_parallel<'a>(
    document: &'a Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
    config: &ParallelStyleConfig,
) -> Result<ParallelStyleResult, DomError> {
    resolve_style_parallel_with_sizes(
        document,
        root,
        cascade,
        parser,
        cx,
        compute,
        &HashMap::new(),
        config,
    )
}

/// [`resolve_style_parallel`] with explicit container sizes for `@container`
/// size queries, matching [`crate::style_tree_with_sizes`].
#[allow(
    clippy::too_many_arguments,
    reason = "parallel style resolution inputs mirror style_tree_with_sizes plus config"
)]
pub fn resolve_style_parallel_with_sizes<'a>(
    document: &'a Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
    sizes: &HashMap<NodeId, ContainerSize>,
    config: &ParallelStyleConfig,
) -> Result<ParallelStyleResult, DomError> {
    let nodes = collect_flat_elements(document, root)?;
    let n = nodes.len();
    if n == 0 {
        return Ok(ParallelStyleResult {
            styles: Vec::new(),
            stats: StylePerfStats {
                threads_used: 1,
                ..StylePerfStats::default()
            },
        });
    }

    let blocked_inline = collect_blocked_inline(document, &nodes, cascade);
    let has_shadow_roots = document.has_shadow_roots();
    let bloom_enabled = !has_shadow_roots;
    let container_queries = cascade.has_container_queries();
    let can_share = !has_shadow_roots
        && !container_queries
        && cx.scope.is_none()
        && cascade_is_shareable(cascade);
    let match_config = MatchConfig {
        html_document: cx.html_document,
        quirks: cx.quirks,
        scope_id: cx.scope.map(|e| e.id()),
    };

    let mut styles: Vec<Option<ElementStyle>> = vec![None; n];
    let mut style_hashes: Vec<u64> = vec![0; n];
    let mut ancestor_hashes: Vec<u64> = vec![0; n];
    let mut stats = StylePerfStats {
        threads_used: 1,
        ..StylePerfStats::default()
    };

    let core = cascade.core();
    let main_cache = MatchCache::default();
    let mut share_cache = StyleMatchCache::new(config.cache_limits);

    // Style the root element first so `root_computed` (for `rem`/`rlh`) is
    // immutable and shared across every worker thread.
    let root_elem_style = style_single_element(
        document,
        &nodes,
        0,
        &styles,
        &style_hashes,
        &ancestor_hashes,
        None,
        core,
        parser,
        cx,
        compute,
        sizes,
        &blocked_inline,
        &main_cache,
        bloom_enabled.then(AncestorBloomFilter::new).as_ref(),
        can_share,
        container_queries,
        &mut share_cache,
        &mut stats,
    );
    style_hashes[0] = hash_computed_style(&root_elem_style.computed);
    ancestor_hashes[0] = hash_element_signature(document, nodes[0].id, 0);
    styles[0] = Some(root_elem_style);

    let max_threads = config.effective_threads();
    let mut frontier: Vec<usize> = direct_children(&nodes, 0);

    // Descend top-down on the main thread when a single dominant child holds
    // the bulk of the document (e.g. `<html> -> [<head>, <body>]`), exposing
    // the independent sibling subtrees underneath it for parallel dispatch.
    let mut descent_steps = 0usize;
    while max_threads > 1 && !frontier.is_empty() && descent_steps < 8 {
        let total_remaining: usize = frontier
            .iter()
            .map(|&idx| nodes[idx].subtree_end - idx)
            .sum();
        if total_remaining < config.min_subtree_nodes {
            break;
        }
        let largest_pos = frontier
            .iter()
            .enumerate()
            .max_by_key(|&(_, &idx)| nodes[idx].subtree_end - idx)
            .map(|(pos, _)| pos);
        let Some(largest_pos) = largest_pos else {
            break;
        };
        let largest_idx = frontier[largest_pos];
        let largest_size = nodes[largest_idx].subtree_end - largest_idx;
        // If we already have >= 2 substantial subtrees and no single subtree
        // dominates more than 75% of the remaining nodes, dispatch in parallel.
        if frontier.len() >= 2
            && largest_size.saturating_mul(4) <= total_remaining.saturating_mul(3)
        {
            break;
        }
        // Otherwise style the dominant node itself and replace it in the
        // frontier with its direct children so the next level can fan out.
        if nodes[largest_idx].subtree_end - largest_idx <= 1 {
            break;
        }
        let bloom = bloom_enabled.then(|| bloom_for_ancestors(document, &nodes, largest_idx));
        let root_ref = styles[0].as_ref().map(|s| &s.computed);
        let styled = style_single_element(
            document,
            &nodes,
            largest_idx,
            &styles,
            &style_hashes,
            &ancestor_hashes,
            root_ref,
            core,
            parser,
            cx,
            compute,
            sizes,
            &blocked_inline,
            &main_cache,
            bloom.as_ref(),
            can_share,
            container_queries,
            &mut share_cache,
            &mut stats,
        );
        let parent_anc = nodes[largest_idx]
            .parent_idx
            .map_or(0, |p| ancestor_hashes[p]);
        style_hashes[largest_idx] = hash_computed_style(&styled.computed);
        ancestor_hashes[largest_idx] =
            hash_element_signature(document, nodes[largest_idx].id, parent_anc);
        styles[largest_idx] = Some(styled);
        let children = direct_children(&nodes, largest_idx);
        frontier.splice(largest_pos..=largest_pos, children);
        descent_steps += 1;
    }

    let remaining_nodes: usize = frontier
        .iter()
        .map(|&idx| nodes[idx].subtree_end - idx)
        .sum();
    let worker_count =
        if max_threads > 1 && frontier.len() >= 2 && remaining_nodes >= config.min_subtree_nodes {
            max_threads.min(frontier.len())
        } else {
            1
        };

    // Fold main-thread cache counters before parallel workers run.
    stats.hits = stats.hits.saturating_add(share_cache.stats.hits);
    stats.misses = stats.misses.saturating_add(share_cache.stats.misses);
    stats.evictions = stats.evictions.saturating_add(share_cache.stats.evictions);

    let root_style = styles[0]
        .as_ref()
        .map(|s| &s.computed)
        .expect("root element was styled");

    let worker_ctx = WorkerContext {
        document,
        nodes: &nodes,
        prefix_styles: &styles,
        prefix_parent_hashes: &style_hashes,
        prefix_ancestor_hashes: &ancestor_hashes,
        root_style,
        cascade: core,
        parser,
        match_config,
        compute,
        sizes,
        blocked_inline: &blocked_inline,
        bloom_enabled,
        can_share,
        container_queries,
        cache_limits: config.cache_limits,
    };

    if worker_count <= 1 {
        let (batch_styles, batch_stats) = run_worker_subtrees(&worker_ctx, &frontier);
        for (idx, styled) in batch_styles {
            styles[idx] = Some(styled);
        }
        stats.merge(&batch_stats);
        stats.threads_used = 1;
    } else {
        // Greedy longest-processing-time-first bin packing across workers
        // preserves deterministic assignment while balancing skewed subtrees.
        let mut sorted_subtrees = frontier;
        sorted_subtrees.sort_by(|&a, &b| {
            let size_a = nodes[a].subtree_end - a;
            let size_b = nodes[b].subtree_end - b;
            size_b.cmp(&size_a).then_with(|| a.cmp(&b))
        });
        let mut buckets: Vec<(usize, Vec<usize>)> =
            (0..worker_count).map(|_| (0usize, Vec::new())).collect();
        for root_idx in sorted_subtrees {
            let weight = nodes[root_idx].subtree_end - root_idx;
            if let Some(bucket) = buckets.iter_mut().min_by_key(|(load, _)| *load) {
                bucket.0 = bucket.0.saturating_add(weight);
                bucket.1.push(root_idx);
            }
        }
        // Keep each bucket's subtrees in ascending preorder index.
        let assignments: Vec<Vec<usize>> = buckets
            .into_iter()
            .filter_map(|(_, mut list)| {
                if list.is_empty() {
                    None
                } else {
                    list.sort_unstable();
                    Some(list)
                }
            })
            .collect();

        let actual_workers = assignments.len();
        let worker_ctx_ref = &worker_ctx;
        let worker_outputs: Vec<(Vec<(usize, ElementStyle)>, StylePerfStats)> =
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(actual_workers);
                for assigned in assignments {
                    handles
                        .push(scope.spawn(move || run_worker_subtrees(worker_ctx_ref, &assigned)));
                }
                let mut results = Vec::with_capacity(actual_workers);
                for handle in handles {
                    results.push(handle.join().expect("style worker thread panicked"));
                }
                results
            });

        for (batch_styles, batch_stats) in worker_outputs {
            for (idx, styled) in batch_styles {
                styles[idx] = Some(styled);
            }
            stats.merge(&batch_stats);
        }
        stats.threads_used = actual_workers;
    }

    let final_styles: Vec<ElementStyle> = styles
        .into_iter()
        .map(|slot| slot.expect("every flat-tree element was styled"))
        .collect();

    Ok(ParallelStyleResult {
        styles: final_styles,
        stats,
    })
}

fn run_worker_subtrees(
    ctx: &WorkerContext<'_>,
    subtree_roots: &[usize],
) -> (Vec<(usize, ElementStyle)>, StylePerfStats) {
    let total_capacity: usize = subtree_roots
        .iter()
        .map(|&root_idx| ctx.nodes[root_idx].subtree_end - root_idx)
        .sum();
    let mut produced: Vec<(usize, ElementStyle)> = Vec::with_capacity(total_capacity);
    let mut local_stats = StylePerfStats {
        threads_used: 1,
        ..StylePerfStats::default()
    };
    let match_cache = MatchCache::default();
    let mut share_cache = StyleMatchCache::new(ctx.cache_limits);
    let cx = ctx.match_config.into_context(ctx.document);

    for &subtree_root in subtree_roots {
        let end = ctx.nodes[subtree_root].subtree_end;
        let sub_len = end - subtree_root;
        let mut sub_styles: Vec<Option<ElementStyle>> = vec![None; sub_len];
        let mut sub_style_hashes: Vec<u64> = vec![0; sub_len];
        let mut sub_ancestor_hashes: Vec<u64> = vec![0; sub_len];
        let mut bloom = ctx
            .bloom_enabled
            .then(|| bloom_for_ancestors(ctx.document, ctx.nodes, subtree_root));
        // Track elements currently pushed onto `bloom` inside this subtree so
        // we pop them accurately as the preorder walk ascends.
        let mut bloom_stack: Vec<(usize, NodeId)> = Vec::new();

        for idx in subtree_root..end {
            let depth = ctx.nodes[idx].depth;
            if let Some(filter) = bloom.as_mut() {
                while let Some(&(top_depth, top_id)) = bloom_stack.last() {
                    if top_depth >= depth {
                        bloom_stack.pop();
                        if let Some(el) = DomElement::new(ctx.document, top_id) {
                            filter.pop_element(el);
                        }
                    } else {
                        break;
                    }
                }
            }

            let styled = style_subtree_element(
                ctx,
                subtree_root,
                idx,
                &sub_styles,
                &sub_style_hashes,
                &sub_ancestor_hashes,
                &cx,
                &match_cache,
                bloom.as_ref(),
                &mut share_cache,
                &mut local_stats,
            );

            let local_idx = idx - subtree_root;
            let parent_anc = match ctx.nodes[idx].parent_idx {
                None => 0,
                Some(p) if p >= subtree_root => sub_ancestor_hashes[p - subtree_root],
                Some(p) => ctx.prefix_ancestor_hashes[p],
            };
            sub_style_hashes[local_idx] = hash_computed_style(&styled.computed);
            sub_ancestor_hashes[local_idx] =
                hash_element_signature(ctx.document, ctx.nodes[idx].id, parent_anc);
            sub_styles[local_idx] = Some(styled);

            if let Some(filter) = bloom.as_mut() {
                // Only push onto the Bloom filter if this element has children.
                if ctx.nodes[idx].subtree_end > idx + 1 {
                    if let Some(el) = DomElement::new(ctx.document, ctx.nodes[idx].id) {
                        filter.push_element(el);
                        bloom_stack.push((depth, ctx.nodes[idx].id));
                    }
                }
            }
        }

        for (offset, styled) in sub_styles.into_iter().enumerate() {
            produced.push((
                subtree_root + offset,
                styled.expect("every element in subtree was styled"),
            ));
        }
    }

    local_stats.hits = local_stats.hits.saturating_add(share_cache.stats.hits);
    local_stats.misses = local_stats.misses.saturating_add(share_cache.stats.misses);
    local_stats.evictions = local_stats
        .evictions
        .saturating_add(share_cache.stats.evictions);
    (produced, local_stats)
}

#[allow(
    clippy::too_many_arguments,
    reason = "subtree styling lookup reads both prefix and local slices"
)]
fn style_subtree_element<'a>(
    ctx: &WorkerContext<'a>,
    subtree_root: usize,
    idx: usize,
    sub_styles: &[Option<ElementStyle>],
    sub_style_hashes: &[u64],
    sub_ancestor_hashes: &[u64],
    cx: &MatchContext<DomElement<'a>>,
    match_cache: &MatchCache<DomElement<'a>>,
    bloom: Option<&AncestorBloomFilter>,
    share_cache: &mut StyleMatchCache,
    stats: &mut StylePerfStats,
) -> ElementStyle {
    let flat = ctx.nodes[idx];
    let element = DomElement::new(ctx.document, flat.id).expect("flat element is live");
    let parent_computed = flat.parent_idx.map(|p| {
        if p >= subtree_root {
            &sub_styles[p - subtree_root]
                .as_ref()
                .expect("parent styled before child")
                .computed
        } else {
            &ctx.prefix_styles[p]
                .as_ref()
                .expect("prefix parent styled")
                .computed
        }
    });
    let parent_style_hash = flat.parent_idx.map_or(0, |p| {
        if p >= subtree_root {
            sub_style_hashes[p - subtree_root]
        } else {
            ctx.prefix_parent_hashes[p]
        }
    });
    let ancestor_hash = flat.parent_idx.map_or(0, |p| {
        if p >= subtree_root {
            sub_ancestor_hashes[p - subtree_root]
        } else {
            ctx.prefix_ancestor_hashes[p]
        }
    });
    let is_root = element.is_root();
    let share_key = if ctx.can_share && !ctx.blocked_inline.contains(&flat.id) {
        Some(StyleShareKey::from_element(
            element,
            parent_style_hash,
            ancestor_hash,
            flat.scope_context,
            is_root,
        ))
    } else {
        None
    };

    if let Some(ref key) = share_key {
        if let Some(cached) = share_cache.get_style(key) {
            stats.elements_styled = stats.elements_styled.saturating_add(1);
            return cached.clone_for_node(flat.id);
        }
    }

    let containers: Vec<ContainerInfo<'_, DomElement<'a>>> = if ctx.container_queries {
        let mut chain = Vec::new();
        let mut anc = flat.parent_idx;
        while let Some(a) = anc {
            chain.push(a);
            anc = ctx.nodes[a].parent_idx;
        }
        chain.reverse();
        chain
            .into_iter()
            .filter_map(|a| {
                let ancestor_style = if a >= subtree_root {
                    sub_styles[a - subtree_root].as_ref()?
                } else {
                    ctx.prefix_styles[a].as_ref()?
                };
                Some(ContainerInfo {
                    element: DomElement::new(ctx.document, ancestor_style.node)?,
                    style: &ancestor_style.computed,
                    size: ctx.sizes.get(&ancestor_style.node).copied(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let styled = compute_element_style(
        ctx.document,
        flat,
        element,
        parent_computed,
        Some(ctx.root_style),
        is_root,
        &containers,
        ctx.cascade,
        ctx.parser,
        cx,
        ctx.compute,
        ctx.blocked_inline,
        match_cache,
        bloom,
        &mut stats.bloom_rejections,
    );
    stats.elements_styled = stats.elements_styled.saturating_add(1);
    if let Some(key) = share_key {
        share_cache.insert(key, styled.clone());
    }
    styled
}

#[allow(
    clippy::too_many_arguments,
    reason = "single-element styling helper takes flat-tree prefix state and cascade inputs"
)]
fn style_single_element<'a>(
    document: &'a Document,
    nodes: &[FlatElement],
    idx: usize,
    styles: &[Option<ElementStyle>],
    style_hashes: &[u64],
    ancestor_hashes: &[u64],
    root_computed: Option<&ComputedStyle>,
    cascade: &CascadeCore,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
    sizes: &HashMap<NodeId, ContainerSize>,
    blocked_inline: &HashSet<NodeId>,
    match_cache: &MatchCache<DomElement<'a>>,
    bloom: Option<&AncestorBloomFilter>,
    can_share: bool,
    container_queries: bool,
    share_cache: &mut StyleMatchCache,
    stats: &mut StylePerfStats,
) -> ElementStyle {
    let flat = nodes[idx];
    let element = DomElement::new(document, flat.id).expect("flat element is live");
    let parent_computed = flat
        .parent_idx
        .map(|p| &styles[p].as_ref().expect("parent styled").computed);
    let parent_style_hash = flat.parent_idx.map_or(0, |p| style_hashes[p]);
    let ancestor_hash = flat.parent_idx.map_or(0, |p| ancestor_hashes[p]);
    let is_root = element.is_root() || root_computed.is_none();

    let share_key = if can_share && !is_root && !blocked_inline.contains(&flat.id) {
        Some(StyleShareKey::from_element(
            element,
            parent_style_hash,
            ancestor_hash,
            flat.scope_context,
            is_root,
        ))
    } else {
        None
    };

    if let Some(ref key) = share_key {
        if let Some(cached) = share_cache.get_style(key) {
            stats.elements_styled = stats.elements_styled.saturating_add(1);
            return cached.clone_for_node(flat.id);
        }
    }

    let containers: Vec<ContainerInfo<'_, DomElement<'a>>> = if container_queries {
        let mut chain = Vec::new();
        let mut anc = flat.parent_idx;
        while let Some(a) = anc {
            chain.push(a);
            anc = nodes[a].parent_idx;
        }
        chain.reverse();
        chain
            .into_iter()
            .filter_map(|a| {
                let ancestor_style = styles[a].as_ref()?;
                Some(ContainerInfo {
                    element: DomElement::new(document, ancestor_style.node)?,
                    style: &ancestor_style.computed,
                    size: sizes.get(&ancestor_style.node).copied(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let styled = compute_element_style(
        document,
        flat,
        element,
        parent_computed,
        root_computed,
        is_root,
        &containers,
        cascade,
        parser,
        cx,
        compute,
        blocked_inline,
        match_cache,
        bloom,
        &mut stats.bloom_rejections,
    );
    stats.elements_styled = stats.elements_styled.saturating_add(1);
    if let Some(key) = share_key {
        share_cache.insert(key, styled.clone());
    }
    styled
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors dom::style_walk element computation with bloom acceleration"
)]
fn compute_element_style<'a>(
    document: &'a Document,
    flat: FlatElement,
    element: DomElement<'a>,
    parent: Option<&ComputedStyle>,
    root_computed: Option<&ComputedStyle>,
    is_root: bool,
    containers: &[ContainerInfo<'_, DomElement<'a>>],
    cascade: &CascadeCore,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
    blocked_inline: &HashSet<NodeId>,
    match_cache: &MatchCache<DomElement<'a>>,
    bloom: Option<&AncestorBloomFilter>,
    bloom_rejections: &mut u64,
) -> ElementStyle {
    let style_attribute = if blocked_inline.contains(&flat.id) {
        None
    } else {
        element
            .attributes()
            .find(|a| a.namespace.is_none() && a.local == "style")
            .map(|a| String::from_utf16_lossy(a.value))
    };
    let (mut inline, inline_extras, inline_diagnostics) = match style_attribute {
        Some(source) => parse_style_attribute_with_extras(parser, &source).unwrap_or_default(),
        None => Default::default(),
    };
    if let Some(base) = cascade.document_base_url() {
        resolve_declaration_urls(&mut inline, base);
    }
    let hint_source = crate::hints::presentational_hints(&element);
    let hints = if hint_source.is_empty() {
        Vec::new()
    } else {
        parse_style_attribute(parser, &hint_source)
            .map(|(declarations, _)| declarations)
            .unwrap_or_default()
    };
    let scope = TreeScope {
        context: flat.scope_context,
        host: flat.scope_host.and_then(|h| DomElement::new(document, h)),
        depth: flat.scope_depth,
    };
    let shadow_root = element.shadow_root_id();
    let inputs = StyleInputs {
        style_attribute: &inline,
        presentational_hints: &hints,
        scope,
        shadow_root: shadow_root.map(shadow_tree_context),
        containers,
        ..StyleInputs::document()
    };
    let specified = cascade.specified_style_cached_with_bloom(
        element,
        cx,
        &inputs,
        &inline_extras,
        parent,
        match_cache,
        bloom,
        Some(bloom_rejections),
    );
    let computed = ComputedStyle::compute(&specified, parent, root_computed, is_root, compute);
    let (before, after) = if cascade.has_before_after_rules() && !is_display_none(&computed) {
        let root_ref = root_computed.or(Some(&computed));
        let mut compute_pseudo = |pseudo: PseudoElement| {
            let spec = cascade.specified_pseudo_style_cached_with_bloom(
                element,
                pseudo,
                cx,
                &inputs,
                &computed,
                match_cache,
                bloom,
                Some(bloom_rejections),
            )?;
            let c = ComputedStyle::compute(&spec, Some(&computed), root_ref, false, compute);
            if is_display_none(&c) || !c.effective_text_extras().content.generates_pseudo() {
                return None;
            }
            Some(Box::new(c))
        };
        (
            compute_pseudo(PseudoElement::Before),
            compute_pseudo(PseudoElement::After),
        )
    } else {
        (None, None)
    };
    ElementStyle::from_parts(
        flat.id,
        specified,
        computed,
        inline_diagnostics,
        before,
        after,
    )
}

fn is_display_none(style: &ComputedStyle) -> bool {
    matches!(
        style.get(PropertyId::Display),
        PropertyValue::Display(Display::None)
    )
}

fn collect_flat_elements(document: &Document, root: NodeId) -> Result<Vec<FlatElement>, DomError> {
    let slots = document.slot_map()?;
    let has_shadow_roots = document.has_shadow_roots();
    let mut scopes: HashMap<NodeId, (TreeContext, Option<NodeId>, u32)> = HashMap::new();
    let mut out: Vec<FlatElement> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for (id, depth) in slots.flat_walk(root)? {
        while let Some(&(top_depth, _)) = stack.last() {
            if top_depth >= depth {
                stack.pop();
            } else {
                break;
            }
        }
        if DomElement::new(document, id).is_none() {
            continue;
        }
        let parent_idx = stack
            .last()
            .copied()
            .filter(|&(d, _)| d + 1 == depth)
            .map(|(_, idx)| idx);
        let (scope_context, scope_host, scope_depth) = if has_shadow_roots {
            resolve_scope_ids(document, id, &mut scopes)?
        } else {
            (TreeContext::DOCUMENT, None, 0)
        };
        let idx = out.len();
        out.push(FlatElement {
            id,
            depth,
            parent_idx,
            subtree_end: idx + 1,
            scope_context,
            scope_host,
            scope_depth,
        });
        stack.push((depth, idx));
    }
    // Compute exclusive subtree end for every element bottom-up.
    for i in (0..out.len()).rev() {
        if let Some(p) = out[i].parent_idx {
            if p < i {
                out[p].subtree_end = out[p].subtree_end.max(out[i].subtree_end);
            }
        }
    }
    Ok(out)
}

fn resolve_scope_ids(
    document: &Document,
    id: NodeId,
    scopes: &mut HashMap<NodeId, (TreeContext, Option<NodeId>, u32)>,
) -> Result<(TreeContext, Option<NodeId>, u32), DomError> {
    let mut at = id;
    let mut nearest = None;
    let mut depth = 0u32;
    let inherited = loop {
        if let Some(&scope) = scopes.get(&at) {
            break scope;
        }
        let node = document.node(at)?;
        if let Some(parent) = node.parent() {
            at = parent;
            continue;
        }
        let Some(host) = node.shadow_host() else {
            break (TreeContext::DOCUMENT, None, 0);
        };
        nearest.get_or_insert((at, host));
        depth = depth.saturating_add(1);
        at = host;
    };
    let scope = match nearest {
        Some((shadow_root, host)) => (
            shadow_tree_context(shadow_root),
            Some(host),
            inherited.2.saturating_add(depth),
        ),
        None => inherited,
    };
    scopes
        .try_reserve(1)
        .map_err(|_| DomError::AllocationFailed)?;
    scopes.insert(id, scope);
    Ok(scope)
}

fn collect_blocked_inline(
    document: &Document,
    nodes: &[FlatElement],
    cascade: &Cascade,
) -> HashSet<NodeId> {
    let mut blocked = HashSet::new();
    if !cascade.has_inline_policy() {
        return blocked;
    }
    for flat in nodes {
        if let Some(element) = DomElement::new(document, flat.id) {
            if let Some(attr) = element
                .attributes()
                .find(|a| a.namespace.is_none() && a.local == "style")
            {
                let source = String::from_utf16_lossy(attr.value);
                if !cascade.allows_style_attribute(&source) {
                    blocked.insert(flat.id);
                }
            }
        }
    }
    blocked
}

fn direct_children(nodes: &[FlatElement], parent_idx: usize) -> Vec<usize> {
    let mut children = Vec::new();
    let end = nodes[parent_idx].subtree_end;
    let mut cur = parent_idx + 1;
    while cur < end {
        children.push(cur);
        cur = nodes[cur].subtree_end;
    }
    children
}

fn bloom_for_ancestors(
    document: &Document,
    nodes: &[FlatElement],
    idx: usize,
) -> AncestorBloomFilter {
    let mut filter = AncestorBloomFilter::new();
    let mut cur = nodes[idx].parent_idx;
    while let Some(a) = cur {
        if let Some(el) = DomElement::new(document, nodes[a].id) {
            filter.push_element(el);
        }
        cur = nodes[a].parent_idx;
    }
    filter
}

/// Conservative check for whether two elements with identical [`StyleShareKey`]
/// (including ancestor chain signature and parent style hash) are guaranteed
/// to match the exact same rules in `cascade`.
fn cascade_is_shareable(cascade: &Cascade) -> bool {
    for sheet in cascade.sheets() {
        for rule in &sheet.rules {
            if rule.scope.is_some() {
                return false;
            }
            if !selector_list_shareable(&rule.selectors) {
                return false;
            }
        }
    }
    true
}

fn selector_list_shareable(list: &SelectorList) -> bool {
    list.selectors().iter().all(complex_selector_shareable)
}

fn complex_selector_shareable(selector: &ComplexSelector) -> bool {
    if selector
        .combinators()
        .iter()
        .any(|c| matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling))
    {
        return false;
    }
    for compound in selector.compounds() {
        for simple in compound.simple_selectors() {
            match simple {
                SimpleSelector::PseudoClass(class) => {
                    if !pseudo_class_shareable(class) {
                        return false;
                    }
                }
                SimpleSelector::Nesting(Some(parent)) => {
                    if !selector_list_shareable(parent) {
                        return false;
                    }
                }
                SimpleSelector::Nesting(None) | SimpleSelector::RelativeAnchor => return false,
                _ => {}
            }
        }
    }
    true
}

fn pseudo_class_shareable(class: &PseudoClass) -> bool {
    match class {
        PseudoClass::Root
        | PseudoClass::AnyLink { .. }
        | PseudoClass::Visited
        | PseudoClass::State(_)
        | PseudoClass::Lang(_)
        | PseudoClass::Form(rustic_css::FormState::Modal | rustic_css::FormState::PopoverOpen) => {
            true
        }
        PseudoClass::Is(list) | PseudoClass::Where(list) | PseudoClass::Not(list) => {
            selector_list_shareable(list)
        }
        PseudoClass::Empty
        | PseudoClass::Scope
        | PseudoClass::OnlyChild
        | PseudoClass::OnlyOfType
        | PseudoClass::Nth { .. }
        | PseudoClass::Host(_)
        | PseudoClass::Has(_)
        | PseudoClass::Form(_)
        | PseudoClass::Dir(_) => false,
    }
}

fn element_pseudo_state<E: ElementView>(element: E) -> u64 {
    let mut bits = 0u64;
    let states = [
        (ElementState::Hover, 1u64 << 0),
        (ElementState::Active, 1u64 << 1),
        (ElementState::Focus, 1u64 << 2),
        (ElementState::FocusVisible, 1u64 << 3),
        (ElementState::FocusWithin, 1u64 << 4),
        (ElementState::Target, 1u64 << 5),
    ];
    for (state, bit) in states {
        if element.in_state(state) {
            bits |= bit;
        }
    }
    match element.top_layer() {
        Some(TopLayer::Modal) => bits |= 1u64 << 8,
        Some(TopLayer::Popover) => bits |= 1u64 << 9,
        None => {}
    }
    bits
}

#[derive(Default)]
struct FnvHasher(u64);

impl FnvHasher {
    const fn new() -> Self {
        Self(FNV_OFFSET_1)
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(FNV_PRIME_1);
        }
    }
}

fn hash_attributes(attrs: &[(Option<&str>, &str, &[u16])]) -> u64 {
    let mut h = FnvHasher::new();
    attrs.len().hash(&mut h);
    for &(ns, local, value) in attrs {
        ns.hash(&mut h);
        local.hash(&mut h);
        value.len().hash(&mut h);
        for &u in value {
            u.hash(&mut h);
        }
    }
    h.finish()
}

fn hash_element_signature(document: &Document, id: NodeId, parent_ancestor_hash: u64) -> u64 {
    let mut h = FnvHasher::new();
    parent_ancestor_hash.hash(&mut h);
    if let Some(el) = DomElement::new(document, id) {
        el.namespace().hash(&mut h);
        el.local_name().hash(&mut h);
        let mut attrs: Vec<(Option<&str>, &str, &[u16])> = el
            .attributes()
            .map(|a| (a.namespace, a.local, a.value))
            .collect();
        attrs.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        hash_attributes(&attrs).hash(&mut h);
        element_pseudo_state(el).hash(&mut h);
    }
    h.finish()
}

/// Deterministic 64-bit hash of a [`ComputedStyle`], suitable for
/// [`StyleShareKey::parent_style_hash`].
pub fn hash_computed_style(style: &ComputedStyle) -> u64 {
    use std::fmt::Write as _;

    struct HashWriter(FnvHasher);
    impl std::fmt::Write for HashWriter {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }

    let mut w = HashWriter(FnvHasher::new());
    for &prop in PropertyId::ALL {
        let _ = write!(&mut w, "{:?};", style.get(prop));
    }
    for (name, val) in style.custom_properties().iter() {
        let _ = write!(&mut w, "{name}={val:?};");
    }
    if let Some(extras) = style.text_extras() {
        let _ = write!(&mut w, "extras={extras:?};");
    }
    w.0.finish()
}
