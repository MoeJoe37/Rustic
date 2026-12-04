//! Constraint-keyed layout caching and bounded parallel subtree layout
//! (`perf.layout`, PERF-07).
//!
//! Two cooperating mechanisms accelerate layout without changing observable
//! geometry:
//!
//! 1. [`LayoutCache`] stores measured intrinsic sizes (`min_content`,
//!    `max_content`) and subtree fragment geometry under a bounded capacity
//!    ([`LayoutCacheLimits`]) keyed by [`LayoutCacheKey`]
//!    `(node, generation, available_width_bits, available_height_bits, writing_mode, style_hash)`.
//!    Each entry records the DOM nodes inside its subtree so dirtying any
//!    descendant invalidates both the node itself and every cached ancestor
//!    enclosing it.
//! 2. [`layout_subtrees_parallel`] discovers disjoint independent
//!    formatting-context subtrees (`contain: layout`, fixed-size flex/grid
//!    items with containment, or independent fixed-size clipping block flow
//!    roots), lays out the outer skeleton first, dispatches cache-missed
//!    subtrees across a bounded [`std::thread::scope`] worker pool
//!    ([`ParallelLayoutConfig`]), and splices the resulting fragments, lines,
//!    text runs and inline fragments back in deterministic preorder.
//!    [`layout_subtrees_parallel_checked`] additionally verifies exact
//!    fragment-by-fragment equality against a full sequential layout.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{Hash, Hasher};

use rustic_base::CancellationToken;
use rustic_css::{
    Direction, Display, Float, LengthPercentage, Overflow, Position, PropertyId as P,
    PropertyValue as V, Size, WritingMode,
};
use rustic_dom::NodeId;
use rustic_style::ComputedStyle;
use rustic_text::FontDatabase;

use crate::flow::{
    Work, incremental_clean_subtree, incremental_is_boundary, incremental_subtree,
    incremental_subtree_ends, needs_multicol, needs_writing_mode,
};
use crate::tree::HtmlTag;
use crate::{
    BlockFragment, BlockLayout, BoxKind, BoxSnapshot, BoxTree, CssPoint, CssPx, CssSize, FlowError,
    LayoutLimits, containment,
};

/// Upper bound on worker threads spawned by [`layout_subtrees_parallel`].
pub const MAX_LAYOUT_THREADS: usize = 64;

/// Default maximum retained entries for [`LayoutCacheLimits::max_entries`].
pub const DEFAULT_LAYOUT_CACHE_ENTRIES: usize = 2048;

/// Default minimum batch size for [`ParallelLayoutConfig::min_batch_size`].
pub const DEFAULT_MIN_LAYOUT_BATCH: usize = 2;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Canonicalize a floating-point dimension to deterministic `u64` bits
/// (normalizing `-0.0` to `+0.0` and all NaNs to a single canonical bit pattern).
#[inline]
pub fn canonical_f64_bits(value: f64) -> u64 {
    if value == 0.0 {
        0.0_f64.to_bits()
    } else if value.is_nan() {
        f64::NAN.to_bits()
    } else {
        value.to_bits()
    }
}

/// Capacity bounds for [`LayoutCache`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayoutCacheLimits {
    /// Maximum number of retained subtree layout entries.
    pub max_entries: usize,
}

impl Default for LayoutCacheLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_LAYOUT_CACHE_ENTRIES,
        }
    }
}

impl LayoutCacheLimits {
    /// Return limits with `max_entries` replaced.
    #[must_use]
    pub const fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }
}

/// Telemetry counters recorded by [`LayoutCache`] and [`layout_subtrees_parallel`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LayoutPerfStats {
    /// Constraint-keyed layout cache hits.
    pub cache_hits: u64,
    /// Constraint-keyed layout cache misses.
    pub cache_misses: u64,
    /// Entries evicted to enforce [`LayoutCacheLimits::max_entries`].
    pub cache_evictions: u64,
    /// Entries evicted by dirty-node, dirty-subtree or full invalidation.
    pub cache_invalidations: u64,
    /// Subtrees laid out across worker threads in the parallel batch.
    pub subtrees_laid_out_parallel: u64,
    /// Independent subtrees reused directly from [`LayoutCache`].
    pub subtrees_reused_from_cache: u64,
    /// Worker threads used for the last parallel layout (`1` if sequential).
    pub threads_used: usize,
    /// Whether the layout fell back to a full sequential pass.
    pub fell_back_to_full: bool,
}

/// Constraint key identifying a cached subtree layout in [`LayoutCache`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayoutCacheKey {
    /// Boundary element's DOM node identity.
    pub node: NodeId,
    /// Generation counter distinguishing node/subtree versions.
    pub generation: u64,
    /// Canonical IEEE-754 bits of the available inline width.
    pub available_width_bits: u64,
    /// Canonical IEEE-754 bits of the available block height.
    pub available_height_bits: u64,
    /// Effective writing mode of the boundary box.
    pub writing_mode: WritingMode,
    /// Deterministic 64-bit hash of the subtree's styles and box content.
    pub style_hash: u64,
}

impl Hash for LayoutCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.node.hash(state);
        self.generation.hash(state);
        self.available_width_bits.hash(state);
        self.available_height_bits.hash(state);
        let wm: u8 = match self.writing_mode {
            WritingMode::HorizontalTb => 0,
            WritingMode::VerticalRl => 1,
            WritingMode::VerticalLr => 2,
            WritingMode::SidewaysRl => 3,
            WritingMode::SidewaysLr => 4,
        };
        wm.hash(state);
        self.style_hash.hash(state);
    }
}

impl LayoutCacheKey {
    /// Construct a key with canonicalized available width/height bits.
    pub fn new(
        node: NodeId,
        generation: u64,
        available_width: f64,
        available_height: f64,
        writing_mode: WritingMode,
        style_hash: u64,
    ) -> Self {
        Self {
            node,
            generation,
            available_width_bits: canonical_f64_bits(available_width),
            available_height_bits: canonical_f64_bits(available_height),
            writing_mode,
            style_hash,
        }
    }
}

