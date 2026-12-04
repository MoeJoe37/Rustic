//! Parallel style resolution (`perf.style`, PERF-06; ADR 0121).
//!
//! A whole-document style walk ([`crate::style_tree`] and friends, the
//! first [`crate::StyledDocument`] walk) of at least
//! [`StyleOptions::parallel_min_elements`] elements is precomputed here
//! before the sequential walk runs:
//!
//! 1. the flat tree is listed in preorder with each element's parent;
//! 2. the main thread styles the root element, then descends into the
//!    dominant child (`html` → `body` → a wrapper) until the remaining
//!    work is split over several independent sibling subtrees;
//! 3. those subtrees are bin-packed onto at most [`StyleOptions::threads`]
//!    scoped threads ([`std::thread::scope`]); each worker has its own
//!    match cache, ancestor Bloom filter and style-sharing cache and reads
//!    the document, the cascade and the prefix styles immutably;
//! 4. the sequential walk ([`crate::walk`]) takes each precomputed style
//!    in preorder, so the result order, the animation controller and
//!    `css.invalidation` bookkeeping stay on the calling thread.
//!
//! Every input a worker reads is the one the sequential cascade reads
//! (same parent style, same root style, same declarations), so the output
//! is identical; `tests/m12_parallel_style.rs` checks that against
//! [`StyleOptions::reference`] (no Bloom filter, no sharing, no threads)
//! on the repository's WPT and corpus pages and after invalidation
//! sequences. The pre-pass is skipped (the sequential walk does all the
//! work) for documents with shadow roots, for cascades with `@container`
//! rules (container sizes and styles are read along the walk), for scoped
//! `querySelector` contexts and below the threshold.

use std::collections::{HashMap, HashSet};

use rustic_css::CssParser;
use rustic_dom::{Document, DomError, NodeId};

use crate::bloom::AncestorFilter;
use crate::cascade::CascadeCore;
use crate::matching::MatchCache;
use crate::sharing::{NO_CHAIN, ShareCache, SharePolicy};
use crate::walk::{Cascader, inputs};
use crate::{
    Cascade, ComputeContext, ComputedStyle, ContainerSize, DomElement, ElementStyle, ElementView,
    MatchContext, TreeScope,
};

/// Worker threads at most, whatever the machine offers.
pub const MAX_STYLE_THREADS: usize = 16;

/// Whole-document walks with fewer elements stay sequential: spawning
/// threads costs more than styling a small page.
pub const DEFAULT_PARALLEL_MIN_ELEMENTS: usize = 1024;

/// Shareable styles kept per walk (and per worker) at most.
pub const DEFAULT_MAX_SHARED_STYLES: usize = 1 << 16;

/// How a style walk may accelerate itself. Every setting gives the same
/// styles; [`Self::reference`] turns everything off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StyleOptions {
    /// Reject descendant and child selectors with the ancestor Bloom filter.
    pub bloom: bool,
    /// Share styles between elements with equal matching inputs.
    pub sharing: bool,
    /// Worker threads for the parallel pre-pass (1 for none), at most
    /// [`MAX_STYLE_THREADS`].
    pub threads: usize,
    /// Fewest elements for the parallel pre-pass.
    pub parallel_min_elements: usize,
    /// Shareable styles kept per walk or worker at most.
    pub max_shared_styles: usize,
}

impl Default for StyleOptions {
    /// Everything on, with up to as many threads as the machine has cores
    /// (capped at [`MAX_STYLE_THREADS`]).
    fn default() -> Self {
        let threads = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(MAX_STYLE_THREADS);
        Self {
            bloom: true,
            sharing: true,
            threads,
            parallel_min_elements: DEFAULT_PARALLEL_MIN_ELEMENTS,
            max_shared_styles: DEFAULT_MAX_SHARED_STYLES,
        }
    }
}

impl StyleOptions {
    /// The plain sequential cascade of every element: the reference the
    /// accelerated walk must equal.
    pub fn reference() -> Self {
        Self {
            bloom: false,
            sharing: false,
            threads: 1,
            parallel_min_elements: usize::MAX,
            max_shared_styles: 0,
        }
    }
}

