//! The cascade (CSS Cascade Level 5 §6) and inheritance (§7).
//!
//! For each element and longhand, the winning declaration is chosen by, in
//! order: origin and importance (with the animation and transition origins);
//! encapsulation context (shadow trees); whether it comes from the element's
//! `style` attribute; cascade layer; selector specificity; scope proximity; and order of
//! appearance. CSS-wide keywords are then resolved: `initial`, `inherit`,
//! `unset`, `revert` (roll back to the previous origin) and `revert-layer`
//! (roll back to the previous layer). Properties with no declaration
//! inherit or take their initial value.
//!
//! The result is the *specified* value of every supported longhand; inherited
//! values come from the parent's [`ComputedStyle`], and
//! [`ComputedStyle::compute`] turns the result into computed values.

use std::cmp::Reverse;
use std::collections::HashMap;

use rustic_css::{
    CssWideKeyword, DeclaredValue, Direction, MediaEnvironment, PropertyDeclaration, PropertyId,
    PropertyValue, PseudoElement, Specificity, WritingMode,
};

use rustic_url::Url;

use crate::containers::{ContainerInfo, container_list_matches};
use crate::layer::{LayerOrder, UNLAYERED};
use crate::matching::{MatchCache, matches_in_tree};
use crate::text_extras::{ExtraDeclaration, ExtraPropertyId, ExtraValue, TextExtras};
use crate::values::StyleValues;
use crate::variables::{
    CustomOutcome, CustomProperties, CustomResult, FontDependencies, PropertyRegistration,
    Registry, RegistryRef,
};
use crate::{ComputedStyle, ElementView, MatchContext, Origin, StyleSheet};

/// The specified value of every supported longhand for one element.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecifiedStyle {
    pub(crate) values: StyleValues,
    custom: CustomProperties,
    extras: Option<Box<TextExtras>>,
}

fn index(property: PropertyId) -> usize {
    crate::values::property_index(property)
}

impl SpecifiedStyle {
    pub(crate) fn anonymous(parent: &ComputedStyle, display: rustic_css::Display) -> Self {
        let mut values: Vec<_> = PropertyId::ALL
            .iter()
            .map(|&p| {
                if p.inherited() {
                    parent.get(p).clone()
                } else {
                    p.initial_value()
                }
            })
            .collect();
        values[index(PropertyId::Display)] = PropertyValue::Display(display);
        let extras = parent
            .text_extras()
            .map(TextExtras::inherit_from)
            .filter(|e| !e.is_default())
            .map(Box::new);
        Self {
            values: StyleValues::from_values(values, &[&parent.values]),
            custom: parent.custom_properties().inherit_without_declarations(),
            extras,
        }
    }

    /// Initial values for every longhand (the style of a root's parent).
    pub fn initial() -> Self {
        Self {
            values: StyleValues::initial(),
            custom: CustomProperties::default(),
            extras: None,
        }
    }

    /// The specified value of `property`.
    pub fn get(&self, property: PropertyId) -> &PropertyValue {
        self.values.get(property)
    }

    /// The element's computed custom properties.
    pub fn custom_properties(&self) -> &CustomProperties {
        &self.custom
    }

    /// Extra text/font/content properties if any differ from their initial values.
    pub fn text_extras(&self) -> Option<&TextExtras> {
        self.extras.as_deref()
    }

    /// `property: value` lines for every longhand that differs from its
    /// initial value, in [`PropertyId::ALL`] order, then every custom
    /// property in name order. Logical longhands, which repeat their
    /// physical counterparts' values, are left out.
    ///
    /// A value equal to the *computed* initial value (such as the `16px`
    /// font size a root passes down by inheritance) also counts as initial.
    pub fn dump_non_initial(&self) -> String {
        let computed = ComputedStyle::initial();
        let mut out = String::new();
        for (&property, value) in PropertyId::ALL.iter().zip(self.values.iter()) {
            if !property.is_logical()
                && *value != property.initial_value()
                && value != computed.get(property)
            {
                out.push_str(property.name());
                out.push_str(": ");
                out.push_str(&value.to_string());
                out.push('\n');
            }
        }
        out.push_str(
            &self
                .custom
                .dump_differences(&CustomProperties::default(), ""),
        );
        out
    }
}

/// Identifies one node tree for the cascade: the document tree or one
/// shadow tree. The caller assigns the numbers; the document tree is
/// [`TreeContext::DOCUMENT`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TreeContext(pub u64);

impl TreeContext {
    /// The document tree.
    pub const DOCUMENT: Self = Self(0);
}

/// The tree an element is in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TreeScope<E> {
    /// The tree's context.
    pub context: TreeContext,
    /// The shadow host whose shadow tree this is; `None` for the document.
    pub host: Option<E>,
    /// Nesting depth in shadow-including tree order: 0 for the document
    /// tree, one more than the host's tree for a shadow tree.
    pub depth: u32,
}

impl<E> TreeScope<E> {
    /// The document tree.
    pub fn document() -> Self {
        Self {
            context: TreeContext::DOCUMENT,
            host: None,
            depth: 0,
        }
    }
}

/// Everything besides stylesheets that the cascade needs for one element.
#[derive(Clone, Copy, Debug)]
pub struct StyleInputs<'a, E> {
    /// The element's `style` attribute declarations (author origin).
    pub style_attribute: &'a [PropertyDeclaration],
    /// The element's HTML presentational hints (author origin, losing to
    /// every author rule).
    pub presentational_hints: &'a [PropertyDeclaration],
    /// Values from running CSS animations (the animation origin), later
    /// ones winning. Rustic has no animation engine yet, so the engine
    /// passes none; the cascade already places them correctly.
    pub animations: &'a [PropertyDeclaration],
    /// Values from running CSS transitions (the transition origin).
    pub transitions: &'a [PropertyDeclaration],
    /// The tree the element is in.
    pub scope: TreeScope<E>,
    /// For a shadow host, the context of its shadow tree, whose author
    /// sheets style the host through `:host` selectors.
    pub shadow_root: Option<TreeContext>,
    /// The element's ancestors with their computed styles, root first, for
    /// `@container` rules. Without them no container condition holds.
    pub containers: &'a [ContainerInfo<'a, E>],
}