/// Cached intrinsic measurements and laid-out subtree geometry for one
/// independent layout boundary.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedSubtreeLayout {
    /// Measured CSS Sizing 3 `min-content` inline size of the boundary.
    pub min_content: f64,
    /// Measured CSS Sizing 3 `max-content` inline size of the boundary.
    pub max_content: f64,
    /// Border-box origin used when laying out [`Self::layout`].
    pub origin: CssPoint,
    /// Containing-block width used when laying out [`Self::layout`].
    pub containing_width: CssPx,
    /// Laid-out subtree fragments under the synthetic root (index `1` is the
    /// boundary box itself).
    pub layout: BlockLayout,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    value: CachedSubtreeLayout,
    subtree_nodes: HashSet<NodeId>,
}

/// Bounded constraint-keyed cache of intrinsic sizes and subtree fragment
/// geometry.
///
/// Enforces `len() <= limits.max_entries` using deterministic FIFO eviction and
/// tracks every entry's descendant nodes so dirtying any descendant
/// invalidates both that node and every cached ancestor boundary containing it.
#[derive(Clone, Debug)]
pub struct LayoutCache {
    limits: LayoutCacheLimits,
    entries: HashMap<LayoutCacheKey, CacheEntry>,
    order: VecDeque<LayoutCacheKey>,
    stats: LayoutPerfStats,
}

impl Default for LayoutCache {
    fn default() -> Self {
        Self::new(LayoutCacheLimits::default())
    }
}

impl LayoutCache {
    /// Create an empty cache bounded by `limits`.
    pub fn new(limits: LayoutCacheLimits) -> Self {
        Self {
            limits,
            entries: HashMap::new(),
            order: VecDeque::new(),
            stats: LayoutPerfStats::default(),
        }
    }

    /// Configured entry limit.
    pub fn limits(&self) -> LayoutCacheLimits {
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

    /// Maximum number of retained entries.
    pub fn capacity(&self) -> usize {
        self.limits.max_entries
    }

    /// Cumulative hit, miss, eviction and invalidation metrics.
    pub fn stats(&self) -> LayoutPerfStats {
        self.stats
    }

    /// Look up `key`, updating hit/miss counters.
    pub fn get(&mut self, key: &LayoutCacheKey) -> Option<&CachedSubtreeLayout> {
        if let Some(entry) = self.entries.get(key) {
            self.stats.cache_hits = self.stats.cache_hits.saturating_add(1);
            Some(&entry.value)
        } else {
            self.stats.cache_misses = self.stats.cache_misses.saturating_add(1);
            None
        }
    }

    /// Look up `key` without modifying hit/miss counters.
    pub fn peek(&self, key: &LayoutCacheKey) -> Option<&CachedSubtreeLayout> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Insert or replace an entry under `key`, recording `subtree_nodes` for
    /// exact ancestor/subtree invalidation. Returns `false` when
    /// `limits.max_entries == 0`.
    pub fn insert(
        &mut self,
        key: LayoutCacheKey,
        value: CachedSubtreeLayout,
        subtree_nodes: impl IntoIterator<Item = NodeId>,
    ) -> bool {
        if self.limits.max_entries == 0 {
            return false;
        }
        let mut nodes: HashSet<NodeId> = subtree_nodes.into_iter().collect();
        nodes.insert(key.node);
        if let Some(existing) = self.entries.get_mut(&key) {
            existing.value = value;
            existing.subtree_nodes = nodes;
            return true;
        }
        while self.entries.len() >= self.limits.max_entries {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if self.entries.remove(&oldest).is_some() {
                self.stats.cache_evictions = self.stats.cache_evictions.saturating_add(1);
            }
        }
        self.order.push_back(key);
        self.entries.insert(
            key,
            CacheEntry {
                value,
                subtree_nodes: nodes,
            },
        );
        true
    }

    /// Invalidate every cached entry whose boundary is `node` or whose subtree
    /// contains `node` (ancestor dirtying). Returns the number of evicted
    /// entries.
    pub fn invalidate_node(&mut self, node: NodeId) -> usize {
        self.invalidate_nodes(&[node])
    }

    /// Invalidate every cached entry touching any node in `dirty_nodes`
    /// (subtree and ancestor invalidation). Returns the number of evicted
    /// entries.
    pub fn invalidate_nodes(&mut self, dirty_nodes: &[NodeId]) -> usize {
        if dirty_nodes.is_empty() || self.entries.is_empty() {
            return 0;
        }
        let dirty: HashSet<NodeId> = dirty_nodes.iter().copied().collect();
        let before = self.entries.len();
        self.entries.retain(|key, entry| {
            !dirty.contains(&key.node) && !entry.subtree_nodes.iter().any(|n| dirty.contains(n))
        });
        let removed = before.saturating_sub(self.entries.len());
        if removed > 0 {
            self.order.retain(|k| self.entries.contains_key(k));
            self.stats.cache_invalidations = self
                .stats
                .cache_invalidations
                .saturating_add(removed as u64);
        }
        removed
    }

    /// Clear every entry in the cache, recording them as invalidations.
    pub fn clear(&mut self) {
        let removed = self.entries.len();
        self.entries.clear();
        self.order.clear();
        self.stats.cache_invalidations = self
            .stats
            .cache_invalidations
            .saturating_add(removed as u64);
    }
}

/// Configuration for [`layout_subtrees_parallel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParallelLayoutConfig {
    /// Maximum worker threads (clamped to `1..=MAX_LAYOUT_THREADS`).
    pub max_threads: usize,
    /// Minimum number of cache-missed subtrees required before spawning worker
    /// threads.
    pub min_batch_size: usize,
}

impl Default for ParallelLayoutConfig {
    fn default() -> Self {
        Self {
            max_threads: 4,
            min_batch_size: DEFAULT_MIN_LAYOUT_BATCH,
        }
    }
}