/// What one style walk did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StyleStats {
    /// Elements visited.
    pub elements: usize,
    /// Elements that went through the cascade (on any thread).
    pub cascaded: usize,
    /// Elements that copied a shared style (on any thread).
    pub shared: usize,
    /// Elements whose style the parallel pre-pass computed and the walk took.
    pub precomputed: usize,
    /// Selectors rejected by the ancestor Bloom filter.
    pub bloom_rejections: u64,
    /// Threads that styled elements (1 when the walk was sequential).
    pub threads: usize,
}

/// One element of the flat tree, in preorder.
#[derive(Clone, Copy, Debug)]
struct Flat {
    id: NodeId,
    depth: usize,
    parent: Option<usize>,
    /// Exclusive end of its subtree.
    end: usize,
}

/// Precomputed styles by element ordinal (preorder position).
pub(crate) struct Precomputed {
    styles: Vec<Option<(ElementStyle, u64)>>,
}

impl Precomputed {
    /// The style of the element at `ordinal` and its style id, once.
    pub(crate) fn take(&mut self, ordinal: usize) -> Option<(ElementStyle, u64)> {
        self.styles.get_mut(ordinal).and_then(Option::take)
    }
}

/// What every worker reads.
struct Shared<'w> {
    document: &'w Document,
    nodes: &'w [Flat],
    core: &'w CascadeCore,
    parser: &'w CssParser,
    compute: &'w ComputeContext,
    html_document: bool,
    quirks: bool,
    blocked_inline: &'w HashSet<NodeId>,
    policy: &'w SharePolicy,
    options: &'w StyleOptions,
}

/// One thread's caches.
struct Worker<'a> {
    cache: MatchCache<DomElement<'a>>,
    share: ShareCache<'a>,
    stats: StyleStats,
}

/// What [`Worker::style`] found for an element.
enum Outcome {
    /// Copy the style at this output index (style id, chain).
    Share(usize, u64, u32),
    /// A newly cascaded style (style id, chain).
    New(Box<ElementStyle>, u64, u32),
}

impl<'a> Worker<'a> {
    fn new(range: u64, options: &StyleOptions) -> Self {
        Self {
            cache: MatchCache::default(),
            share: ShareCache::new(range << 40, options.max_shared_styles),
            stats: StyleStats::default(),
        }
    }

    /// Style element `index` under `parent` (its style, style id and
    /// chain), with `root` the root element's style (`None` for the root
    /// itself). A shareable new style is offered at output index `at`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the cascade's inputs are independent"
    )]
    fn style(
        &mut self,
        s: &Shared<'a>,
        index: usize,
        parent: Option<(&ComputedStyle, u64, u32)>,
        root: Option<&ComputedStyle>,
        bloom: Option<&AncestorFilter>,
        at: usize,
        same: &dyn Fn(usize, &ComputedStyle) -> bool,
    ) -> Outcome {
        let flat = s.nodes[index];
        let element = DomElement::new(s.document, flat.id).expect("listed elements are live");
        let chain = match parent {
            _ if !s.policy.enabled() => NO_CHAIN,
            Some((_, _, NO_CHAIN)) => NO_CHAIN,
            parent => self.share.chain(parent.map_or(NO_CHAIN, |p| p.2), &element),
        };
        let is_root = element.is_root() || root.is_none();
        let parent_style_id = parent.map_or(0, |p| p.1);
        let eligible = !is_root && chain != NO_CHAIN && s.policy.eligible(&element);
        if eligible {
            if let Some((from, id)) = self.share.find(chain, parent_style_id) {
                self.stats.shared += 1;
                return Outcome::Share(from, id, chain);
            }
        }
        self.stats.cascaded += 1;
        let cx = MatchContext {
            html_document: s.html_document,
            quirks: s.quirks,
            scope: None,
        };
        let cascader = Cascader {
            core: s.core,
            parser: s.parser,
            cx: &cx,
            compute: s.compute,
            cache: &self.cache,
        };
        let style_attribute = element
            .attributes()
            .find(|a| a.namespace.is_none() && a.local == "style")
            .map(|a| String::from_utf16_lossy(a.value))
            .filter(|_| !s.blocked_inline.contains(&flat.id));
        let parsed = cascader.parse(&element, style_attribute);
        let inputs = inputs(&parsed, TreeScope::document(), None, &[]);
        let parent_style = parent.map(|p| p.0);
        let (specified, computed) = cascader.style(
            element,
            &inputs,
            &parsed.extras,
            parent_style,
            root,
            is_root,
            bloom,
            &mut self.stats.bloom_rejections,
        );
        let (before, after) = cascader.pseudos(
            element,
            &inputs,
            &computed,
            root,
            bloom,
            &mut self.stats.bloom_rejections,
        );
        let style = ElementStyle::from_parts(
            flat.id,
            specified,
            computed,
            parsed.diagnostics,
            before,
            after,
        );
        let similar = (!eligible && !is_root)
            .then(|| self.share.find(chain, parent_style_id))
            .flatten()
            .filter(|&(index, _)| same(index, &style.computed));
        let id = similar.map_or_else(|| self.share.fresh_id(), |(_, id)| id);
        if !is_root {
            self.share.offer(chain, parent_style_id, at, id);
        }
        Outcome::New(Box::new(style), id, chain)
    }
}

