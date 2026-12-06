//! The style walk behind [`crate::style_tree`], [`crate::style_tree_animated`]
//! and [`crate::StyledDocument`] (`perf.style`, PERF-06).
//!
//! The walk visits the flat tree in preorder and styles each element from
//! its rendered parent. Three accelerators keep its output identical to a
//! plain cascade of every element ([`StyleOptions::reference`]):
//!
//! - the ancestor Bloom filter ([`crate::bloom`]) rejects descendant and
//!   child selectors whose ancestors cannot match;
//! - style sharing ([`crate::sharing`]) copies the style of an earlier
//!   element with the same ancestor chain and parent style;
//! - for a whole-document walk above a size threshold, the parallel
//!   pre-pass ([`crate::parallel`]) styles independent subtrees on worker
//!   threads first; the walk then takes each element's precomputed style
//!   while its parent's (and the root's) final style is the one the
//!   pre-pass assumed, which is every element unless an animation or
//!   transition changed an ancestor.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rustic_css::{
    CssParser, Display, PropertyDeclaration, PropertyId, PropertyValue, PseudoElement,
};
use rustic_dom::{Document, DomError, Element, NodeId};

use crate::bloom::AncestorFilter;
use crate::cascade::CascadeCore;
use crate::matching::MatchCache;
use crate::parallel::{StyleOptions, StyleStats};
use crate::sharing::{NO_CHAIN, ShareCache, SharePolicy};
use crate::sheet::parse_style_attribute_with_extras_quirks;
use crate::text_extras::ExtraDeclaration;
use crate::{
    AnimationController, Cascade, ComputeContext, ComputedStyle, ContainerInfo, ContainerSize,
    DomElement, ElementStyle, ElementView, KeyframesRule, MatchContext, SpecifiedStyle,
    StyleDiagnostic, StyleInputs, TreeContext, TreeScope, parse_style_attribute,
    resolve_declaration_urls, shadow_tree_context,
};

/// Styles kept from an earlier walk and what has to be recomputed; see
/// [`crate::StyledDocument`].
pub(crate) struct Reuse<'r> {
    /// The earlier styles with the style parent (parent element or host)
    /// each had then.
    pub previous: HashMap<NodeId, (ElementStyle, Option<NodeId>)>,
    pub dirty: &'r Dirty,
}

/// Elements whose styles may be stale.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Dirty {
    /// Everything.
    pub all: bool,
    /// These elements themselves.
    pub elements: HashSet<NodeId>,
    /// These elements and everything below them (shadow trees included).
    pub subtrees: HashSet<NodeId>,
    /// Children were inserted or moved somewhere: walk the tree to find
    /// elements without a style or with a new style parent.
    pub children: bool,
}

impl Dirty {
    pub fn is_clean(&self) -> bool {
        !self.all && !self.children && self.elements.is_empty() && self.subtrees.is_empty()
    }
}

pub(crate) struct Walked {
    pub styles: Vec<ElementStyle>,
    /// Style parents in the same order as `styles`.
    pub parents: Vec<Option<NodeId>>,
    /// How many elements were styled again (not kept from `reuse`).
    pub recomputed: usize,
    /// What the accelerators did.
    pub stats: StyleStats,
}

/// One styled ancestor on the current path.
#[derive(Clone, Copy)]
struct PathEntry {
    depth: usize,
    index: usize,
    /// Everything below must be recomputed (a dirty subtree).
    subtree: bool,
    /// Its computed style changed, so its children must be recomputed.
    changed: bool,
    /// It or an ancestor has `display: none`, so it is not rendered and
    /// runs no animations.
    hidden: bool,
    /// Its sharing chain id ([`crate::sharing`]).
    chain: u32,
    /// Its style id: equal ids are equal styles.
    style_id: u64,
    /// Its final style is the one the parallel pre-pass computed for it.
    exact: bool,
}