impl<E> StyleInputs<'_, E> {
    /// An element of the document tree with no attached declarations.
    pub fn document() -> Self {
        Self {
            style_attribute: &[],
            presentational_hints: &[],
            animations: &[],
            transitions: &[],
            scope: TreeScope::document(),
            shadow_root: None,
            containers: &[],
        }
    }
}

/// Cascade priority: higher sorts first.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Priority {
    /// Origin and importance (§6.1): normal UA < normal user < normal author
    /// < animations < important author < important user < important UA <
    /// transitions.
    tier: u8,
    /// Encapsulation context: outer wins for normal declarations, inner for
    /// important ones.
    context: u32,
    /// Not a presentational hint: hints lose to every author rule (HTML
    /// §15.3.1, as if at the start of the author sheets).
    rule: bool,
    /// Declarations from the `style` attribute beat rule declarations.
    inline: bool,
    /// Cascade layer: later wins for normal declarations, earlier for
    /// important ones; unlayered declarations are the final layer.
    layer: u32,
    specificity: Specificity,
    /// Closest scope wins among declarations with the same specificity.
    proximity: Reverse<usize>,
    /// Order of appearance across all sheets, then within the block.
    order: (usize, usize, usize),
}

const ANIMATION_TIER: u8 = 3;
const TRANSITION_TIER: u8 = 7;
const UNSCOPED: Reverse<usize> = Reverse(usize::MAX);

fn tier(origin: Origin, important: bool) -> u8 {
    match (origin, important) {
        (Origin::UserAgent, false) => 0,
        (Origin::User, false) => 1,
        (Origin::Author, false) => 2,
        (Origin::Author, true) => 4,
        (Origin::User, true) => 5,
        (Origin::UserAgent, true) => 6,
    }
}

fn context_key(depth: u32, important: bool) -> u32 {
    if important { depth } else { u32::MAX - depth }
}

fn layer_key(rank: u32, important: bool) -> u32 {
    if important { UNLAYERED - rank } else { rank }
}

/// Origins as `revert` sees them: the animation and transition origins
/// count as the author origin.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum RevertLevel {
    UserAgent,
    User,
    Author,
}

struct Candidate<'a> {
    priority: Priority,
    level: RevertLevel,
    /// Context depth and layer rank, to find the normal level of a layer.
    depth: u32,
    rank: u32,
    declaration: &'a PropertyDeclaration,
}

impl Candidate<'_> {
    /// Where `revert-layer` here rolls back to: every candidate at or above
    /// the returned priority is skipped, except for important style
    /// attribute declarations, which skip only style attribute and
    /// animation declarations (`None`).
    fn revert_layer_floor(&self) -> Option<Priority> {
        let p = self.priority;
        let min = |tier| Priority {
            tier,
            context: 0,
            rule: false,
            inline: false,
            layer: 0,
            specificity: Specificity::default(),
            proximity: UNSCOPED,
            order: (0, 0, 0),
        };
        if p.tier == ANIMATION_TIER || p.tier == TRANSITION_TIER {
            // These origins form their own layer.
            return Some(min(p.tier));
        }
        if p.inline && self.declaration.important {
            return None;
        }
        let origin = match self.level {
            RevertLevel::UserAgent => Origin::UserAgent,
            RevertLevel::User => Origin::User,
            RevertLevel::Author => Origin::Author,
        };
        // As if nothing between the layer's important and normal levels
        // existed, including the normal level itself.
        Some(Priority {
            context: context_key(self.depth, false),
            rule: p.rule,
            inline: p.inline,
            layer: layer_key(self.rank, false),
            ..min(tier(origin, false))
        })
    }
}

struct ExtraCandidate<'a> {
    priority: Priority,
    level: RevertLevel,
    depth: u32,
    rank: u32,
    declaration: &'a ExtraDeclaration,
}

impl ExtraCandidate<'_> {
    fn revert_layer_floor(&self) -> Option<Priority> {
        let p = self.priority;
        let min = |tier| Priority {
            tier,
            context: 0,
            rule: false,
            inline: false,
            layer: 0,
            specificity: Specificity::default(),
            proximity: UNSCOPED,
            order: (0, 0, 0),
        };
        if p.tier == ANIMATION_TIER || p.tier == TRANSITION_TIER {
            return Some(min(p.tier));
        }
        if p.inline && self.declaration.important {
            return None;
        }
        let origin = match self.level {
            RevertLevel::UserAgent => Origin::UserAgent,
            RevertLevel::User => Origin::User,
            RevertLevel::Author => Origin::Author,
        };
        Some(Priority {
            context: context_key(self.depth, false),
            rule: p.rule,
            inline: p.inline,
            layer: layer_key(self.rank, false),
            ..min(tier(origin, false))
        })
    }
}

/// Where a cascade's stylesheet belongs: its tree, and the layer tree
/// nodes of its declared layers.
#[derive(Clone, Debug, PartialEq)]
struct Placement {
    context: TreeContext,
    layer_nodes: Vec<usize>,
}