/// The flat tree's elements under `root` in preorder, as the walk visits
/// them, or `None` when some element other than the first has no parent
/// element (then the pre-pass is skipped).
fn flat_elements(document: &Document, root: NodeId) -> Result<Option<Vec<Flat>>, DomError> {
    let slots = document.slot_map()?;
    let mut out: Vec<Flat> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for (id, depth) in slots.flat_walk(root)? {
        while stack.last().is_some_and(|&(d, _)| d >= depth) {
            stack.pop();
        }
        if DomElement::new(document, id).is_none() {
            continue;
        }
        let parent = stack
            .last()
            .filter(|&&(d, _)| d + 1 == depth)
            .map(|&(_, index)| index);
        if parent.is_none() && !out.is_empty() {
            return Ok(None);
        }
        let index = out.len();
        out.try_reserve(1).map_err(|_| DomError::AllocationFailed)?;
        out.push(Flat {
            id,
            depth,
            parent,
            end: index + 1,
        });
        stack.push((depth, index));
    }
    for i in (1..out.len()).rev() {
        if let Some(p) = out[i].parent {
            out[p].end = out[p].end.max(out[i].end);
        }
    }
    Ok(Some(out))
}

fn children(nodes: &[Flat], parent: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = parent + 1;
    while at < nodes[parent].end {
        out.push(at);
        at = nodes[at].end;
    }
    out
}

fn size(nodes: &[Flat], index: usize) -> usize {
    nodes[index].end - index
}

/// The chain id of `index`'s parent, interned in `worker`.
fn parent_chain<'a>(s: &Shared<'a>, worker: &mut Worker<'a>, index: usize) -> u32 {
    if !s.policy.enabled() {
        return NO_CHAIN;
    }
    let mut ancestors = Vec::new();
    let mut at = s.nodes[index].parent;
    while let Some(a) = at {
        ancestors.push(a);
        at = s.nodes[a].parent;
    }
    let mut chain = NO_CHAIN;
    for (n, &a) in ancestors.iter().rev().enumerate() {
        if n > 0 && chain == NO_CHAIN {
            return NO_CHAIN;
        }
        let element = DomElement::new(s.document, s.nodes[a].id).expect("live ancestor");
        chain = worker.share.chain(chain, &element);
    }
    chain
}

fn bloom_above(s: &Shared<'_>, index: usize) -> Option<AncestorFilter> {
    s.options.bloom.then(|| {
        AncestorFilter::with_ancestors(
            s.nodes[index]
                .parent
                .and_then(|p| DomElement::new(s.document, s.nodes[p].id)),
        )
    })
}