impl ParallelLayoutConfig {
    /// Return a configuration with `max_threads` replaced.
    #[must_use]
    pub const fn with_max_threads(mut self, max_threads: usize) -> Self {
        self.max_threads = max_threads;
        self
    }

    /// Return a configuration with `min_batch_size` replaced.
    #[must_use]
    pub const fn with_min_batch_size(mut self, min_batch_size: usize) -> Self {
        self.min_batch_size = min_batch_size;
        self
    }

    fn effective_threads(self) -> usize {
        self.max_threads.clamp(1, MAX_LAYOUT_THREADS)
    }
}

/// Output of [`layout_subtrees_parallel`].
#[derive(Clone, Debug, PartialEq)]
pub struct ParallelLayoutResult {
    /// Assembled layout, matching sequential [`BlockLayout::compute`] /
    /// [`BlockLayout::compute_with_fonts`] identically.
    pub layout: BlockLayout,
    /// Cache, batch and thread-usage metrics for this pass.
    pub stats: LayoutPerfStats,
    /// Number of independent formatting-context boundaries discovered.
    pub boundaries_found: usize,
}

/// Error returned by [`layout_subtrees_parallel_checked`] when layout fails or
/// diverges from sequential full layout.
#[derive(Clone, Debug, PartialEq)]
pub enum LayoutParityError {
    /// Underlying layout failed.
    Flow(FlowError),
    /// Parallel/cached output differed from full sequential layout.
    Mismatch(String),
}

impl fmt::Display for LayoutParityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flow(err) => write!(f, "layout error: {err}"),
            Self::Mismatch(msg) => write!(f, "parallel layout parity mismatch: {msg}"),
        }
    }
}

impl std::error::Error for LayoutParityError {}

impl From<FlowError> for LayoutParityError {
    fn from(err: FlowError) -> Self {
        Self::Flow(err)
    }
}

