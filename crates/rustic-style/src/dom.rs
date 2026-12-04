//! [`ElementView`] for `rustic-dom` documents.

use std::cell::Cell;
use std::collections::HashMap;

use rustic_base::CancellationToken;

use rustic_css::{CssParser, SelectorList};
use rustic_dom::{Document, DomError, Element, Node, NodeId, NodeKind};

use crate::AnimationController;
use crate::matching::{MatchCache, matches_complex_cached};
use crate::parallel::{StyleOptions, StyleStats};
use crate::walk::style_walk;
use crate::{
    AttributeRef, Cascade, ChildRef, ComputeContext, ComputedStyle, ContainerSize, ElementView,
    MatchContext, SpecifiedStyle, StyleDiagnostic, TreeContext,
};

/// An element of a [`Document`], borrowed for matching.
#[derive(Clone, Copy, Debug)]
pub struct DomElement<'a> {
    document: &'a Document,
    id: NodeId,
    node: &'a Node,
    element: Option<&'a Element>,
    work: Option<&'a SelectorWork<'a>>,
}

impl PartialEq for DomElement<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && std::ptr::eq(self.document, other.document)
    }
}

impl Eq for DomElement<'_> {}

impl std::hash::Hash for DomElement<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
        std::ptr::from_ref(self.document).hash(state);
    }
}

impl<'a> DomElement<'a> {
    /// The element `id`, or `None` if `id` is not an element of `document`.
    pub fn new(document: &'a Document, id: NodeId) -> Option<Self> {
        Self::with_work(document, id, None)
    }

    fn with_work(
        document: &'a Document,
        id: NodeId,
        work: Option<&'a SelectorWork<'a>>,
    ) -> Option<Self> {
        if work.is_some_and(|work| !work.spend(1)) {
            return None;
        }
        let node = document.node(id).ok()?;
        let element = match node.kind() {
            NodeKind::Element(element) => Some(element),
            NodeKind::DocumentFragment if work.is_some() => None,
            _ => return None,
        };
        Some(Self {
            document,
            id,
            node,
            element,
            work,
        })
    }

    /// The element's node ID.
    pub fn id(&self) -> NodeId {
        self.id
    }

    pub(crate) fn document(&self) -> &'a Document {
        self.document
    }

    pub(crate) fn element_ref(&self) -> Option<&'a Element> {
        self.element
    }

    fn spend(&self, amount: u64) -> bool {
        self.work.is_none_or(|work| work.spend(amount))
    }

    fn element_at(
        &self,
        mut id: Option<NodeId>,
        next: fn(&Node) -> Option<NodeId>,
    ) -> Option<Self> {
        while let Some(current) = id {
            if !self.spend(1) {
                return None;
            }
            let node = self.document.node(current).ok()?;
            if let NodeKind::Element(element) = node.kind() {
                return Some(Self {
                    id: current,
                    node,
                    element: Some(element),
                    ..*self
                });
            }
            id = next(node);
        }
        None
    }
}