/// Style the subtrees rooted at `roots` on one thread; `range` keeps its
/// style ids apart from every other thread's.
fn style_subtrees(
    s: &Shared<'_>,
    range: u64,
    roots: &[usize],
    prefix: &[Option<(ElementStyle, u64)>],
) -> (Vec<(usize, ElementStyle, u64)>, StyleStats) {
    let mut worker = Worker::new(range, s.options);
    let mut produced: Vec<(usize, ElementStyle, u64)> = Vec::new();
    let mut chains: Vec<u32> = Vec::new();
    let root_style = prefix[0].as_ref().map(|(style, _)| &style.computed);
    for &subtree in roots {
        let end = s.nodes[subtree].end;
        let base = produced.len();
        let outer_chain = parent_chain(s, &mut worker, subtree);
        let mut bloom = bloom_above(s, subtree);
        let mut open: Vec<usize> = Vec::new();
        for index in subtree..end {
            let depth = s.nodes[index].depth;
            while open.last().is_some_and(|&d| d >= depth) {
                open.pop();
                if let Some(bloom) = bloom.as_mut() {
                    bloom.pop();
                }
            }
            let parent = s.nodes[index].parent.map(|p| {
                if p >= subtree {
                    let (_, style, id) = &produced[base + p - subtree];
                    (&style.computed, *id, chains[base + p - subtree])
                } else {
                    let (style, id) = prefix[p].as_ref().expect("prefix parent styled");
                    (&style.computed, *id, outer_chain)
                }
            });
            let at = produced.len();
            let same =
                |from: usize, computed: &ComputedStyle| produced[from].1.computed == *computed;
            let outcome = worker.style(s, index, parent, root_style, bloom.as_ref(), at, &same);
            let (style, id, chain) = match outcome {
                Outcome::Share(from, id, chain) => (
                    produced[from].1.clone_for_node(s.nodes[index].id),
                    id,
                    chain,
                ),
                Outcome::New(style, id, chain) => (*style, id, chain),
            };
            chains.push(chain);
            produced.push((index, style, id));
            open.push(depth);
            if let Some(bloom) = bloom.as_mut() {
                if let Some(element) = DomElement::new(s.document, s.nodes[index].id) {
                    bloom.push(&element);
                }
            }
        }
    }
    worker.stats.threads = 1;
    (produced, worker.stats)
}

/// Which elements' `style` attributes the document's CSP blocks: the
/// policy is not shared with workers, so it is asked here.
fn blocked_inline(document: &Document, nodes: &[Flat], cascade: &Cascade) -> HashSet<NodeId> {
    let mut blocked = HashSet::new();
    if !cascade.has_inline_policy() {
        return blocked;
    }
    for flat in nodes {
        let Some(element) = DomElement::new(document, flat.id) else {
            continue;
        };
        if let Some(attr) = element
            .attributes()
            .find(|a| a.namespace.is_none() && a.local == "style")
        {
            if !cascade.allows_style_attribute(&String::from_utf16_lossy(attr.value)) {
                blocked.insert(flat.id);
            }
        }
    }
    blocked
}

type Slot = Option<(ElementStyle, u64)>;