/// Resolve stylesheet scope through DOM ownership, independently of the
/// inheritance path in the rendered tree.
pub(crate) fn style_scope<'a>(
    element: DomElement<'a>,
    scopes: &mut HashMap<NodeId, TreeScope<DomElement<'a>>>,
) -> Result<TreeScope<DomElement<'a>>, DomError> {
    let document = element.document();
    if !document.has_shadow_roots() {
        return Ok(TreeScope::document());
    }
    let mut at = element.id();
    let mut nearest = None;
    let mut depth = 0;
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
            break TreeScope::document();
        };
        nearest.get_or_insert((at, host));
        depth += 1;
        at = host;
    };
    let scope = nearest.map_or(inherited, |(root, host)| TreeScope {
        context: shadow_tree_context(root),
        host: DomElement::new(document, host),
        depth: inherited.depth + depth,
    });
    scopes
        .try_reserve(1)
        .map_err(|_| DomError::AllocationFailed)?;
    scopes.insert(element.id(), scope);
    Ok(scope)
}

/// Enclosing stylesheet contexts, needed only when resolving a keyframe name.
fn outer_style_contexts(host: DomElement<'_>) -> Vec<TreeContext> {
    let document = host.document();
    let mut at = host.id();
    let mut out = Vec::new();
    loop {
        let node = document.node(at).expect("live stylesheet scope");
        if let Some(parent) = node.parent() {
            at = parent;
        } else if let Some(outer) = node.shadow_host() {
            out.push(shadow_tree_context(at));
            at = outer;
        } else {
            out.push(TreeContext::DOCUMENT);
            return out;
        }
    }
}

pub(crate) fn is_display_none(style: &ComputedStyle) -> bool {
    matches!(
        style.get(PropertyId::Display),
        PropertyValue::Display(Display::None)
    )
}

/// An element's declarations from its `style` attribute and presentational
/// hints.
#[derive(Default)]
pub(crate) struct Parsed {
    pub inline: Vec<PropertyDeclaration>,
    pub extras: Vec<ExtraDeclaration>,
    pub diagnostics: Vec<StyleDiagnostic>,
    pub hints: Vec<PropertyDeclaration>,
}

/// The cascade inputs of an element from its parsed declarations.
pub(crate) fn inputs<'i, 'a>(
    parsed: &'i Parsed,
    scope: TreeScope<DomElement<'a>>,
    shadow_root: Option<TreeContext>,
    containers: &'i [ContainerInfo<'i, DomElement<'a>>],
) -> StyleInputs<'i, DomElement<'a>> {
    StyleInputs {
        style_attribute: &parsed.inline,
        presentational_hints: &parsed.hints,
        scope,
        shadow_root,
        containers,
        ..StyleInputs::document()
    }
}

/// The cascade of one element, shared by the sequential walk and the
/// parallel workers (each with its own match cache).
pub(crate) struct Cascader<'w, 'a> {
    pub core: &'w CascadeCore,
    pub parser: &'w CssParser,
    pub cx: &'w MatchContext<DomElement<'a>>,
    pub compute: &'w ComputeContext,
    pub cache: &'w MatchCache<DomElement<'a>>,
}

