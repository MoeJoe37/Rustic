//! Style sharing among siblings and cousins (`perf.style`, PERF-06).
//!
//! Two elements share one computed style when their matching inputs are
//! exactly equal, so the second one copies the first one's
//! [`crate::ElementStyle`] instead of going through the cascade:
//!
//! - **The same ancestor chain.** Every element gets a *chain id*, interned
//!   from its parent's chain id and its own namespace, local name,
//!   attributes (names and values, in order), user-action states and
//!   top-layer state. Equal chain ids mean equal elements with equal
//!   ancestors, compared exactly (no hashes decide equality).
//! - **The same parent style.** Every style a walk produces gets a *style
//!   id*; a copied style keeps the id of the style it copies, and so does
//!   a style cascaded for an element that may not share (below) when its
//!   computed style equals that of the first element with the same chain
//!   and parent style; any other style gets a fresh id. Equal ids mean
//!   equal computed styles, which is all a child reads from its parent, so
//!   cousins under position-dependent parents still share.
//!
//! Without selectors that look at siblings, children, positions or form
//! state, the cascade, presentational hints and inheritance of an element
//! are a function of those two keys and the document-wide inputs (the root
//! style, the media environment, the sheets), which a walk holds fixed.
//! [`SharePolicy`] finds the selectors that do look elsewhere and keeps
//! every element that their subject compound could match out of sharing;
//! when one could match any element, sharing is off for the walk. Shadow
//! trees, container queries and `@scope` rules turn it off too (or, for
//! scoped rules, treat their selectors as position-dependent), as do the
//! presentational hints that read siblings (MathML scripts, a fieldset's
//! first legend).
//!
//! A share cache lives for one walk (one restyle): the next restyle starts
//! empty, so mutations, stylesheet changes and `css.invalidation`'s dirty
//! sets can never meet a stale entry.

use std::collections::HashMap;

use rustic_css::{Combinator, ComplexSelector, PseudoClass, SelectorList, SimpleSelector};
use rustic_dom::Element;

use crate::cascade::CascadeCore;
use crate::text::is_html_whitespace;
use crate::{DomElement, ElementView};

const MATHML: &str = "http://www.w3.org/1998/Math/MathML";

/// At most this many distinct ancestor chains are interned per walk; past
/// it new chains get no id and their elements no sharing (memory bound).
const MAX_CHAINS: usize = 1 << 20;

/// The tag, IDs and classes a subject compound requires (ASCII-lowercased;
/// `None` tag for any).
#[derive(Clone, Debug)]
struct Subject {
    local: Option<String>,
    ids: Vec<String>,
    classes: Vec<String>,
}

/// Which elements may share styles in a walk with a given cascade.
#[derive(Clone, Debug)]
pub(crate) struct SharePolicy {
    enabled: bool,
    /// Subjects of selectors that look beyond an element's chain.
    position_dependent: Vec<Subject>,
}

impl SharePolicy {
    /// The policy for `cascade`; `blocked` turns sharing off (shadow
    /// roots, a scoped `querySelector` context, or not asked for).
    pub(crate) fn new(cascade: &CascadeCore, blocked: bool) -> Self {
        let mut policy = Self {
            enabled: !blocked && !cascade.has_container_queries(),
            position_dependent: Vec::new(),
        };
        if !policy.enabled {
            return policy;
        }
        for sheet in cascade.sheets() {
            for rule in &sheet.rules {
                let scoped = rule.scope.is_some();
                for selector in rule.selectors.selectors() {
                    if !scoped && chain_determined(selector) {
                        continue;
                    }
                    match subject(selector) {
                        Some(subject) => policy.position_dependent.push(subject),
                        None => {
                            policy.enabled = false;
                            policy.position_dependent.clear();
                            return policy;
                        }
                    }
                }
            }
        }
        policy
    }

    /// Whether sharing is on for the walk.
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    /// Whether `element` may take or give a shared style.
    pub(crate) fn eligible(&self, element: &DomElement<'_>) -> bool {
        if !self.enabled {
            return false;
        }
        // Presentational hints that read siblings.
        if element.namespace() == Some(MATHML)
            || element.local_name().eq_ignore_ascii_case("legend")
        {
            return false;
        }
        !self
            .position_dependent
            .iter()
            .any(|subject| subject_might_match(subject, element))
    }
}