/// Run the parallel pre-pass for a whole-document walk (module docs), or
/// return `None` when the walk should do all the work itself.
#[expect(
    clippy::too_many_arguments,
    reason = "the walk's inputs are independent"
)]
pub(crate) fn precompute(
    document: &Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'_>>,
    compute: &ComputeContext,
    sizes: &HashMap<NodeId, ContainerSize>,
    options: &StyleOptions,
    stats: &mut StyleStats,
) -> Result<Option<Precomputed>, DomError> {
    let threads = options.threads.clamp(1, MAX_STYLE_THREADS);
    let core = cascade.core();
    if threads < 2
        || cx.scope.is_some()
        || document.has_shadow_roots()
        || core.has_container_queries()
        || !sizes.is_empty()
    {
        return Ok(None);
    }
    let Some(nodes) = flat_elements(document, root)? else {
        return Ok(None);
    };
    if nodes.len() < options.parallel_min_elements.max(2) {
        return Ok(None);
    }
    let blocked = blocked_inline(document, &nodes, cascade);
    let policy = SharePolicy::new(core, !options.sharing);
    let shared = Shared {
        document,
        nodes: &nodes,
        core,
        parser,
        compute,
        html_document: cx.html_document,
        quirks: cx.quirks,
        blocked_inline: &blocked,
        policy: &policy,
        options,
    };

    // The prefix on this thread: the root, then dominant children.
    let mut slots: Vec<Slot> = Vec::new();
    slots
        .try_reserve_exact(nodes.len())
        .map_err(|_| DomError::AllocationFailed)?;
    slots.resize_with(nodes.len(), || None);
    let mut main = Worker::new(1, options);
    let mut prefix_chains: HashMap<usize, u32> = HashMap::new();
    let mut style_prefix = |index: usize, slots: &mut Vec<Slot>| {
        let root_style = (index != 0)
            .then(|| slots[0].as_ref().map(|(style, _)| &style.computed))
            .flatten();
        let parent = shared.nodes[index].parent.and_then(|p| {
            let (style, id) = slots[p].as_ref()?;
            Some((&style.computed, *id, prefix_chains[&p]))
        });
        let bloom = bloom_above(&shared, index);
        // Nothing is offered to later prefix elements with a usable
        // index, and the prefix is never shared from.
        let (style, id, chain) = match main.style(
            &shared,
            index,
            parent,
            root_style,
            bloom.as_ref(),
            usize::MAX,
            &|_, _| false,
        ) {
            Outcome::New(style, id, chain) => (*style, id, chain),
            Outcome::Share(..) => return false,
        };
        prefix_chains.insert(index, chain);
        slots[index] = Some((style, id));
        true
    };
    if !style_prefix(0, &mut slots) {
        return Ok(None);
    }
    let mut frontier = children(&nodes, 0);
    for _ in 0..8 {
        let remaining: usize = frontier.iter().map(|&i| size(&nodes, i)).sum();
        let Some((position, &largest)) = frontier
            .iter()
            .enumerate()
            .max_by_key(|&(_, &i)| size(&nodes, i))
        else {
            break;
        };
        // Enough independent pieces: no subtree holds over half the work.
        if frontier.len() >= threads && size(&nodes, largest) * 2 <= remaining {
            break;
        }
        if size(&nodes, largest) <= 1 || !style_prefix(largest, &mut slots) {
            break;
        }
        frontier.splice(position..=position, children(&nodes, largest));
    }
    stats.cascaded += main.stats.cascaded;
    stats.bloom_rejections += main.stats.bloom_rejections;
    if frontier.len() < 2 {
        // Nothing to split: the walk takes the prefix only.
        return Ok(Some(Precomputed { styles: slots }));
    }

    // Longest subtree first onto the least loaded bucket.
    let mut order = frontier;
    order.sort_by_key(|&i| (std::cmp::Reverse(size(&nodes, i)), i));
    let workers = threads.min(order.len());
    let mut buckets: Vec<(usize, Vec<usize>)> = vec![(0, Vec::new()); workers];
    for index in order {
        if let Some(bucket) = buckets.iter_mut().min_by_key(|(load, _)| *load) {
            bucket.0 += size(&nodes, index);
            bucket.1.push(index);
        }
    }
    for bucket in &mut buckets {
        bucket.1.sort_unstable();
    }
    let prefix_ref = &slots;
    let shared_ref = &shared;
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = buckets
            .iter()
            .enumerate()
            .map(|(n, (_, roots))| {
                let range = 2 + n as u64;
                std::thread::Builder::new()
                    .name("rustic-style".into())
                    .spawn_scoped(scope, move || {
                        style_subtrees(shared_ref, range, roots, prefix_ref)
                    })
                    .ok()
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.map(std::thread::ScopedJoinHandle::join))
            .collect()
    });
    let mut threads_used = 1;
    let mut produced_all = Vec::new();
    for (result, (_, roots)) in results.into_iter().zip(&buckets) {
        let (produced, worker_stats) = match result {
            Some(Ok(done)) => {
                threads_used += 1;
                done
            }
            Some(Err(panic)) => std::panic::resume_unwind(panic),
            // A thread that could not start: style its share here.
            None => style_subtrees(&shared, 1 << 20, roots, &slots),
        };
        stats.cascaded += worker_stats.cascaded;
        stats.shared += worker_stats.shared;
        stats.bloom_rejections += worker_stats.bloom_rejections;
        produced_all.push(produced);
    }
    for (index, style, id) in produced_all.into_iter().flatten() {
        slots[index] = Some((style, id));
    }
    stats.threads = threads_used;
    Ok(Some(Precomputed { styles: slots }))
}