impl<'a> Cascader<'_, 'a> {
    /// Parse `element`'s `style` attribute (already checked against the
    /// document's policy) and presentational hints.
    pub fn parse(&self, element: &DomElement<'a>, style_attribute: Option<String>) -> Parsed {
        let quirks = self.cx.quirks || crate::html::is_quirks_mode(element.document());
        let (mut inline, extras, diagnostics) = match style_attribute {
            Some(source) => parse_style_attribute_with_extras_quirks(self.parser, &source, quirks)
                .unwrap_or_default(),
            None => Default::default(),
        };
        if let Some(base) = self.core.document_base_url() {
            resolve_declaration_urls(&mut inline, base);
        }
        let hint_source = crate::hints::presentational_hints(element);
        let mut hints = if hint_source.is_empty() {
            Vec::new()
        } else {
            parse_style_attribute(self.parser, &hint_source)
                .map(|(declarations, _)| declarations)
                .unwrap_or_default()
        };
        if let Some(base) = self.core.document_base_url() {
            resolve_declaration_urls(&mut hints, base);
        }
        Parsed {
            inline,
            extras,
            diagnostics,
            hints,
        }
    }

    /// The specified and computed style for `inputs`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the cascade's inputs are independent"
    )]
    pub fn style(
        &self,
        element: DomElement<'a>,
        inputs: &StyleInputs<'_, DomElement<'a>>,
        extras: &[ExtraDeclaration],
        parent: Option<&ComputedStyle>,
        root: Option<&ComputedStyle>,
        is_root: bool,
        bloom: Option<&AncestorFilter>,
        rejections: &mut u64,
    ) -> (SpecifiedStyle, ComputedStyle) {
        let specified = self.core.specified_style_cached_with_bloom(
            element,
            self.cx,
            inputs,
            extras,
            parent,
            self.cache,
            bloom,
            Some(rejections),
        );
        let computed = ComputedStyle::compute(&specified, parent, root, is_root, self.compute);
        (specified, computed)
    }

    /// The generated `::before` and `::after` styles of an element with
    /// `computed` style.
    pub fn pseudos(
        &self,
        element: DomElement<'a>,
        inputs: &StyleInputs<'_, DomElement<'a>>,
        computed: &ComputedStyle,
        root: Option<&ComputedStyle>,
        bloom: Option<&AncestorFilter>,
        rejections: &mut u64,
    ) -> (Option<Box<ComputedStyle>>, Option<Box<ComputedStyle>>) {
        if !self.core.has_before_after_rules() || is_display_none(computed) {
            return (None, None);
        }
        let root_ref = root.or(Some(computed));
        let mut one = |pseudo: PseudoElement| {
            let spec = self.core.specified_pseudo_style_cached_with_bloom(
                element,
                pseudo,
                self.cx,
                inputs,
                computed,
                self.cache,
                bloom,
                Some(&mut *rejections),
            )?;
            let c = ComputedStyle::compute(&spec, Some(computed), root_ref, false, self.compute);
            if is_display_none(&c) || !c.effective_text_extras().content.generates_pseudo() {
                return None;
            }
            Some(Box::new(c))
        };
        let before = one(PseudoElement::Before);
        let after = one(PseudoElement::After);
        (before, after)
    }
}