/// Whether `selector` matches an element exactly when it matches every
/// element with an equal ancestor chain (module docs).
fn chain_determined(selector: &ComplexSelector) -> bool {
    if selector
        .combinators()
        .iter()
        .any(|c| matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling))
    {
        return false;
    }
    selector.compounds().iter().all(|compound| {
        compound
            .simple_selectors()
            .iter()
            .all(|simple| match simple {
                SimpleSelector::PseudoClass(class) => pseudo_class_chain_determined(class),
                SimpleSelector::Nesting(Some(parent)) => list_chain_determined(parent),
                SimpleSelector::Nesting(None) | SimpleSelector::RelativeAnchor => false,
                SimpleSelector::Type { .. }
                | SimpleSelector::Universal { .. }
                | SimpleSelector::Id(_)
                | SimpleSelector::Class(_)
                | SimpleSelector::Attribute(_) => true,
            })
    })
}

fn list_chain_determined(list: &SelectorList) -> bool {
    list.selectors().iter().all(chain_determined)
}

fn pseudo_class_chain_determined(class: &PseudoClass) -> bool {
    match class {
        // The element itself and its ancestors' attributes and states,
        // plus document-wide facts (the root, `<meta>` language pragmas).
        PseudoClass::Root
        | PseudoClass::AnyLink { .. }
        | PseudoClass::Visited
        | PseudoClass::State(_)
        | PseudoClass::Lang(_)
        | PseudoClass::Form(rustic_css::FormState::Modal | rustic_css::FormState::PopoverOpen) => {
            true
        }
        PseudoClass::Is(list) | PseudoClass::Where(list) | PseudoClass::Not(list) => {
            list_chain_determined(list)
        }
        // Children, siblings, text, form state and scoping roots.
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

/// The tag, IDs and classes `selector`'s subject compound requires, or
/// `None` when it requires none of them (it may match any element).
fn subject(selector: &ComplexSelector) -> Option<Subject> {
    let compound = selector.compounds().last()?;
    let mut out = Subject {
        local: None,
        ids: Vec::new(),
        classes: Vec::new(),
    };
    for simple in compound.simple_selectors() {
        match simple {
            SimpleSelector::Type { local, .. } => out.local = Some(local.to_ascii_lowercase()),
            SimpleSelector::Id(id) => out.ids.push(id.to_ascii_lowercase()),
            SimpleSelector::Class(class) => out.classes.push(class.to_ascii_lowercase()),
            _ => {}
        }
    }
    (out.local.is_some() || !out.ids.is_empty() || !out.classes.is_empty()).then_some(out)
}

fn units_eq_ignore_ascii_case(units: &[u16], text: &str) -> bool {
    let mut other = text.encode_utf16();
    let fold = |u: u16| {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&u) {
            u + 32
        } else {
            u
        }
    };
    units
        .iter()
        .all(|&u| other.next().is_some_and(|o| fold(o) == fold(u)))
        && other.next().is_none()
}

/// Whether `subject` could match `element` (ASCII case-insensitively, so
/// never `false` for an element it matches).
fn subject_might_match(subject: &Subject, element: &DomElement<'_>) -> bool {
    if subject
        .local
        .as_deref()
        .is_some_and(|local| !element.local_name().eq_ignore_ascii_case(local))
    {
        return false;
    }
    let attribute = |name: &str| {
        element
            .attributes()
            .find(|a| a.namespace.is_none() && a.local == name)
            .map(|a| a.value)
    };
    if !subject.ids.is_empty() {
        let Some(id) = attribute("id") else {
            return false;
        };
        if !subject
            .ids
            .iter()
            .all(|wanted| units_eq_ignore_ascii_case(id, wanted))
        {
            return false;
        }
    }
    if !subject.classes.is_empty() {
        let Some(classes) = attribute("class") else {
            return false;
        };
        return subject.classes.iter().all(|wanted| {
            classes
                .split(|&u| is_html_whitespace(u))
                .any(|token| units_eq_ignore_ascii_case(token, wanted))
        });
    }
    true
}

/// One attribute: namespace, local name, value.
type Attr<'a> = (Option<&'a str>, &'a str, &'a [u16]);