/// Thread-safe core of [`Cascade`]: stylesheets, placements, media results,
/// layer order, `@property` registry and document base URL.
#[derive(Clone, Debug, Default)]
pub(crate) struct CascadeCore {
    sheets: Vec<StyleSheet>,
    placements: Vec<Placement>,
    environment: MediaEnvironment,
    /// Per sheet, whether each of its media query lists matches.
    media_results: Vec<Vec<bool>>,
    /// Layer trees and their ranks, per origin and tree (derived from the
    /// sheets and placements).
    layers: HashMap<(Origin, TreeContext), (LayerOrder, Vec<u32>)>,
    /// Custom properties registered with `@property` (derived from the
    /// sheets; a later registration of a name wins).
    registry: RegistryRef,
    /// The document base URL, which `url()` values in `style` attributes
    /// resolve against.
    document_base_url: Option<Url>,
    /// Whether any rule targets `::before` or `::after`.
    has_before_after: bool,
}

/// An ordered set of stylesheets from any origins and trees, evaluated
/// against one media environment.
///
/// User-agent and user sheets style every tree; author sheets style the
/// tree they belong to (and its shadow host, through `:host`).
#[derive(Clone, Debug, Default)]
pub struct Cascade {
    core: CascadeCore,
    /// The document's CSP for `style` attributes.
    inline_policy: Option<std::rc::Rc<dyn crate::InlineStylePolicy>>,
}

impl PartialEq for Cascade {
    fn eq(&self, other: &Self) -> bool {
        self.core.sheets == other.core.sheets
            && self.core.placements == other.core.placements
            && self.core.environment == other.core.environment
            && self.core.document_base_url == other.core.document_base_url
    }
}

fn evaluate(sheet: &StyleSheet, environment: &MediaEnvironment) -> Vec<bool> {
    sheet.media.iter().map(|m| m.matches(environment)).collect()
}

impl Cascade {
    /// An empty cascade for the default environment (a 1280×720 screen).
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty cascade for `environment`.
    pub fn with_environment(environment: MediaEnvironment) -> Self {
        Self {
            core: CascadeCore {
                environment,
                ..CascadeCore::default()
            },
            inline_policy: None,
        }
    }

    /// The thread-safe core of this cascade (everything except the CSP
    /// inline-style policy handle).
    pub(crate) fn core(&self) -> &CascadeCore {
        &self.core
    }

    /// Whether a CSP inline-style policy is attached.
    pub(crate) fn has_inline_policy(&self) -> bool {
        self.inline_policy.is_some()
    }

    /// Set the document base URL that `style` attributes resolve `url()`
    /// values against (sheets carry their own, [`StyleSheet::base_url`]).
    pub fn set_document_base_url(&mut self, base: Option<Url>) {
        self.core.document_base_url = base;
    }

    /// Apply a Content Security Policy to `style` attributes.
    pub fn set_inline_policy(&mut self, policy: Option<std::rc::Rc<dyn crate::InlineStylePolicy>>) {
        self.inline_policy = policy;
    }

    /// Whether a `style` attribute with this value may apply.
    pub fn allows_style_attribute(&self, value: &str) -> bool {
        self.inline_policy
            .as_ref()
            .is_none_or(|policy| policy.allows_style_attribute(value))
    }

    /// The document base URL set with [`Cascade::set_document_base_url`].
    pub fn document_base_url(&self) -> Option<&Url> {
        self.core.document_base_url.as_ref()
    }

    /// Whether any sheet has rules targeting `::before` or `::after`.
    pub(crate) fn has_before_after_rules(&self) -> bool {
        self.core.has_before_after
    }

    /// Append a document-tree stylesheet; later sheets come later in order
    /// of appearance.
    pub fn push(&mut self, sheet: StyleSheet) {
        self.push_in(sheet, TreeContext::DOCUMENT);
    }

    /// Append a stylesheet belonging to the tree `context` (for user-agent
    /// and user sheets, which style every tree, `context` only scopes their
    /// layer order).
    pub fn push_in(&mut self, sheet: StyleSheet, context: TreeContext) {
        let index = self.core.sheets.len();
        let (order, ranks) = self.core.layers.entry((sheet.origin, context)).or_default();
        let layer_nodes = sheet
            .layers
            .iter()
            .map(|name| order.declare(index, name))
            .collect();
        *ranks = order.ranks();
        self.core
            .media_results
            .push(evaluate(&sheet, &self.core.environment));
        if !self.core.has_before_after {
            self.core.has_before_after = sheet.rules.iter().any(|rule| {
                rule.selectors.selectors().iter().any(|s| {
                    matches!(
                        s.pseudo_element(),
                        Some(PseudoElement::Before | PseudoElement::After)
                    )
                })
            });
        }
        if !sheet.properties.is_empty() {
            let mut registry: Registry =
                self.core.registry.0.as_deref().cloned().unwrap_or_default();
            for registration in &sheet.properties {
                registry.insert(registration.name.clone(), registration.clone());
            }
            self.core.registry = RegistryRef(Some(std::sync::Arc::new(registry)));
        }
        self.core.sheets.push(sheet);
        self.core.placements.push(Placement {
            context,
            layer_nodes,
        });
    }

    /// The stylesheets in order.
    pub fn sheets(&self) -> &[StyleSheet] {
        &self.core.sheets
    }

    /// The custom property registration in effect for `name`, if any.
    pub fn registration(&self, name: &str) -> Option<&PropertyRegistration> {
        self.core.registry.0.as_deref().and_then(|r| r.get(name))
    }

    /// The `@keyframes` rule named `name` for an element in the tree
    /// `context` (CSS Animations 1 §3, CSS Scoping 1 §3.5): author rules
    /// of that tree, then of the trees around it, then user and user-agent
    /// rules; within one tree the rule in the highest-priority cascade
    /// layer wins, and among those the last one. Rules inside an `@media`
    /// that does not match are ignored. `outer` lists the contexts of the
    /// enclosing trees, innermost first.
    pub fn keyframes(
        &self,
        name: &str,
        context: TreeContext,
        outer: &[TreeContext],
    ) -> Option<&std::sync::Arc<crate::KeyframesRule>> {
        self.core.keyframes(name, context, outer)
    }