impl ElementView for DomElement<'_> {
    fn node_id(&self) -> Option<NodeId> {
        Some(self.id)
    }

    fn is_virtual_scope(&self) -> bool {
        self.element.is_none()
    }

    fn parent_element(&self) -> Option<Self> {
        Self::with_work(self.document, self.node.parent()?, self.work)
    }

    fn previous_sibling_element(&self) -> Option<Self> {
        self.element_at(self.node.previous_sibling(), Node::previous_sibling)
    }

    fn next_sibling_element(&self) -> Option<Self> {
        self.element_at(self.node.next_sibling(), Node::next_sibling)
    }

    fn parser_form(&self) -> Option<Self> {
        let form = self.document.parser_form(self.id)?;
        Self::with_work(self.document, form, self.work)
    }

    fn top_layer(&self) -> Option<rustic_dom::TopLayer> {
        self.document.top_layer_state(self.id)
    }

    fn parent_shadow_host(&self) -> Option<Self> {
        let parent = self.document.node(self.node.parent()?).ok()?;
        Self::with_work(self.document, parent.shadow_host()?, self.work)
    }

    fn is_root(&self) -> bool {
        self.spend(1)
            && self
                .node
                .parent()
                .and_then(|p| self.document.node(p).ok())
                .is_some_and(|p| matches!(p.kind(), NodeKind::Document))
    }

    fn local_name(&self) -> &str {
        if self.spend(1) {
            self.element.map_or("", |element| element.name().local())
        } else {
            ""
        }
    }

    fn namespace(&self) -> Option<&str> {
        if self.spend(1) {
            self.element.and_then(|element| element.name().namespace())
        } else {
            None
        }
    }

    fn attributes(&self) -> impl Iterator<Item = AttributeRef<'_>> {
        self.element
            .into_iter()
            .flat_map(Element::attributes)
            .take_while(|a| self.spend(1 + a.value().as_units().len() as u64 / 64))
            .map(|a| AttributeRef {
                namespace: a.name().namespace(),
                local: a.name().local(),
                value: a.value().as_units(),
            })
    }

    fn children(&self) -> impl Iterator<Item = ChildRef<'_, Self>> {
        let document = self.document;
        document
            .children(self.id)
            .into_iter()
            .flatten()
            .take_while(|_| self.spend(1))
            .filter_map(move |child| match document.node(child).ok()?.kind() {
                NodeKind::Element(_) => {
                    Self::with_work(document, child, self.work).map(ChildRef::Element)
                }
                NodeKind::Text(data) | NodeKind::CdataSection(data) => {
                    Some(ChildRef::Text(data.as_units()))
                }
                _ => None,
            })
    }

    fn first_child_element(&self) -> Option<Self> {
        let first = self.document.node(self.id).ok()?.first_child();
        self.element_at(first, Node::next_sibling)
    }

    fn is_empty(&self) -> bool {
        let Ok(mut children) = self.document.children(self.id) else {
            return true;
        };
        !children
            .by_ref()
            .take_while(|_| self.spend(1))
            .any(|child| match self.document.node(child).map(Node::kind) {
                Ok(NodeKind::Element(_)) => true,
                Ok(NodeKind::Text(data) | NodeKind::CdataSection(data)) => {
                    !data.as_units().is_empty()
                }
                _ => false,
            })
    }
}

/// Every element in the subtree rooted at `root` (including `root`) that
/// matches `list`, in tree order. Template contents are not searched.
///
/// Match results (nested lists and `:nth-*` positions) are shared across the
/// walk, so cost is proportional to elements × selector work.
pub fn query_selector_all(
    document: &Document,
    root: NodeId,
    list: &SelectorList,
    cx: &MatchContext<DomElement<'_>>,
) -> Result<Vec<NodeId>, DomError> {
    let mut found = Vec::new();
    let cache = MatchCache::default();
    for (id, _) in document.walk(root)? {
        if let Some(element) = DomElement::new(document, id) {
            let matched = list.selectors().iter().any(|s| {
                s.pseudo_element().is_none() && matches_complex_cached(s, element, cx, &cache)
            });
            if matched {
                found.push(id);
            }
        }
    }
    Ok(found)
}

/// Exhaustion or failure in a script-visible selector query.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectorQueryError {
    /// An invalid tree handle or an allocation failure.
    Dom(DomError),
    /// A host cancellation token was set.
    Cancelled,
    /// The query exhausted its work allowance.
    WorkLimit,
}

/// Per-query work allowance shared by the tree walk and selector traversal.
#[derive(Debug)]
pub struct SelectorWork<'a> {
    remaining: Cell<u64>,
    failure: Cell<Option<SelectorQueryError>>,
    cancellation: Option<&'a CancellationToken>,
}

impl<'a> SelectorWork<'a> {
    /// Set a deterministic allowance and optional cancellation token.
    pub fn new(allowance: u64, cancellation: Option<&'a CancellationToken>) -> Self {
        Self {
            remaining: Cell::new(allowance),
            failure: Cell::new(None),
            cancellation,
        }
    }

    /// Work left for the caller's surrounding task.
    pub fn remaining(&self) -> u64 {
        self.remaining.get()
    }

    /// Spend work, stopping further traversal after cancellation or exhaustion.
    pub fn spend(&self, amount: u64) -> bool {
        if self.failure.get().is_some() {
            return false;
        }
        if self
            .cancellation
            .is_some_and(CancellationToken::is_cancelled)
        {
            self.failure.set(Some(SelectorQueryError::Cancelled));
            return false;
        }
        let Some(left) = self.remaining.get().checked_sub(amount) else {
            self.remaining.set(0);
            self.failure.set(Some(SelectorQueryError::WorkLimit));
            return false;
        };
        self.remaining.set(left);
        true
    }