/// Identify independent formatting-context subtrees in `tree`, lay out
/// cache-missed subtrees concurrently across a bounded [`std::thread::scope`]
/// worker pool, and splice the resulting geometry deterministically in tree
/// order.
pub fn layout_subtrees_parallel(
    tree: &BoxTree,
    viewport: CssSize,
    limits: LayoutLimits,
    fonts: Option<&FontDatabase>,
    cache: &mut LayoutCache,
    config: &ParallelLayoutConfig,
    cancellation: &CancellationToken,
) -> Result<ParallelLayoutResult, FlowError> {
    cancellation.check().map_err(|_| FlowError::Cancelled)?;
    let boxes = tree.boxes();
    if boxes.is_empty() || needs_multicol(tree) || needs_writing_mode(tree) {
        let layout = BlockLayout::layout(tree, viewport, limits, fonts, cancellation)?;
        return Ok(ParallelLayoutResult {
            layout,
            stats: LayoutPerfStats {
                threads_used: 1,
                fell_back_to_full: true,
                ..LayoutPerfStats::default()
            },
            boundaries_found: 0,
        });
    }

    let ends = incremental_subtree_ends(boxes);
    let boundaries = discover_independent_boundaries(boxes, &ends);
    if boundaries.is_empty() {
        let layout = BlockLayout::layout(tree, viewport, limits, fonts, cancellation)?;
        return Ok(ParallelLayoutResult {
            layout,
            stats: LayoutPerfStats {
                threads_used: 1,
                fell_back_to_full: true,
                ..LayoutPerfStats::default()
            },
            boundaries_found: 0,
        });
    }

    let (skeleton_tree, skel_to_orig, boundary_skel_box) = build_skeleton(boxes, &boundaries);
    let skeleton_layout =
        BlockLayout::layout_flow(&skeleton_tree, viewport, limits, fonts, cancellation)?;

    let boundary_count = boundaries.len();
    let mut boundary_skel_frag: Vec<usize> = Vec::with_capacity(boundary_count);
    let mut boundary_before: Vec<BlockFragment> = Vec::with_capacity(boundary_count);
    let mut prev_bf: Option<usize> = None;

    for &skel_b in &boundary_skel_box {
        let Some(bf) = skeleton_layout
            .fragments
            .iter()
            .position(|f| f.source_box == skel_b)
        else {
            return fallback_full(tree, viewport, limits, fonts, cancellation, boundary_count);
        };
        if let Some(prev) = prev_bf {
            if bf <= prev {
                return fallback_full(tree, viewport, limits, fonts, cancellation, boundary_count);
            }
        }
        let before = skeleton_layout.fragments[bf];
        if !matches!(
            before.scheme,
            crate::PositionScheme::Static | crate::PositionScheme::Relative
        ) || before.relative != CssPoint::default()
            || skeleton_layout.fragment_ends[bf] != skeleton_layout.fragment_order[bf] + 1
            || skeleton_layout.lines.iter().any(|l| l.block == bf)
        {
            return fallback_full(tree, viewport, limits, fonts, cancellation, boundary_count);
        }
        prev_bf = Some(bf);
        boundary_skel_frag.push(bf);
        boundary_before.push(before);
    }

    let mut stats = LayoutPerfStats {
        threads_used: 1,
        ..LayoutPerfStats::default()
    };

    struct PendingSubtree {
        index: usize,
        key: LayoutCacheKey,
        origin: CssPoint,
        containing_width: CssPx,
        sub_tree: BoxTree,
        subtree_nodes: Vec<NodeId>,
    }

    let mut resolved: Vec<Option<BlockLayout>> = vec![None; boundary_count];
    let mut pending: Vec<PendingSubtree> = Vec::new();

    for (idx, &(b, end)) in boundaries.iter().enumerate() {
        let before = boundary_before[idx];
        let bx = &boxes[b];
        let writing_mode = bx
            .style()
            .and_then(|s| match s.get(P::WritingMode) {
                V::WritingMode(wm) => Some(*wm),
                _ => None,
            })
            .unwrap_or(WritingMode::HorizontalTb);
        let style_hash = hash_subtree(boxes, b, end);
        let key = LayoutCacheKey::new(
            bx.node(),
            u64::from(bx.node().generation()),
            before.content.size().width().get(),
            before.content.size().height().get(),
            writing_mode,
            style_hash,
        );
        if let Some(cached) = cache.get(&key) {
            if cached.origin == before.border.origin()
                && cached.containing_width == before.containing_width
            {
                resolved[idx] = Some(cached.layout.clone());
                stats.cache_hits = stats.cache_hits.saturating_add(1);
                stats.subtrees_reused_from_cache =
                    stats.subtrees_reused_from_cache.saturating_add(1);
                continue;
            }
        }
        stats.cache_misses = stats.cache_misses.saturating_add(1);
        let Some(sub_tree) = incremental_subtree(boxes, b, end, &before) else {
            return fallback_full(tree, viewport, limits, fonts, cancellation, boundary_count);
        };
        let subtree_nodes: Vec<NodeId> = boxes[b..end].iter().map(BoxSnapshot::node).collect();
        pending.push(PendingSubtree {
            index: idx,
            key,
            origin: before.border.origin(),
            containing_width: before.containing_width,
            sub_tree,
            subtree_nodes,
        });
    }

    struct ComputedSubtree {
        index: usize,
        key: LayoutCacheKey,
        origin: CssPoint,
        containing_width: CssPx,
        subtree_nodes: Vec<NodeId>,
        layout: BlockLayout,
        min_content: f64,
        max_content: f64,
    }

    let max_threads = config.effective_threads();
    let min_batch = config.min_batch_size.max(1);
    let computed_batch: Vec<ComputedSubtree> = if pending.is_empty() {
        Vec::new()
    } else if max_threads > 1 && pending.len() >= min_batch {
        let worker_count = max_threads.min(pending.len());
        stats.threads_used = worker_count;
        stats.subtrees_laid_out_parallel = pending.len() as u64;

        let mut chunks: Vec<Vec<PendingSubtree>> = (0..worker_count).map(|_| Vec::new()).collect();
        for (i, item) in pending.into_iter().enumerate() {
            chunks[i % worker_count].push(item);
        }
        let worker_results: Vec<Result<Vec<ComputedSubtree>, FlowError>> =
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(worker_count);
                for chunk in chunks {
                    handles.push(scope.spawn(move || {
                        let mut out = Vec::with_capacity(chunk.len());
                        for item in chunk {
                            let (sub_layout, intrinsic) = BlockLayout::layout_flow_with_intrinsics(
                                &item.sub_tree,
                                viewport,
                                limits,
                                fonts,
                                cancellation,
                            )?;
                            out.push(ComputedSubtree {
                                index: item.index,
                                key: item.key,
                                origin: item.origin,
                                containing_width: item.containing_width,
                                subtree_nodes: item.subtree_nodes,
                                layout: sub_layout,
                                min_content: intrinsic.min,
                                max_content: intrinsic.max,
                            });
                        }
                        Ok(out)
                    }));
                }
                let mut collected = Vec::with_capacity(worker_count);
                for handle in handles {
                    collected.push(handle.join().expect("layout worker thread panicked"));
                }
                collected
            });

        let mut flattened = Vec::new();
        for res in worker_results {
            flattened.extend(res?);
        }
        flattened.sort_by_key(|entry| entry.index);
        flattened
    } else {
        stats.threads_used = 1;
        let mut out = Vec::with_capacity(pending.len());
        for item in pending {
            let (sub_layout, intrinsic) = BlockLayout::layout_flow_with_intrinsics(
                &item.sub_tree,
                viewport,
                limits,
                fonts,
                cancellation,
            )?;
            out.push(ComputedSubtree {
                index: item.index,
                key: item.key,
                origin: item.origin,
                containing_width: item.containing_width,
                subtree_nodes: item.subtree_nodes,
                layout: sub_layout,
                min_content: intrinsic.min,
                max_content: intrinsic.max,
            });
        }
        out
    };

    for item in computed_batch {
        let before = boundary_before[item.index];
        if !verify_subtree_layout(&item.layout, &before) {
            return fallback_full(tree, viewport, limits, fonts, cancellation, boundary_count);
        }
        let cached_entry = CachedSubtreeLayout {
            min_content: item.min_content,
            max_content: item.max_content,
            origin: item.origin,
            containing_width: item.containing_width,
            layout: item.layout.clone(),
        };
        cache.insert(item.key, cached_entry, item.subtree_nodes);
        resolved[item.index] = Some(item.layout);
    }

    let subtrees: Vec<BlockLayout> = resolved
        .into_iter()
        .map(|slot| slot.expect("every boundary was resolved"))
        .collect();

    for (idx, sub_layout) in subtrees.iter().enumerate() {
        if !verify_subtree_layout(sub_layout, &boundary_before[idx]) {
            return fallback_full(tree, viewport, limits, fonts, cancellation, boundary_count);
        }
    }

    let Some(assembled) = splice_boundaries(
        boxes,
        &skeleton_layout,
        &skel_to_orig,
        &boundaries,
        &boundary_skel_frag,
        &subtrees,
        viewport,
        limits,
        cancellation,
    )?
    else {
        return fallback_full(tree, viewport, limits, fonts, cancellation, boundary_count);
    };

    stats.cache_evictions = cache.stats().cache_evictions;
    stats.cache_invalidations = cache.stats().cache_invalidations;

    Ok(ParallelLayoutResult {
        layout: assembled,
        stats,
        boundaries_found: boundary_count,
    })
}