    /// The `@font-face` rules that apply to the document, in cascade
    /// order: author sheets of the document tree, then user and user-agent
    /// sheets, each in source order. Rules inside an `@media` that does not
    /// match are left out; shadow-tree sheets do not define fonts
    /// (CSS Scoping 1 §3.5 leaves them document-global; Rustic ignores them).
    pub fn font_faces(&self) -> Vec<&std::sync::Arc<crate::FontFaceRule>> {
        self.core.font_faces()
    }

    /// The `@font-palette-values` rules that apply to the document, from
    /// lowest to highest precedence (user-agent, user, then author sheets
    /// of the document tree, each in source order), so a later rule for the
    /// same name and family wins. Rules inside a non-matching `@media` are
    /// left out.
    pub fn font_palette_values(&self) -> Vec<&std::sync::Arc<crate::FontPaletteValuesRule>> {
        self.core.font_palette_values()
    }

    /// Whether any sheet has `@keyframes` rules.
    pub fn has_keyframes(&self) -> bool {
        self.core.sheets.iter().any(|s| !s.keyframes.is_empty())
    }

    /// Whether any sheet has `@container` rules.
    pub fn has_container_queries(&self) -> bool {
        self.core.has_container_queries()
    }

    /// The media environment rules are evaluated against.
    pub fn environment(&self) -> &MediaEnvironment {
        &self.core.environment
    }

    /// Switch to `environment` (for example after a viewport resize) and
    /// re-evaluate every media query. Returns whether any media query list
    /// changed its result, which is when styles may need recomputing.
    pub fn set_environment(&mut self, environment: MediaEnvironment) -> bool {
        let results: Vec<Vec<bool>> = self
            .core
            .sheets
            .iter()
            .map(|sheet| evaluate(sheet, &environment))
            .collect();
        let changed = results != self.core.media_results;
        self.core.environment = environment;
        self.core.media_results = results;
        changed
    }

    /// Compute the specified style of a document-tree `element`.
    ///
    /// `inline` holds the element's `style` attribute declarations (author
    /// origin); `parent` is the parent element's computed style, or `None`
    /// for a root, which inherits computed initial values. Inherited values
    /// and `inherit` take the parent's computed value, as CSS requires.
    pub fn specified_style<E: ElementView>(
        &self,
        element: E,
        cx: &MatchContext<E>,
        inline: &[PropertyDeclaration],
        parent: Option<&ComputedStyle>,
    ) -> SpecifiedStyle {
        let inputs = StyleInputs {
            style_attribute: inline,
            ..StyleInputs::document()
        };
        self.specified_style_with(element, cx, &inputs, parent)
    }

    /// [`Self::specified_style`] for an element in any tree, with animation
    /// and transition values.
    pub fn specified_style_with<E: ElementView>(
        &self,
        element: E,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        parent: Option<&ComputedStyle>,
    ) -> SpecifiedStyle {
        self.core
            .specified_style_cached(element, cx, inputs, parent, &MatchCache::default())
    }

    /// [`Self::specified_style_with`] sharing `cache` across one restyle.
    #[allow(dead_code, reason = "internal forwarding helper for cached cascade")]
    pub(crate) fn specified_style_cached<E: ElementView>(
        &self,
        element: E,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        parent: Option<&ComputedStyle>,
        cache: &MatchCache<E>,
    ) -> SpecifiedStyle {
        self.core
            .specified_style_cached(element, cx, inputs, parent, cache)
    }

    /// [`Self::specified_style_cached`] with extra declarations parsed from
    /// the element's `style` attribute.
    pub(crate) fn specified_style_cached_with_extras<E: ElementView>(
        &self,
        element: E,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        inline_extras: &[ExtraDeclaration],
        parent: Option<&ComputedStyle>,
        cache: &MatchCache<E>,
    ) -> SpecifiedStyle {
        self.core.specified_style_cached_with_extras(
            element,
            cx,
            inputs,
            inline_extras,
            parent,
            cache,
        )
    }

    /// Resolve a `::before` or `::after` pseudo-element's specified style,
    /// returning `None` if no rule matches the pseudo-element.
    pub(crate) fn specified_pseudo_style_cached<E: ElementView>(
        &self,
        element: E,
        pseudo: PseudoElement,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        originating: &ComputedStyle,
        cache: &MatchCache<E>,
    ) -> Option<SpecifiedStyle> {
        self.core
            .specified_pseudo_style_cached(element, pseudo, cx, inputs, originating, cache)
    }
}

impl CascadeCore {
    pub(crate) fn document_base_url(&self) -> Option<&Url> {
        self.document_base_url.as_ref()
    }

    pub(crate) fn has_before_after_rules(&self) -> bool {
        self.has_before_after
    }

    pub(crate) fn has_container_queries(&self) -> bool {
        self.sheets.iter().any(|s| !s.containers.is_empty())
    }