/// The walk; with `reuse`, an element keeps its earlier style unless it is
/// dirty, has a new style parent, or its parent (or the root) got a
/// different computed style. With `@container` rules in the cascade, a
/// changed computed style restyles the whole subtree, since any descendant
/// may query it. With `animations`, each element's style goes through the
/// controller (see [`crate::style_tree_animated`]).
#[expect(
    clippy::too_many_arguments,
    reason = "the walk's inputs are independent"
)]
pub(crate) fn style_walk<'a>(
    document: &'a Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    (compute, sizes): (&ComputeContext, &HashMap<NodeId, ContainerSize>),
    mut reuse: Option<Reuse<'_>>,
    mut animations: Option<&mut AnimationController>,
    options: &StyleOptions,
) -> Result<Walked, DomError> {
    let core = cascade.core();
    let container_queries = core.has_container_queries();
    let has_shadow_roots = document.has_shadow_roots();
    let mut stats = StyleStats {
        threads: 1,
        ..StyleStats::default()
    };
    // A whole-document walk may be precomputed in parallel.
    let mut pre = match reuse {
        None => crate::parallel::precompute(
            document, root, cascade, parser, cx, compute, sizes, options, &mut stats,
        )?,
        Some(_) => None,
    };
    let mut out: Vec<ElementStyle> = Vec::new();
    let mut parents: Vec<Option<NodeId>> = Vec::new();
    let mut recomputed = 0usize;
    let mut path: Vec<PathEntry> = Vec::new();
    let mut root_style: Option<usize> = None;
    // A changed root style changes `rem` and friends everywhere.
    let mut root_changed = false;
    // The root's final style is the precomputed one.
    let mut root_exact = true;
    // The tree and the cascade stay borrowed and unchanged for the whole
    // restyle, so match results can be shared.
    let cache = MatchCache::default();
    let cascader = Cascader {
        core,
        parser,
        cx,
        compute,
        cache: &cache,
    };
    let policy = SharePolicy::new(
        core,
        !options.sharing || has_shadow_roots || cx.scope.is_some(),
    );
    let mut share = ShareCache::new(0, options.max_shared_styles);
    let mut bloom = (options.bloom && !has_shadow_roots).then(|| {
        AncestorFilter::with_ancestors(
            DomElement::new(document, root).and_then(|e| e.parent_element()),
        )
    });
    let slots = document.slot_map()?;
    let mut scopes = HashMap::new();
    let mut ordinal = 0usize;
    for (id, depth) in slots.flat_walk(root)? {
        while path.last().is_some_and(|e| e.depth >= depth) {
            path.pop();
            if let Some(bloom) = bloom.as_mut() {
                bloom.pop();
            }
        }
        let Some(element) = DomElement::new(document, id) else {
            continue;
        };
        let element_ordinal = ordinal;
        ordinal += 1;
        stats.elements += 1;
        let scope = style_scope(element, &mut scopes)?;
        // Only a direct parent element (or host) passes its style on.
        let parent_entry = path.last().copied().filter(|e| e.depth + 1 == depth);
        let parent_id = parent_entry.map(|e| out[e.index].node);
        let shadow_root = element.element_ref().and_then(Element::shadow_root);
        let chain = match parent_entry {
            _ if !policy.enabled() => NO_CHAIN,
            Some(e) if e.chain == NO_CHAIN => NO_CHAIN,
            parent => share.chain(parent.map_or(NO_CHAIN, |e| e.chain), &element),
        };

        let mut subtree = parent_entry.is_some_and(|e| e.subtree);
        let kept = match reuse.as_mut() {
            None => None,
            Some(reuse) => {
                subtree |= reuse.dirty.subtrees.contains(&id);
                let must = reuse.dirty.all
                    || subtree
                    || root_changed
                    || parent_entry.is_some_and(|e| e.changed)
                    || reuse.dirty.elements.contains(&id);
                match reuse.previous.remove(&id) {
                    Some((style, old_parent)) if !must && old_parent == parent_id => {
                        Some(Ok(style))
                    }
                    Some((style, old_parent)) => {
                        // A moved element is styled afresh, with its subtree.
                        subtree |= old_parent != parent_id;
                        Some(Err(Some(style)))
                    }
                    None => {
                        subtree = true;
                        Some(Err(None))
                    }
                }
            }
        };
        let (style, changed, style_id, exact) = match kept {
            Some(Ok(style)) => (style, false, share.fresh_id(), false),
            other => {
                let previous = match other {
                    Some(Err(previous)) => previous,
                    _ => None,
                };
                recomputed += 1;
                let is_root = element.is_root() || root_style.is_none();
                let parent = parent_entry.map(|e| &out[e.index].computed);
                let root_computed = root_style.map(|i| &out[i].computed);
                let parent_style_id = parent_entry.map_or(0, |e| e.style_id);
                let eligible = !is_root && chain != NO_CHAIN && policy.eligible(&element);
                // The style attribute and hints, parsed at most once.
                let parsed: OnceCell<Parsed> = OnceCell::new();
                let parse = || {
                    let style_attribute = element
                        .attributes()
                        .find(|a| a.namespace.is_none() && a.local == "style")
                        .map(|a| String::from_utf16_lossy(a.value))
                        .filter(|source| cascade.allows_style_attribute(source));
                    cascader.parse(&element, style_attribute)
                };
                let containers: Vec<ContainerInfo<'_, DomElement<'a>>> = if container_queries {
                    path.iter()
                        .filter_map(|e| {
                            let ancestor = &out[e.index];
                            Some(ContainerInfo {
                                element: DomElement::new(document, ancestor.node)?,
                                style: &ancestor.computed,
                                size: sizes.get(&ancestor.node).copied(),
                            })
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let shadow_context = shadow_root.map(shadow_tree_context);

                // The base style: precomputed, shared, or cascaded.
                let precomputed = pre
                    .as_mut()
                    .and_then(|pre| pre.take(element_ordinal))
                    .filter(|_| root_exact && parent_entry.is_none_or(|e| e.exact));
                let shared = if precomputed.is_none() && eligible {
                    share.find(chain, parent_style_id)
                } else {
                    None
                };
                let (base, base_id, from_pre) = if let Some((style, base_id)) = precomputed {
                    stats.precomputed += 1;
                    (style, base_id, true)
                } else if let Some((index, base_id)) = shared {
                    stats.shared += 1;
                    (out[index].clone_for_node(id), base_id, false)
                } else {
                    stats.cascaded += 1;
                    let parsed = parsed.get_or_init(&parse);
                    let inputs = inputs(parsed, scope, shadow_context, &containers);
                    let (specified, computed) = cascader.style(
                        element,
                        &inputs,
                        &parsed.extras,
                        parent,
                        root_computed,
                        is_root,
                        bloom.as_ref(),
                        &mut stats.bloom_rejections,
                    );
                    let (before, after) = cascader.pseudos(
                        element,
                        &inputs,
                        &computed,
                        root_computed,
                        bloom.as_ref(),
                        &mut stats.bloom_rejections,
                    );
                    let style = ElementStyle::from_parts(
                        id,
                        specified,
                        computed,
                        parsed.diagnostics.clone(),
                        before,
                        after,
                    );
                    let similar = (!eligible && !is_root)
                        .then(|| share.find(chain, parent_style_id))
                        .flatten()
                        .filter(|&(index, _)| out[index].computed == style.computed);
                    let id = similar.map_or_else(|| share.fresh_id(), |(_, id)| id);
                    (style, id, false)
                };

                // Animations and transitions on top of the base style.
                let animated = match animations.as_deref_mut() {
                    None => None,
                    Some(controller) => {
                        let rendered = !parent_entry.is_some_and(|e| e.hidden)
                            && !is_display_none(&base.computed);
                        let outer = OnceCell::new();
                        let keyframes = |name: &str| -> Option<Arc<KeyframesRule>> {
                            let contexts = outer.get_or_init(|| {
                                scope.host.map_or_else(Vec::new, outer_style_contexts)
                            });
                            cascade.keyframes(name, scope.context, contexts).cloned()
                        };
                        let mut recompute =
                            |animated: &[PropertyDeclaration],
                             transitioned: &[PropertyDeclaration]| {
                                let parsed = parsed.get_or_init(&parse);
                                let animated_inputs = StyleInputs {
                                    animations: animated,
                                    transitions: transitioned,
                                    ..inputs(parsed, scope, shadow_context, &containers)
                                };
                                cascader
                                    .style(
                                        element,
                                        &animated_inputs,
                                        &parsed.extras,
                                        parent,
                                        root_computed,
                                        is_root,
                                        None,
                                        &mut 0,
                                    )
                                    .1
                            };
                        controller.set_ancestors(path.iter().map(|e| out[e.index].node));
                        controller
                            .style_element(id, &base.computed, rendered, &keyframes, &mut recompute)
                            .map(|values| {
                                let parsed = parsed.get_or_init(&parse);
                                let animated_inputs = StyleInputs {
                                    animations: &values.animations,
                                    transitions: &values.transitions,
                                    ..inputs(parsed, scope, shadow_context, &containers)
                                };
                                let (specified, computed) = cascader.style(
                                    element,
                                    &animated_inputs,
                                    &parsed.extras,
                                    parent,
                                    root_computed,
                                    is_root,
                                    None,
                                    &mut 0,
                                );
                                let plain_inputs =
                                    inputs(parsed, scope, shadow_context, &containers);
                                let (before, after) = cascader.pseudos(
                                    element,
                                    &plain_inputs,
                                    &computed,
                                    root_computed,
                                    None,
                                    &mut 0,
                                );
                                ElementStyle::from_parts(
                                    id,
                                    specified,
                                    computed,
                                    parsed.diagnostics.clone(),
                                    before,
                                    after,
                                )
                            })
                    }
                };
                let (style, style_id, exact) = match animated {
                    Some(style) => (style, share.fresh_id(), false),
                    None => {
                        if !is_root {
                            share.offer(chain, parent_style_id, out.len(), base_id);
                        }
                        (base, base_id, from_pre)
                    }
                };
                let changed = previous.as_ref().is_none_or(|p| {
                    p.computed != style.computed
                        || p.before() != style.before()
                        || p.after() != style.after()
                });
                (style, changed, style_id, exact)
            }
        };
        if root_style.is_none() {
            root_style = Some(out.len());
            root_changed = changed && reuse.is_some();
            root_exact = exact;
        }
        let hidden = parent_entry.is_some_and(|e| e.hidden) || is_display_none(&style.computed);
        path.push(PathEntry {
            depth,
            index: out.len(),
            subtree: subtree || (container_queries && changed),
            changed,
            hidden,
            chain,
            style_id,
            exact,
        });
        if let Some(bloom) = bloom.as_mut() {
            bloom.push(&element);
        }
        out.push(style);
        parents.push(parent_id);
    }
    Ok(Walked {
        styles: out,
        parents,
        recomputed,
        stats,
    })
}