/// One element as its chain sees it, borrowed from the document.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ChainLink<'a> {
    parent: u32,
    namespace: Option<&'a str>,
    local: &'a str,
    attributes: Box<[Attr<'a>]>,
    states: u16,
}

fn link<'a>(parent: u32, element: &DomElement<'a>, own: &'a Element) -> ChainLink<'a> {
    let mut states = 0u16;
    for (bit, state) in [
        rustic_css::ElementState::Hover,
        rustic_css::ElementState::Active,
        rustic_css::ElementState::Focus,
        rustic_css::ElementState::FocusVisible,
        rustic_css::ElementState::FocusWithin,
        rustic_css::ElementState::Target,
    ]
    .into_iter()
    .enumerate()
    {
        if element.in_state(state) {
            states |= 1 << bit;
        }
    }
    match element.top_layer() {
        Some(rustic_dom::TopLayer::Modal) => states |= 1 << 8,
        Some(rustic_dom::TopLayer::Popover) => states |= 1 << 9,
        None => {}
    }
    ChainLink {
        parent,
        namespace: own.name().namespace(),
        local: own.name().local(),
        attributes: own
            .attributes()
            .iter()
            .map(|a| (a.name().namespace(), a.name().local(), a.value().as_units()))
            .collect(),
        states,
    }
}

/// One walk's (or one parallel worker's) sharing state.
#[derive(Debug)]
pub(crate) struct ShareCache<'a> {
    chains: HashMap<ChainLink<'a>, u32>,
    /// (chain id, parent style id) to the index of the style to copy in
    /// the walk's output and that style's id.
    styles: HashMap<(u32, u64), (usize, u64)>,
    max_styles: usize,
    next_id: u64,
}

/// Chain id meaning "no chain": its element and descendants never share.
pub(crate) const NO_CHAIN: u32 = 0;

impl<'a> ShareCache<'a> {
    /// An empty cache handing out style ids from `first_id` on (each
    /// worker of a walk gets a disjoint range) and holding at most
    /// `max_styles` shareable styles.
    pub(crate) fn new(first_id: u64, max_styles: usize) -> Self {
        Self {
            chains: HashMap::new(),
            styles: HashMap::new(),
            max_styles,
            next_id: first_id,
        }
    }

    /// A fresh style id.
    pub(crate) fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The chain id of `element` under a parent with chain `parent`.
    pub(crate) fn chain(&mut self, parent: u32, element: &DomElement<'a>) -> u32 {
        let Some(own) = element.element_ref() else {
            return NO_CHAIN;
        };
        let key = link(parent, element, own);
        if let Some(&id) = self.chains.get(&key) {
            return id;
        }
        if self.chains.len() >= MAX_CHAINS {
            return NO_CHAIN;
        }
        let id = u32::try_from(self.chains.len() + 1).unwrap_or(NO_CHAIN);
        if id != NO_CHAIN {
            self.chains.insert(key, id);
        }
        id
    }

    /// The output index and style id of the first style seen with this
    /// chain and parent style. For an eligible element it is a style to
    /// copy; for any other, a candidate whose id it may reuse when its
    /// computed style turns out equal (so its children can share).
    pub(crate) fn find(&self, chain: u32, parent_style: u64) -> Option<(usize, u64)> {
        if chain == NO_CHAIN {
            return None;
        }
        self.styles.get(&(chain, parent_style)).copied()
    }

    /// Record the style at output `index` (id `style`) for later elements.
    pub(crate) fn offer(&mut self, chain: u32, parent_style: u64, index: usize, style: u64) {
        if chain != NO_CHAIN && self.styles.len() < self.max_styles {
            self.styles
                .entry((chain, parent_style))
                .or_insert((index, style));
        }
    }
}