    /// Report the stop reason before publishing a query result.
    pub fn check(&self) -> Result<(), SelectorQueryError> {
        self.failure.get().map_or(Ok(()), Err)
    }
}

/// A scoped query over a fixed HTML tree and one parsed selector list.
pub struct ScopedSelector<'a> {
    document: &'a Document,
    list: &'a SelectorList,
    scope: NodeId,
    context: MatchContext<DomElement<'a>>,
    work: &'a SelectorWork<'a>,
    cache: MatchCache<DomElement<'a>>,
}

impl<'a> ScopedSelector<'a> {
    /// Prepare a query. An element scope participates in selector matching
    /// even when the query only returns its descendants.
    pub fn new(
        document: &'a Document,
        scope: NodeId,
        list: &'a SelectorList,
        quirks: bool,
        work: &'a SelectorWork<'a>,
    ) -> Self {
        let scope_element = DomElement::with_work(document, scope, Some(work));
        Self {
            document,
            list,
            scope,
            work,
            context: MatchContext {
                scope: scope_element,
                quirks,
                ..MatchContext::html()
            },
            cache: MatchCache::default(),
        }
    }

    fn matches_element(&self, element: DomElement<'a>) -> bool {
        self.list.selectors().iter().any(|selector| {
            self.work.spend(1)
                && selector.pseudo_element().is_none()
                && matches_complex_cached(selector, element, &self.context, &self.cache)
        })
    }

    /// Test the scoping element itself.
    pub fn matches(&self) -> Result<bool, SelectorQueryError> {
        let result = self
            .context
            .scope
            .is_some_and(|e| !e.is_virtual_scope() && self.matches_element(e));
        self.work.check()?;
        Ok(result)
    }

    /// Find the nearest matching inclusive element ancestor.
    pub fn closest(&self) -> Result<Option<NodeId>, SelectorQueryError> {
        let answer = std::iter::successors(self.context.scope, ElementView::parent_element)
            .find(|&element| !element.is_virtual_scope() && self.matches_element(element))
            .map(|element| element.id());
        self.work.check()?;
        Ok(answer)
    }

    fn descendant_matches(&self) -> Result<impl Iterator<Item = NodeId> + '_, SelectorQueryError> {
        Ok(self
            .document
            .walk(self.scope)
            .map_err(SelectorQueryError::Dom)?
            .skip(1)
            .take_while(|_| self.work.spend(1))
            .filter_map(|(id, _)| DomElement::with_work(self.document, id, Some(self.work)))
            .filter(|&element| self.matches_element(element))
            .map(|element| element.id()))
    }

    /// Find the first matching descendant in tree order.
    pub fn first(&self) -> Result<Option<NodeId>, SelectorQueryError> {
        let result = self.descendant_matches()?.next();
        self.work.check()?;
        Ok(result)
    }

    /// Collect all matching descendants once, in tree order.
    pub fn all(&self) -> Result<Vec<NodeId>, SelectorQueryError> {
        let mut result = Vec::new();
        for id in self.descendant_matches()? {
            result
                .try_reserve(1)
                .map_err(|_| SelectorQueryError::Dom(DomError::AllocationFailed))?;
            result.push(id);
        }
        self.work.check()?;
        Ok(result)
    }
}

/// One element's style from [`style_tree`].
#[derive(Clone, Debug, PartialEq)]
pub struct ElementStyle {
    /// The element.
    pub node: NodeId,
    /// Its specified style (the cascade's output).
    pub specified: SpecifiedStyle,
    /// Its computed style.
    pub computed: ComputedStyle,
    /// Diagnostics from its `style` attribute.
    pub inline_diagnostics: Vec<StyleDiagnostic>,
    before: Option<Box<ComputedStyle>>,
    after: Option<Box<ComputedStyle>>,
}