/// Checked wrapper around [`layout_subtrees_parallel`] that also computes the
/// full sequential [`BlockLayout`] and verifies exact fragment, line, text,
/// inline and viewport-overflow equality.
pub fn layout_subtrees_parallel_checked(
    tree: &BoxTree,
    viewport: CssSize,
    limits: LayoutLimits,
    fonts: Option<&FontDatabase>,
    cache: &mut LayoutCache,
    config: &ParallelLayoutConfig,
    cancellation: &CancellationToken,
) -> Result<ParallelLayoutResult, LayoutParityError> {
    let parallel =
        layout_subtrees_parallel(tree, viewport, limits, fonts, cache, config, cancellation)?;
    let sequential = BlockLayout::layout(tree, viewport, limits, fonts, cancellation)?;
    verify_layout_parity(&parallel.layout, &sequential)?;
    Ok(parallel)
}

/// Assert exact equality between a parallel/cached layout and a full sequential
/// layout, returning a descriptive mismatch error if any field differs.
pub fn verify_layout_parity(
    parallel: &BlockLayout,
    sequential: &BlockLayout,
) -> Result<(), LayoutParityError> {
    if parallel.fragments.len() != sequential.fragments.len() {
        return Err(LayoutParityError::Mismatch(format!(
            "fragment count {} != {}",
            parallel.fragments.len(),
            sequential.fragments.len()
        )));
    }
    for (i, (a, b)) in parallel
        .fragments
        .iter()
        .zip(&sequential.fragments)
        .enumerate()
    {
        if a != b {
            return Err(LayoutParityError::Mismatch(format!(
                "fragment {i} differs:\n  parallel:   {a:?}\n  sequential: {b:?}"
            )));
        }
    }
    if parallel.lines != sequential.lines {
        return Err(LayoutParityError::Mismatch(format!(
            "lines differ ({} vs {})",
            parallel.lines.len(),
            sequential.lines.len()
        )));
    }
    if parallel.texts != sequential.texts {
        return Err(LayoutParityError::Mismatch(format!(
            "texts differ ({} vs {})",
            parallel.texts.len(),
            sequential.texts.len()
        )));
    }
    if parallel.inlines != sequential.inlines {
        return Err(LayoutParityError::Mismatch(format!(
            "inlines differ ({} vs {})",
            parallel.inlines.len(),
            sequential.inlines.len()
        )));
    }
    if parallel.viewport_overflow != sequential.viewport_overflow {
        return Err(LayoutParityError::Mismatch(format!(
            "viewport_overflow {:?} != {:?}",
            parallel.viewport_overflow, sequential.viewport_overflow
        )));
    }
    if parallel.viewport_scrollable != sequential.viewport_scrollable {
        return Err(LayoutParityError::Mismatch(format!(
            "viewport_scrollable {:?} != {:?}",
            parallel.viewport_scrollable, sequential.viewport_scrollable
        )));
    }
    if parallel.fragment_order != sequential.fragment_order
        || parallel.fragment_ends != sequential.fragment_ends
        || parallel.line_order != sequential.line_order
    {
        return Err(LayoutParityError::Mismatch(
            "flow-node ordering vectors differ".to_owned(),
        ));
    }
    Ok(())
}

fn fallback_full(
    tree: &BoxTree,
    viewport: CssSize,
    limits: LayoutLimits,
    fonts: Option<&FontDatabase>,
    cancellation: &CancellationToken,
    boundaries_found: usize,
) -> Result<ParallelLayoutResult, FlowError> {
    let layout = BlockLayout::layout(tree, viewport, limits, fonts, cancellation)?;
    Ok(ParallelLayoutResult {
        layout,
        stats: LayoutPerfStats {
            threads_used: 1,
            fell_back_to_full: true,
            ..LayoutPerfStats::default()
        },
        boundaries_found,
    })
}

fn px_length(v: &V) -> bool {
    matches!(
        v,
        V::Size(Size::LengthPercentage(LengthPercentage::Length(l))) if l.to_px().is_some()
    )
}