    pub(crate) fn keyframes(
        &self,
        name: &str,
        context: TreeContext,
        outer: &[TreeContext],
    ) -> Option<&std::sync::Arc<crate::KeyframesRule>> {
        let contexts = std::iter::once(context).chain(outer.iter().copied());
        let origins = [Origin::Author, Origin::User, Origin::UserAgent];
        for (origin, context) in origins.iter().flat_map(|&o| {
            let list: Vec<TreeContext> = if o == Origin::Author {
                contexts.clone().collect()
            } else {
                vec![TreeContext::DOCUMENT]
            };
            list.into_iter().map(move |c| (o, c))
        }) {
            type Ranked<'r> = (
                (u32, usize, usize),
                &'r std::sync::Arc<crate::KeyframesRule>,
            );
            let mut best: Option<Ranked<'_>> = None;
            for (sheet_index, ((sheet, placement), media)) in self
                .sheets
                .iter()
                .zip(&self.placements)
                .zip(&self.media_results)
                .enumerate()
            {
                if sheet.origin != origin
                    || (origin == Origin::Author && placement.context != context)
                {
                    continue;
                }
                let ranks = self
                    .layers
                    .get(&(sheet.origin, placement.context))
                    .map_or(&[][..], |(_, ranks)| ranks);
                for (rule_index, rule) in sheet.keyframes.iter().enumerate() {
                    if &*rule.name != name
                        || !rule
                            .media
                            .iter()
                            .all(|&i| media.get(i).copied().unwrap_or(false))
                    {
                        continue;
                    }
                    let key = (
                        Self::rank(ranks, placement, rule.layer),
                        sheet_index,
                        rule_index,
                    );
                    if best.as_ref().is_none_or(|(b, _)| key > *b) {
                        best = Some((key, rule));
                    }
                }
            }
            if let Some((_, rule)) = best {
                return Some(rule);
            }
        }
        None
    }

    pub(crate) fn font_faces(&self) -> Vec<&std::sync::Arc<crate::FontFaceRule>> {
        let mut out = Vec::new();
        for origin in [Origin::Author, Origin::User, Origin::UserAgent] {
            for ((sheet, placement), media) in self
                .sheets
                .iter()
                .zip(&self.placements)
                .zip(&self.media_results)
            {
                if sheet.origin != origin || placement.context != TreeContext::DOCUMENT {
                    continue;
                }
                out.extend(sheet.font_faces.iter().filter(|rule| {
                    rule.media
                        .iter()
                        .all(|&i| media.get(i).copied().unwrap_or(false))
                }));
            }
        }
        out
    }

    pub(crate) fn font_palette_values(&self) -> Vec<&std::sync::Arc<crate::FontPaletteValuesRule>> {
        let mut out = Vec::new();
        for origin in [Origin::UserAgent, Origin::User, Origin::Author] {
            for ((sheet, placement), media) in self
                .sheets
                .iter()
                .zip(&self.placements)
                .zip(&self.media_results)
            {
                if sheet.origin != origin || placement.context != TreeContext::DOCUMENT {
                    continue;
                }
                out.extend(sheet.font_palette_values.iter().filter(|rule| {
                    rule.media
                        .iter()
                        .all(|&i| media.get(i).copied().unwrap_or(false))
                }));
            }
        }
        out
    }

    /// The rank of layer `rule_layer` of a sheet placed at `placement`,
    /// given its layer group's `ranks`.
    fn rank(ranks: &[u32], placement: &Placement, rule_layer: Option<usize>) -> u32 {
        rule_layer
            .and_then(|l| placement.layer_nodes.get(l))
            .and_then(|&node| ranks.get(node))
            .copied()
            .unwrap_or(UNLAYERED)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "cascade collection inputs are independent"
    )]
    fn candidates_for_with_bloom<'a, E: ElementView>(
        &'a self,
        element: E,
        pseudo: Option<PseudoElement>,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'a, E>,
        inline_extras: &'a [ExtraDeclaration],
        cache: &MatchCache<E>,
        bloom: Option<&crate::parallel::AncestorBloomFilter>,
        mut bloom_rejections: Option<&mut u64>,
    ) -> (Vec<Candidate<'a>>, Vec<ExtraCandidate<'a>>, bool) {
        let mut candidates: Vec<Candidate<'a>> = Vec::new();
        let mut extra_candidates: Vec<ExtraCandidate<'a>> = Vec::new();
        let mut matched_any = false;
        let sheets = self
            .sheets
            .iter()
            .zip(&self.placements)
            .zip(&self.media_results);
        for (sheet_index, ((sheet, placement), media)) in sheets.enumerate() {
            let author = sheet.origin == Origin::Author;
            // (host of the tree the rules match in, context depth)
            let tree = if !author || placement.context == inputs.scope.context {
                (inputs.scope.host, inputs.scope.depth)
            } else if inputs.shadow_root == Some(placement.context) {
                (Some(element), inputs.scope.depth.saturating_add(1))
            } else {
                continue;
            };
            let ranks = self
                .layers
                .get(&(sheet.origin, placement.context))
                .map_or(&[][..], |(_, ranks)| ranks);
            let level = match sheet.origin {
                Origin::UserAgent => RevertLevel::UserAgent,
                Origin::User => RevertLevel::User,
                Origin::Author => RevertLevel::Author,
            };
            let use_bloom = tree.0.is_none().then_some(bloom).flatten();
            for (rule_index, rule) in sheet.rules.iter().enumerate() {
                if !StyleSheet::rule_applies(rule, media) {
                    continue;
                }
                let matched = if pseudo.is_none() {
                    if let Some(scope) = &rule.scope {
                        scope.match_rule(&rule.selectors, element, cx, cache, tree.0)
                    } else {
                        rule.selectors
                            .selectors()
                            .iter()
                            .filter(|s| {
                                if s.pseudo_element().is_some() {
                                    return false;
                                }
                                if let Some(filter) = use_bloom {
                                    if !filter.might_match_ancestors(s) {
                                        if let Some(counter) = bloom_rejections.as_deref_mut() {
                                            *counter = counter.saturating_add(1);
                                        }
                                        return false;
                                    }
                                }
                                matches_in_tree(s, element, cx, cache, tree.0)
                            })
                            .map(|s| s.specificity())
                            .max()
                            .map(|specificity| (specificity, UNSCOPED))
                    }
                } else {
                    rule.selectors
                        .selectors()
                        .iter()
                        .filter(|s| {
                            if s.pseudo_element() != pseudo {
                                return false;
                            }
                            if let Some(filter) = use_bloom {
                                if !filter.might_match_ancestors(s) {
                                    if let Some(counter) = bloom_rejections.as_deref_mut() {
                                        *counter = counter.saturating_add(1);
                                    }
                                    return false;
                                }
                            }
                            matches_in_tree(s, element, cx, cache, tree.0)
                        })
                        .map(|s| s.specificity())
                        .max()
                        .map(|specificity| (specificity, UNSCOPED))
                };
                let Some((specificity, proximity)) = matched else {
                    continue;
                };
                // Container conditions walk the ancestors and may substitute
                // `var()`, so test them only for rules whose selector matched
                // (TD-34); both must hold either way.
                if !sheet.containers.is_empty()
                    && !rule.media.iter().all(|&i| {
                        sheet.container_at(i).is_none_or(|list| {
                            container_list_matches(list, inputs.containers, &self.environment)
                        })
                    })
                {
                    continue;
                }
                matched_any = true;
                let rank = Self::rank(ranks, placement, rule.layer);
                for (declaration_index, declaration) in rule.declarations.iter().enumerate() {
                    let important = declaration.important;
                    candidates.push(Candidate {
                        priority: Priority {
                            tier: tier(sheet.origin, important),
                            context: context_key(tree.1, important),
                            rule: true,
                            inline: false,
                            layer: layer_key(rank, important),
                            specificity,
                            proximity,
                            order: (sheet_index, rule_index, declaration_index),
                        },
                        level,
                        depth: tree.1,
                        rank,
                        declaration,
                    });
                }
                for (declaration_index, declaration) in rule.extras.iter().enumerate() {
                    let important = declaration.important;
                    extra_candidates.push(ExtraCandidate {
                        priority: Priority {
                            tier: tier(sheet.origin, important),
                            context: context_key(tree.1, important),
                            rule: true,
                            inline: false,
                            layer: layer_key(rank, important),
                            specificity,
                            proximity,
                            order: (sheet_index, rule_index, declaration_index),
                        },
                        level,
                        depth: tree.1,
                        rank,
                        declaration,
                    });
                }
            }
        }
        if pseudo.is_none() {
            let depth = inputs.scope.depth;
            for (declaration_index, declaration) in inputs.presentational_hints.iter().enumerate() {
                candidates.push(Candidate {
                    priority: Priority {
                        tier: tier(Origin::Author, false),
                        context: context_key(depth, false),
                        rule: false,
                        inline: false,
                        layer: layer_key(UNLAYERED, false),
                        specificity: Specificity::default(),
                        proximity: UNSCOPED,
                        order: (0, 0, declaration_index),
                    },
                    level: RevertLevel::Author,
                    depth,
                    rank: UNLAYERED,
                    declaration,
                });
            }
            for (declaration_index, declaration) in inputs.style_attribute.iter().enumerate() {
                let important = declaration.important;
                candidates.push(Candidate {
                    priority: Priority {
                        tier: tier(Origin::Author, important),
                        context: context_key(depth, important),
                        rule: true,
                        inline: true,
                        layer: layer_key(UNLAYERED, important),
                        specificity: Specificity::default(),
                        proximity: UNSCOPED,
                        order: (usize::MAX, 0, declaration_index),
                    },
                    level: RevertLevel::Author,
                    depth,
                    rank: UNLAYERED,
                    declaration,
                });
            }
            for (declaration_index, declaration) in inline_extras.iter().enumerate() {
                let important = declaration.important;
                extra_candidates.push(ExtraCandidate {
                    priority: Priority {
                        tier: tier(Origin::Author, important),
                        context: context_key(depth, important),
                        rule: true,
                        inline: true,
                        layer: layer_key(UNLAYERED, important),
                        specificity: Specificity::default(),
                        proximity: UNSCOPED,
                        order: (usize::MAX, 0, declaration_index),
                    },
                    level: RevertLevel::Author,
                    depth,
                    rank: UNLAYERED,
                    declaration,
                });
            }
            for (tier, list) in [
                (ANIMATION_TIER, inputs.animations),
                (TRANSITION_TIER, inputs.transitions),
            ] {
                for (index, declaration) in list.iter().enumerate() {
                    candidates.push(Candidate {
                        priority: Priority {
                            tier,
                            context: 0,
                            rule: true,
                            inline: false,
                            layer: 0,
                            specificity: Specificity::default(),
                            proximity: UNSCOPED,
                            order: (0, 0, index),
                        },
                        level: RevertLevel::Author,
                        depth,
                        rank: UNLAYERED,
                        declaration,
                    });
                }
            }
        }
        candidates.sort_by_key(|c| std::cmp::Reverse(c.priority));
        extra_candidates.sort_by_key(|c| std::cmp::Reverse(c.priority));
        (candidates, extra_candidates, matched_any)
    }

    pub(crate) fn specified_style_cached<E: ElementView>(
        &self,
        element: E,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        parent: Option<&ComputedStyle>,
        cache: &MatchCache<E>,
    ) -> SpecifiedStyle {
        self.specified_style_cached_with_extras(element, cx, inputs, &[], parent, cache)
    }

    pub(crate) fn specified_style_cached_with_extras<E: ElementView>(
        &self,
        element: E,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        inline_extras: &[ExtraDeclaration],
        parent: Option<&ComputedStyle>,
        cache: &MatchCache<E>,
    ) -> SpecifiedStyle {
        self.specified_style_cached_with_bloom(
            element,
            cx,
            inputs,
            inline_extras,
            parent,
            cache,
            None,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "cascade inputs plus optional bloom filter and counter"
    )]
    pub(crate) fn specified_style_cached_with_bloom<E: ElementView>(
        &self,
        element: E,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        inline_extras: &[ExtraDeclaration],
        parent: Option<&ComputedStyle>,
        cache: &MatchCache<E>,
        bloom: Option<&crate::parallel::AncestorBloomFilter>,
        bloom_rejections: Option<&mut u64>,
    ) -> SpecifiedStyle {
        let (candidates, extra_candidates, _) = self.candidates_for_with_bloom(
            element,
            None,
            cx,
            inputs,
            inline_extras,
            cache,
            bloom,
            bloom_rejections,
        );
        self.resolve_candidates(&candidates, &extra_candidates, parent, cache)
    }

    pub(crate) fn specified_pseudo_style_cached<E: ElementView>(
        &self,
        element: E,
        pseudo: PseudoElement,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        originating: &ComputedStyle,
        cache: &MatchCache<E>,
    ) -> Option<SpecifiedStyle> {
        self.specified_pseudo_style_cached_with_bloom(
            element,
            pseudo,
            cx,
            inputs,
            originating,
            cache,
            None,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "pseudo-element cascade inputs plus optional bloom filter and counter"
    )]
    pub(crate) fn specified_pseudo_style_cached_with_bloom<E: ElementView>(
        &self,
        element: E,
        pseudo: PseudoElement,
        cx: &MatchContext<E>,
        inputs: &StyleInputs<'_, E>,
        originating: &ComputedStyle,
        cache: &MatchCache<E>,
        bloom: Option<&crate::parallel::AncestorBloomFilter>,
        bloom_rejections: Option<&mut u64>,
    ) -> Option<SpecifiedStyle> {
        let (candidates, extra_candidates, matched_any) = self.candidates_for_with_bloom(
            element,
            Some(pseudo),
            cx,
            inputs,
            &[],
            cache,
            bloom,
            bloom_rejections,
        );
        if !matched_any {
            return None;
        }
        Some(self.resolve_candidates(&candidates, &extra_candidates, Some(originating), cache))
    }

    fn resolve_candidates<E: ElementView>(
        &self,
        candidates: &[Candidate<'_>],
        extra_candidates: &[ExtraCandidate<'_>],
        parent: Option<&ComputedStyle>,
        cache: &MatchCache<E>,
    ) -> SpecifiedStyle {
        let initial;
        let is_root = parent.is_none();
        let parent = match parent {
            Some(parent) => parent,
            None => {
                initial = ComputedStyle::initial();
                &initial
            }
        };
        // Custom properties first: longhands may refer to them.
        let mut by_name: HashMap<&str, Vec<&Candidate<'_>>> = HashMap::new();
        let mut names: Vec<&str> = Vec::new();
        for candidate in candidates {
            if let Some(name) = candidate.declaration.property.custom() {
                by_name
                    .entry(name)
                    .or_insert_with(|| {
                        names.push(name);
                        Vec::new()
                    })
                    .push(candidate);
            }
        }
        names.sort_unstable();
        let outcomes = names
            .iter()
            .map(|&name| {
                let outcome = match resolve(by_name[name].iter().copied()) {
                    Resolved::Declared(DeclaredValue::Custom(value), _) => {
                        CustomOutcome::Value(value)
                    }
                    Resolved::Initial => CustomOutcome::Initial,
                    Resolved::Inherit(_) => CustomOutcome::Inherit,
                    Resolved::Declared(..) | Resolved::Unset => CustomOutcome::Unset,
                };
                (name, outcome)
            })
            .collect();
        let unparsed = |property: PropertyId| match resolve(
            candidates
                .iter()
                .filter(|c| c.declaration.property == property),
        ) {
            Resolved::Declared(DeclaredValue::Unparsed(unparsed), _) => Some(&**unparsed),
            _ => None,
        };
        let font = FontDependencies {
            font_size: unparsed(PropertyId::FontSize),
            line_height: unparsed(PropertyId::LineHeight),
            root: is_root,
        };
        let CustomResult {
            custom,
            font_size_cycle,
            line_height_cycle,
        } = cache.substitution.borrow_mut().custom_properties(
            &parent.custom,
            outcomes,
            &self.registry,
            font,
        );
        let value_of = |property: PropertyId, writing: Option<(WritingMode, Direction)>| {
            let inherit = || parent.get(property).clone();
            let unset = || {
                if property.inherited() {
                    inherit()
                } else {
                    property.initial_value()
                }
            };
            let in_cycle = match property {
                PropertyId::FontSize => font_size_cycle,
                PropertyId::LineHeight => line_height_cycle,
                _ => false,
            };
            if in_cycle {
                return unset();
            }
            // A physical longhand competes with the logical declarations
            // that map onto it (CSS Logical 1 §4).
            let sets = |declared: PropertyId| {
                declared == property
                    || writing.is_some_and(|(mode, direction)| {
                        declared.is_logical() && declared.to_physical(mode, direction) == property
                    })
            };
            let resolved = resolve(
                candidates
                    .iter()
                    .filter(|c| c.declaration.property.longhand().is_some_and(sets)),
            );
            match resolved {
                Resolved::Declared(DeclaredValue::Value(value), _) => value.clone(),
                Resolved::Declared(DeclaredValue::Unparsed(unparsed), declared) => cache
                    .substitution
                    .borrow_mut()
                    .longhand(unparsed, declared.unwrap_or(property), &custom)
                    .unwrap_or_else(unset),
                Resolved::Initial => property.initial_value(),
                // `inherit` on a logical longhand takes the parent's value
                // of that logical longhand.
                Resolved::Inherit(Some(declared)) => parent.get(declared).clone(),
                Resolved::Inherit(None) => inherit(),
                Resolved::Declared(..) | Resolved::Unset => unset(),
            }
        };
        let has_logical = candidates.iter().any(|c| {
            c.declaration
                .property
                .longhand()
                .is_some_and(PropertyId::is_logical)
        });
        let writing = has_logical.then(|| {
            let mode = match value_of(PropertyId::WritingMode, None) {
                PropertyValue::WritingMode(mode) => mode,
                _ => WritingMode::HorizontalTb,
            };
            let direction = match value_of(PropertyId::Direction, None) {
                PropertyValue::Direction(direction) => direction,
                _ => Direction::Ltr,
            };
            (mode, direction)
        });
        let mut values: Vec<PropertyValue> = PropertyId::ALL
            .iter()
            .map(|&property| {
                if property.is_logical() {
                    // Replaced by the physical counterpart's value below.
                    PropertyValue::Number(0.0)
                } else {
                    value_of(property, writing)
                }
            })
            .collect();
        crate::computed::copy_logical(&mut values);
        let extras = if extra_candidates.is_empty() && parent.text_extras().is_none() {
            None
        } else {
            let default_parent = TextExtras::default();
            let parent_extras = parent.text_extras().unwrap_or(&default_parent);
            let mut out = TextExtras::inherit_from(parent_extras);
            for &prop in ExtraPropertyId::ALL {
                let mut iter = extra_candidates
                    .iter()
                    .filter(|c| c.declaration.property == prop)
                    .peekable();
                if iter.peek().is_none() {
                    continue;
                }
                match resolve_extra(iter) {
                    ResolvedExtra::Declared(val) => out.set_value(prop, val),
                    ResolvedExtra::Initial => out.reset_field(prop),
                    ResolvedExtra::Inherit => out.copy_field(prop, parent_extras),
                    ResolvedExtra::Unset => {
                        if prop.inherited() {
                            out.copy_field(prop, parent_extras);
                        } else {
                            out.reset_field(prop);
                        }
                    }
                }
            }
            (!out.is_default()).then(|| Box::new(out))
        };
        SpecifiedStyle {
            values: StyleValues::from_values(values, &[&parent.values]),
            custom,
            extras,
        }
    }
}

/// The cascade's decision for one property.
enum Resolved<'a> {
    /// The winning declaration's value (never a CSS-wide keyword) and
    /// longhand.
    Declared(&'a DeclaredValue, Option<PropertyId>),
    Initial,
    /// `inherit`, from a declaration of this longhand.
    Inherit(Option<PropertyId>),
    Unset,
}

/// Pick the winner among one property's `candidates` (highest priority
/// first), resolving `revert` and `revert-layer` by skipping candidates.
fn resolve<'a, 'b: 'a>(candidates: impl Iterator<Item = &'a Candidate<'b>>) -> Resolved<'b> {
    // `revert`: origins at or above this level are skipped.
    let mut ceiling: Option<RevertLevel> = None;
    // `revert-layer`: candidates at or above this are skipped.
    let mut floor: Option<Priority> = None;
    // `revert-layer` in an important style attribute: style attribute and
    // animation declarations are skipped.
    let mut skip_attached = false;
    for candidate in candidates {
        if ceiling.is_some_and(|c| candidate.level >= c)
            || floor.is_some_and(|f| candidate.priority >= f)
            || (skip_attached
                && (candidate.priority.inline || candidate.priority.tier == ANIMATION_TIER))
        {
            continue;
        }
        match &candidate.declaration.value {
            DeclaredValue::CssWide(CssWideKeyword::Initial) => return Resolved::Initial,
            DeclaredValue::CssWide(CssWideKeyword::Inherit) => {
                return Resolved::Inherit(candidate.declaration.property.longhand());
            }
            DeclaredValue::CssWide(CssWideKeyword::Unset) => return Resolved::Unset,
            DeclaredValue::CssWide(CssWideKeyword::Revert) => {
                if candidate.level == RevertLevel::UserAgent {
                    return Resolved::Unset;
                }
                ceiling = Some(candidate.level);
            }
            DeclaredValue::CssWide(CssWideKeyword::RevertLayer) => {
                match candidate.revert_layer_floor() {
                    Some(f) => floor = Some(f),
                    None => skip_attached = true,
                }
            }
            value => return Resolved::Declared(value, candidate.declaration.property.longhand()),
        }
    }
    Resolved::Unset
}

enum ResolvedExtra<'a> {
    Declared(&'a ExtraValue),
    Initial,
    Inherit,
    Unset,
}

fn resolve_extra<'a, 'b: 'a>(
    candidates: impl Iterator<Item = &'a ExtraCandidate<'b>>,
) -> ResolvedExtra<'b> {
    let mut ceiling: Option<RevertLevel> = None;
    let mut floor: Option<Priority> = None;
    let mut skip_attached = false;
    for candidate in candidates {
        if ceiling.is_some_and(|c| candidate.level >= c)
            || floor.is_some_and(|f| candidate.priority >= f)
            || (skip_attached
                && (candidate.priority.inline || candidate.priority.tier == ANIMATION_TIER))
        {
            continue;
        }
        match &candidate.declaration.value {
            ExtraValue::CssWide(CssWideKeyword::Initial) => return ResolvedExtra::Initial,
            ExtraValue::CssWide(CssWideKeyword::Inherit) => return ResolvedExtra::Inherit,
            ExtraValue::CssWide(CssWideKeyword::Unset) => return ResolvedExtra::Unset,
            ExtraValue::CssWide(CssWideKeyword::Revert) => {
                if candidate.level == RevertLevel::UserAgent {
                    return ResolvedExtra::Unset;
                }
                ceiling = Some(candidate.level);
            }
            ExtraValue::CssWide(CssWideKeyword::RevertLayer) => {
                match candidate.revert_layer_floor() {
                    Some(f) => floor = Some(f),
                    None => skip_attached = true,
                }
            }
            value => return ResolvedExtra::Declared(value),
        }
    }
    ResolvedExtra::Unset
}