impl ElementStyle {
    pub(crate) fn from_parts(
        node: NodeId,
        specified: SpecifiedStyle,
        computed: ComputedStyle,
        inline_diagnostics: Vec<StyleDiagnostic>,
        before: Option<Box<ComputedStyle>>,
        after: Option<Box<ComputedStyle>>,
    ) -> Self {
        Self {
            node,
            specified,
            computed,
            inline_diagnostics,
            before,
            after,
        }
    }

    pub(crate) fn clone_for_node(&self, node: NodeId) -> Self {
        Self {
            node,
            specified: self.specified.clone(),
            computed: self.computed.clone(),
            inline_diagnostics: self.inline_diagnostics.clone(),
            before: self.before.clone(),
            after: self.after.clone(),
        }
    }

    /// Computed style of the generated `::before` pseudo-element, if any.
    pub fn before(&self) -> Option<&ComputedStyle> {
        self.before.as_deref()
    }

    /// Computed style of the generated `::after` pseudo-element, if any.
    pub fn after(&self) -> Option<&ComputedStyle> {
        self.after.as_deref()
    }
}

/// The [`TreeContext`] of the shadow tree rooted at `shadow_root`.
///
/// Derived from the node's slot, so it is stable while the shadow root
/// lives and never equals [`TreeContext::DOCUMENT`].
pub fn shadow_tree_context(shadow_root: NodeId) -> TreeContext {
    TreeContext(u64::from(shadow_root.slot()) + 1)
}

/// Style the flat tree with inheritance from the rendered parent. Selector
/// matching stays in each element's original DOM tree and stylesheet scope.
pub fn style_tree<'a>(
    document: &'a Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
) -> Result<Vec<ElementStyle>, DomError> {
    style_walk(
        document,
        root,
        cascade,
        parser,
        cx,
        (compute, &HashMap::new()),
        None,
        None,
        &StyleOptions::default(),
    )
    .map(|walk| walk.styles)
}

/// [`style_tree_with_sizes`] with running animations and transitions:
/// every element's computed style goes through `animations`, which starts,
/// updates and cancels CSS animations and transitions against the styles
/// it saw last time and adds their current values to the cascade's
/// animation and transition origins. Call it once per rendering update,
/// after [`AnimationController::tick`].
#[expect(
    clippy::too_many_arguments,
    reason = "the walk's inputs are independent"
)]
pub fn style_tree_animated<'a>(
    document: &'a Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
    sizes: &HashMap<NodeId, ContainerSize>,
    animations: &mut AnimationController,
) -> Result<Vec<ElementStyle>, DomError> {
    animations.begin_restyle();
    let walked = style_walk(
        document,
        root,
        cascade,
        parser,
        cx,
        (compute, sizes),
        None,
        Some(animations),
        &StyleOptions::default(),
    );
    if walked.is_ok() {
        animations.end_restyle();
    }
    walked.map(|walk| walk.styles)
}

/// [`style_tree`] with the content-box sizes of query containers, as
/// layout would report them, for `@container` size features. Elements
/// without a size answer size features with unknown.
pub fn style_tree_with_sizes<'a>(
    document: &'a Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
    sizes: &HashMap<NodeId, ContainerSize>,
) -> Result<Vec<ElementStyle>, DomError> {
    style_tree_with_options(
        document,
        root,
        cascade,
        parser,
        cx,
        compute,
        sizes,
        &StyleOptions::default(),
    )
    .map(|(styles, _)| styles)
}

/// [`style_tree_with_sizes`] with explicit accelerator `options`, also
/// returning what the walk did. Every `options` value gives the same
/// styles; [`StyleOptions::reference`] is the plain sequential cascade
/// the accelerated walk is tested against.
#[expect(
    clippy::too_many_arguments,
    reason = "the walk's inputs are independent"
)]
pub fn style_tree_with_options<'a>(
    document: &'a Document,
    root: NodeId,
    cascade: &Cascade,
    parser: &CssParser,
    cx: &MatchContext<DomElement<'a>>,
    compute: &ComputeContext,
    sizes: &HashMap<NodeId, ContainerSize>,
    options: &StyleOptions,
) -> Result<(Vec<ElementStyle>, StyleStats), DomError> {
    style_walk(
        document,
        root,
        cascade,
        parser,
        cx,
        (compute, sizes),
        None,
        None,
        options,
    )
    .map(|walk| (walk.styles, walk.stats))
}