fn clips(o: &V) -> bool {
    matches!(
        o,
        V::Overflow(Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
    )
}

fn block_container(b: &BoxSnapshot) -> bool {
    matches!(
        b.kind(),
        BoxKind::Element(Display::Block | Display::FlowRoot | Display::ListItem)
    ) && b.natural_size().is_none()
        && !b.requires_special_layout()
        && !b.is_column_wrapper()
}

fn is_flex_or_grid_container(b: &BoxSnapshot) -> bool {
    matches!(b.kind(), BoxKind::Element(Display::Flex | Display::Grid))
        && b.natural_size().is_none()
        && !b.requires_special_layout()
        && !b.is_column_wrapper()
}

/// Whether `b` qualifies as an independent formatting-context boundary suitable
/// for skeleton-first parallel layout:
///
/// - Any CSS Containment / fixed-size clipping block boundary accepted by
///   incremental layout (`incremental_is_boundary`);
/// - A normal-flow block container with `contain: layout` and definite fixed
///   size (`contain: size` or fixed `px` width & height);
/// - A fixed-size child of a `flex` or `grid` container with `contain: layout`
///   and `contain: size` (whose size and baseline cannot depend on contents).
fn is_independent_boundary(boxes: &[BoxSnapshot], b: usize) -> bool {
    if incremental_is_boundary(boxes, b) {
        return true;
    }
    let bx = &boxes[b];
    let Some(style) = bx.style() else {
        return false;
    };
    let contain = containment(style);
    if !block_container(bx)
        || bx.html_tag() != HtmlTag::Other
        || !contain.layout
        || !matches!(style.get(P::Float), V::Float(Float::None))
        || !matches!(
            style.get(P::Position),
            V::Position(Position::Static | Position::Relative)
        )
    {
        return false;
    }
    let sized = contain.size || (px_length(style.get(P::Width)) && px_length(style.get(P::Height)));
    if !sized {
        return false;
    }
    let clipped =
        contain.paint || (clips(style.get(P::OverflowX)) && clips(style.get(P::OverflowY)));
    let parent_idx = bx.parent();
    let parent_is_flex_grid = parent_idx.is_some_and(|p| is_flex_or_grid_container(&boxes[p]));
    if parent_is_flex_grid {
        // Inside flex/grid, `contain: size` (or fixed px + clipping) guarantees
        // the item's intrinsic contribution and baseline are content-independent.
        if !(contain.size || clipped) {
            return false;
        }
    }
    let mut ancestor_opt = if parent_is_flex_grid {
        parent_idx.and_then(|p| boxes[p].parent())
    } else {
        parent_idx
    };
    while let Some(a) = ancestor_opt {
        let ancestor = &boxes[a];
        let Some(anc_style) = ancestor.style() else {
            return false;
        };
        if !block_container(ancestor)
            || !matches!(anc_style.get(P::Float), V::Float(Float::None))
            || !matches!(
                anc_style.get(P::Position),
                V::Position(Position::Static | Position::Relative | Position::Sticky)
            )
        {
            return false;
        }
        ancestor_opt = ancestor.parent();
    }
    true
}

/// Discover maximal disjoint independent formatting-context subtrees in
/// preorder.
fn discover_independent_boundaries(boxes: &[BoxSnapshot], ends: &[usize]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 1usize; // Skip the document root (index 0) so sibling subtrees partition.
    while i < boxes.len() {
        let end = ends[i];
        if end > i + 1
            && is_independent_boundary(boxes, i)
            && incremental_clean_subtree(boxes, i, end)
        {
            out.push((i, end));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Build the skeleton `BoxTree` with every boundary's descendants omitted.
fn build_skeleton(
    boxes: &[BoxSnapshot],
    boundaries: &[(usize, usize)],
) -> (BoxTree, Vec<usize>, Vec<usize>) {
    let mut orig_to_skel: Vec<Option<usize>> = vec![None; boxes.len()];
    let mut skel_to_orig: Vec<usize> = Vec::new();
    let mut skel_boxes: Vec<BoxSnapshot> = Vec::new();
    let mut boundary_skel_box: Vec<usize> = Vec::with_capacity(boundaries.len());

    let mut b_idx = 0usize;
    let mut i = 0usize;
    while i < boxes.len() {
        let skel_i = skel_boxes.len();
        let orig = &boxes[i];
        let parent = orig.parent().and_then(|p| orig_to_skel[p]);
        let style = orig.shared_style().cloned();
        skel_boxes.push(orig.derived(parent, style, orig.kind(), false));
        orig_to_skel[i] = Some(skel_i);
        skel_to_orig.push(i);

        if b_idx < boundaries.len() && i == boundaries[b_idx].0 {
            boundary_skel_box.push(skel_i);
            let skip_end = boundaries[b_idx].1;
            b_idx += 1;
            i = skip_end;
        } else {
            i += 1;
        }
    }

    (
        BoxTree::from_boxes(skel_boxes),
        skel_to_orig,
        boundary_skel_box,
    )
}

fn verify_subtree_layout(sub: &BlockLayout, before: &BlockFragment) -> bool {
    let Some(&after) = sub.fragments.get(1) else {
        return false;
    };
    if after.source_box != 1
        || after.border != before.border
        || after.padding != before.padding
        || after.content != before.content
        || after.containing_width != before.containing_width
        || sub.lines.iter().any(|l| l.block == 0)
    {
        return false;
    }
    if sub.fragments[2..].iter().any(|f| {
        f.scheme == crate::PositionScheme::Fixed || f.containing_block.is_none_or(|c| c == 0)
    }) {
        return false;
    }
    true
}

#[allow(
    clippy::too_many_arguments,
    reason = "splicing takes original boxes, skeleton, boundaries, subtrees and overflow parameters"
)]
fn splice_boundaries(
    boxes: &[BoxSnapshot],
    skeleton: &BlockLayout,
    skel_to_orig: &[usize],
    boundaries: &[(usize, usize)],
    boundary_skel_frag: &[usize],
    subtrees: &[BlockLayout],
    viewport: CssSize,
    limits: LayoutLimits,
    cancellation: &CancellationToken,
) -> Result<Option<BlockLayout>, FlowError> {
    let k = boundaries.len();
    let skel_frag_len = skeleton.fragments.len();

    // Map each skeleton fragment index to its boundary index (if it is one).
    let mut frag_to_boundary: Vec<Option<usize>> = vec![None; skel_frag_len];
    for (bi, &bf) in boundary_skel_frag.iter().enumerate() {
        frag_to_boundary[bf] = Some(bi);
    }

    // 1. Compute final fragment index mapping.
    let mut skel_frag_map: Vec<usize> = vec![0; skel_frag_len];
    let mut boundary_new_frag: Vec<usize> = vec![0; k];
    let mut total_frags = 0usize;
    for s in 0..skel_frag_len {
        skel_frag_map[s] = total_frags;
        if let Some(bi) = frag_to_boundary[s] {
            boundary_new_frag[bi] = total_frags;
            let added = subtrees[bi].fragments.len().saturating_sub(1);
            total_frags = total_frags.saturating_add(added);
        } else {
            total_frags = total_frags.saturating_add(1);
        }
    }

    // 2. Compute flow-order expansion per boundary.
    let mut boundary_skel_flow: Vec<usize> = Vec::with_capacity(k);
    let mut boundary_flow_delta: Vec<usize> = Vec::with_capacity(k);
    for bi in 0..k {
        let bf = boundary_skel_frag[bi];
        let p = skeleton.fragment_order[bf];
        let sub_count = subtrees[bi].fragment_ends[1]
            .checked_sub(subtrees[bi].fragment_order[1])
            .unwrap_or(1);
        if sub_count == 0 {
            return Ok(None);
        }
        boundary_skel_flow.push(p);
        boundary_flow_delta.push(sub_count - 1);
    }
    let map_skel_flow = |p: usize| -> usize {
        let mut extra = 0usize;
        for bi in 0..k {
            if boundary_skel_flow[bi] < p {
                extra = extra.saturating_add(boundary_flow_delta[bi]);
            }
        }
        p.saturating_add(extra)
    };
    let mut boundary_new_flow_start: Vec<usize> = Vec::with_capacity(k);
    for &p in &boundary_skel_flow {
        boundary_new_flow_start.push(map_skel_flow(p));
    }

    // 3. Merge lines, texts and inline fragments in exact flow-order.
    // Build per-line slices for skeleton texts and inlines.
    let skel_line_count = skeleton.lines.len();
    let mut skel_line_texts: Vec<Vec<usize>> = vec![Vec::new(); skel_line_count];
    for (ti, t) in skeleton.texts.iter().enumerate() {
        if t.line < skel_line_count {
            skel_line_texts[t.line].push(ti);
        }
    }
    let mut skel_line_inlines: Vec<Vec<usize>> = vec![Vec::new(); skel_line_count];
    for (ii, inl) in skeleton.inlines.iter().enumerate() {
        if inl.line < skel_line_count {
            skel_line_inlines[inl.line].push(ii);
        }
    }

    // Order boundaries by their skeleton flow position for linear merge.
    let mut boundary_by_flow: Vec<usize> = (0..k).collect();
    boundary_by_flow.sort_by_key(|&bi| boundary_skel_flow[bi]);

    let mut out_lines = Vec::new();
    let mut out_line_order = Vec::new();
    let mut out_texts = Vec::new();
    let mut out_inlines = Vec::new();

    let mut skel_line_map: Vec<usize> = vec![0; skel_line_count];
    let mut skel_inline_map: Vec<usize> = vec![0; skeleton.inlines.len()];
    let mut sub_line_base: Vec<usize> = vec![0; k];
    let mut sub_inline_base: Vec<usize> = vec![0; k];

    let mut sl = 0usize;
    let mut b_pos = 0usize;

    while sl < skel_line_count || b_pos < k {
        let take_boundary = if b_pos < k {
            if sl >= skel_line_count {
                true
            } else {
                let bi = boundary_by_flow[b_pos];
                boundary_skel_flow[bi] <= skeleton.line_order[sl]
            }
        } else {
            false
        };

        if take_boundary {
            let bi = boundary_by_flow[b_pos];
            b_pos += 1;
            let sub = &subtrees[bi];
            let l0 = out_lines.len();
            let i0 = out_inlines.len();
            sub_line_base[bi] = l0;
            sub_inline_base[bi] = i0;
            let new_bf = boundary_new_frag[bi];
            let b_orig = boundaries[bi].0;
            let sub_flow_origin = sub.fragment_order[1];
            let flow_start = boundary_new_flow_start[bi];

            for (idx_l, l) in sub.lines.iter().enumerate() {
                if l.block == 0 {
                    return Ok(None);
                }
                let mut line = *l;
                line.block = new_bf + l.block - 1;
                out_lines.push(line);
                out_line_order.push(flow_start + (sub.line_order[idx_l] - sub_flow_origin));
            }
            for t in &sub.texts {
                let mut text = t.clone();
                text.line += l0;
                text.source_box = b_orig + text.source_box - 1;
                text.node = boxes[text.source_box].node();
                text.parent = text.parent.map(|p| p + i0);
                out_texts.push(text);
            }
            for inl in &sub.inlines {
                let mut inline = *inl;
                inline.line += l0;
                inline.source_box = b_orig + inline.source_box - 1;
                inline.node = boxes[inline.source_box].node();
                inline.parent = inline.parent.map(|p| p + i0);
                out_inlines.push(inline);
            }
        } else {
            let new_line_idx = out_lines.len();
            skel_line_map[sl] = new_line_idx;
            let mut line = skeleton.lines[sl];
            line.block = skel_frag_map[line.block];
            out_lines.push(line);
            out_line_order.push(map_skel_flow(skeleton.line_order[sl]));

            // Map inline boxes on this line first so text parent pointers can
            // resolve into `skel_inline_map`.
            for &ii in &skel_line_inlines[sl] {
                let new_inl_idx = out_inlines.len();
                skel_inline_map[ii] = new_inl_idx;
                let mut inline = skeleton.inlines[ii];
                inline.line = new_line_idx;
                inline.source_box = skel_to_orig[inline.source_box];
                inline.parent = inline.parent.map(|p| skel_inline_map[p]);
                out_inlines.push(inline);
            }
            for &ti in &skel_line_texts[sl] {
                let mut text = skeleton.texts[ti].clone();
                text.line = new_line_idx;
                text.source_box = skel_to_orig[text.source_box];
                text.parent = text.parent.map(|p| skel_inline_map[p]);
                out_texts.push(text);
            }
            sl += 1;
        }
    }

    // 4. Emit spliced fragments and flow-order arrays in deterministic preorder.
    let mut out_fragments = Vec::with_capacity(total_frags);
    let mut out_fragment_order = Vec::with_capacity(total_frags);
    let mut out_fragment_ends = Vec::with_capacity(total_frags);

    for (s, &boundary_opt) in frag_to_boundary.iter().enumerate() {
        if let Some(bi) = boundary_opt {
            let before = skeleton.fragments[s];
            let sub = &subtrees[bi];
            let b_orig = boundaries[bi].0;
            let new_bf = boundary_new_frag[bi];
            let l0 = sub_line_base[bi];
            let i0 = sub_inline_base[bi];
            let sub_flow_origin = sub.fragment_order[1];
            let flow_start = boundary_new_flow_start[bi];
            let map_sub_frag = |j: usize| {
                if j == 0 { None } else { Some(new_bf + j - 1) }
            };
            let map_sub_box = |sb: usize| b_orig + sb - 1;

            for (j, f) in sub.fragments.iter().enumerate().skip(1) {
                let mut frag = *f;
                let orig_box = map_sub_box(frag.source_box);
                frag.node = boxes[orig_box].node();
                frag.source_box = orig_box;
                if j == 1 {
                    frag.parent = before.parent.map(|p| skel_frag_map[p]);
                    frag.containing_block = before.containing_block.map(|c| skel_frag_map[c]);
                    frag.margin = before.margin;
                    frag.line = before.line.map(|l| skel_line_map[l]);
                    frag.inline_parent = before.inline_parent.map(|ip| skel_inline_map[ip]);
                } else {
                    frag.parent = frag.parent.and_then(map_sub_frag);
                    frag.containing_block = frag.containing_block.and_then(map_sub_frag);
                    frag.line = frag.line.map(|l| l + l0);
                    frag.inline_parent = frag.inline_parent.map(|ip| ip + i0);
                }
                if let Some(st) = frag.sticky.as_mut() {
                    if j == 1 {
                        st.scroll_container = before
                            .sticky
                            .and_then(|bs| bs.scroll_container)
                            .map(|c| skel_frag_map[c]);
                    } else {
                        st.scroll_container = st.scroll_container.and_then(map_sub_frag);
                    }
                }
                if let Some(c) = frag.collapsed.as_mut() {
                    for (b_ref, _) in c.iter_mut().flatten() {
                        *b_ref = map_sub_box(*b_ref);
                    }
                }
                out_fragments.push(frag);
                out_fragment_order.push(flow_start + (sub.fragment_order[j] - sub_flow_origin));
                out_fragment_ends.push(flow_start + (sub.fragment_ends[j] - sub_flow_origin));
            }
        } else {
            let mut frag = skeleton.fragments[s];
            frag.source_box = skel_to_orig[frag.source_box];
            frag.parent = frag.parent.map(|p| skel_frag_map[p]);
            frag.containing_block = frag.containing_block.map(|c| skel_frag_map[c]);
            frag.line = frag.line.map(|l| skel_line_map[l]);
            frag.inline_parent = frag.inline_parent.map(|ip| skel_inline_map[ip]);
            if let Some(st) = frag.sticky.as_mut() {
                st.scroll_container = st.scroll_container.map(|c| skel_frag_map[c]);
            }
            if let Some(c) = frag.collapsed.as_mut() {
                for (b_ref, _) in c.iter_mut().flatten() {
                    *b_ref = skel_to_orig[*b_ref];
                }
            }
            out_fragments.push(frag);
            out_fragment_order.push(map_skel_flow(skeleton.fragment_order[s]));
            out_fragment_ends.push(map_skel_flow(skeleton.fragment_ends[s]));
        }
    }

    // 5. Recompute exact clips, scroll-container overflow and viewport
    //    scrollable area across the assembled fragment tree.
    let containing: Vec<Option<usize>> = out_fragments.iter().map(|f| f.containing_block).collect();
    let fixed: Vec<bool> = out_fragments
        .iter()
        .map(|f| f.scheme == crate::PositionScheme::Fixed)
        .collect();
    let directions: Vec<Direction> = out_fragments
        .iter()
        .map(|f| {
            boxes[f.source_box]
                .style()
                .and_then(|s| match s.get(P::Direction) {
                    V::Direction(d) => Some(*d),
                    _ => None,
                })
                .unwrap_or(Direction::Ltr)
        })
        .collect();
    let root_direction = directions.first().copied().unwrap_or(Direction::Ltr);
    let mut work = Work::new(limits.max_flow_work, cancellation);
    let viewport_scrollable = crate::overflow::assign(
        &mut out_fragments,
        &containing,
        &fixed,
        &directions,
        viewport,
        root_direction,
        &mut work,
    )?;

    Ok(Some(BlockLayout {
        fragments: out_fragments,
        viewport_overflow: skeleton.viewport_overflow,
        viewport_scrollable,
        lines: out_lines,
        texts: out_texts,
        inlines: out_inlines,
        fragment_order: out_fragment_order,
        line_order: out_line_order,
        fragment_ends: out_fragment_ends,
    }))
}

#[derive(Default)]
struct FnvHasher(u64);

impl FnvHasher {
    const fn new() -> Self {
        Self(FNV_OFFSET)
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }
}

/// Deterministic 64-bit hash of a [`ComputedStyle`] for [`LayoutCacheKey::style_hash`].
pub fn hash_style(style: &ComputedStyle) -> u64 {
    use std::fmt::Write as _;

    struct HashWriter(FnvHasher);
    impl std::fmt::Write for HashWriter {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }

    let mut w = HashWriter(FnvHasher::new());
    for &prop in P::ALL {
        let _ = write!(&mut w, "{:?};", style.get(prop));
    }
    if let Some(extras) = style.text_extras() {
        let _ = write!(&mut w, "extras={extras:?};");
    }
    w.0.finish()
}

/// Deterministic 64-bit hash of every box inside `boxes[start..end]`, including
/// relative parent links, box kinds, styles, text content, natural sizes and
/// table spans.
pub fn hash_subtree(boxes: &[BoxSnapshot], start: usize, end: usize) -> u64 {
    use std::fmt::Write as _;

    struct HashWriter(FnvHasher);
    impl std::fmt::Write for HashWriter {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }

    let mut h = FnvHasher::new();
    (end.saturating_sub(start)).hash(&mut h);
    for (offset, bx) in boxes[start..end].iter().enumerate() {
        offset.hash(&mut h);
        bx.parent().and_then(|p| p.checked_sub(start)).hash(&mut h);
        let mut w = HashWriter(FnvHasher(h.0));
        let _ = write!(
            &mut w,
            "{:?};{:?};{:?};{:?};",
            bx.kind(),
            bx.html_tag(),
            bx.natural_size(),
            bx.table_span()
        );
        h = w.0;
        bx.requires_special_layout().hash(&mut h);
        bx.is_outside_marker().hash(&mut h);
        bx.is_column_wrapper().hash(&mut h);
        bx.language().hash(&mut h);
        bx.text().len().hash(&mut h);
        for &u in bx.text() {
            u.hash(&mut h);
        }
        if let Some(style) = bx.style() {
            1u8.hash(&mut h);
            hash_style(style).hash(&mut h);
        } else {
            0u8.hash(&mut h);
        }
    }
    h.finish()
}
