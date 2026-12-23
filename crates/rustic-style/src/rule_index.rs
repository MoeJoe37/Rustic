//! Rightmost-compound selector bucketing for fast cascade lookup.
//!
//! Each selector of a stylesheet is placed in exactly one bucket chosen from
//! its subject (rightmost) compound in priority order: `#id`, rarest `.class`,
//! tag name, rarest `[attr]`, or `universal`. A 2-pass build counts class and
//! attribute frequencies across the sheet so framework-wide scoping classes
//! (such as Polymer/ShadyCSS `.style-scope`) do not dominate buckets when a
//! more specific class or attribute is also present.
//!
//! All keys reuse [`crate::bloom`]'s ASCII-case-folded FNV-1a hashes so HTML
//! tag/attribute matching and quirks-mode ID/class matching never suffer false
//! negatives.

use std::collections::HashMap;

use rustic_css::{PseudoElement, SimpleSelector};

use crate::bloom::{ATTR_SALT, CLASS_SALT, ID_SALT, TAG_SALT, hash_str, hash_units};
use crate::text::is_html_whitespace;
use crate::{ElementView, StyleSheet};

/// One selector slot inside a [`StyleSheet`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SelectorEntry {
    pub(crate) rule_index: u32,
    pub(crate) selector_index: u32,
}

/// Buckets of selectors sharing the same subject pseudo-element (or none).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SelectorBuckets {
    by_id: HashMap<u32, Vec<SelectorEntry>>,
    by_class: HashMap<u32, Vec<SelectorEntry>>,
    by_tag: HashMap<u32, Vec<SelectorEntry>>,
    by_attr: HashMap<u32, Vec<SelectorEntry>>,
    universal: Vec<SelectorEntry>,
}

impl SelectorBuckets {
    /// Call `f` for every candidate selector that could match an element with
    /// `keys`.
    pub(crate) fn for_each_candidate(&self, keys: &ElementKeys, mut f: impl FnMut(SelectorEntry)) {
        if let Some(id) = keys.id {
            if let Some(entries) = self.by_id.get(&id) {
                for &entry in entries {
                    f(entry);
                }
            }
        }
        for &class in &keys.classes {
            if let Some(entries) = self.by_class.get(&class) {
                for &entry in entries {
                    f(entry);
                }
            }
        }
        if let Some(entries) = self.by_tag.get(&keys.tag) {
            for &entry in entries {
                f(entry);
            }
        }
        for &attr in &keys.attrs {
            if let Some(entries) = self.by_attr.get(&attr) {
                for &entry in entries {
                    f(entry);
                }
            }
        }
        for &entry in &self.universal {
            f(entry);
        }
    }
}

/// Per-stylesheet selector index built once when the sheet joins a cascade.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RuleIndex {
    pub(crate) normal: SelectorBuckets,
    pseudos: Vec<(PseudoElement, SelectorBuckets)>,
    pub(crate) scoped: Vec<u32>,
}

impl RuleIndex {
    /// Build the index for `sheet` using 2-pass rarest-class/attribute
    /// selection on each selector's subject compound.
    pub(crate) fn build(sheet: &StyleSheet) -> Self {
        let mut index = Self::default();
        let mut class_freq: HashMap<u32, u32> = HashMap::new();
        let mut attr_freq: HashMap<u32, u32> = HashMap::new();

        // Pass 1: count subject class and attribute frequencies.
        for rule in &sheet.rules {
            let scoped = rule.scope.is_some();
            for selector in rule.selectors.selectors() {
                if scoped && selector.pseudo_element().is_none() {
                    continue;
                }
                let Some(subject) = selector.compounds().last() else {
                    continue;
                };
                for simple in subject.simple_selectors() {
                    match simple {
                        SimpleSelector::Class(class) => {
                            let h = hash_str(CLASS_SALT, class);
                            let count = class_freq.entry(h).or_insert(0);
                            *count = count.saturating_add(1);
                        }
                        SimpleSelector::Attribute(attr) => {
                            let h = hash_str(ATTR_SALT, &attr.local);
                            let count = attr_freq.entry(h).or_insert(0);
                            *count = count.saturating_add(1);
                        }
                        _ => {}
                    }
                }
            }
        }

        // Pass 2: insert every selector into its single best bucket.
        for (rule_index, rule) in sheet.rules.iter().enumerate() {
            let ri = u32::try_from(rule_index).expect("rule count fits u32");
            let scoped = rule.scope.is_some();
            if scoped {
                index.scoped.push(ri);
            }
            for (selector_index, selector) in rule.selectors.selectors().iter().enumerate() {
                let pseudo = selector.pseudo_element();
                if scoped && pseudo.is_none() {
                    continue;
                }
                let si = u32::try_from(selector_index).expect("selector count fits u32");
                let entry = SelectorEntry {
                    rule_index: ri,
                    selector_index: si,
                };
                let buckets = match pseudo {
                    None => &mut index.normal,
                    Some(p) => index.pseudo_mut(p),
                };
                let Some(subject) = selector.compounds().last() else {
                    buckets.universal.push(entry);
                    continue;
                };
                insert_subject(
                    buckets,
                    subject.simple_selectors(),
                    &class_freq,
                    &attr_freq,
                    entry,
                );
            }
        }

        index
    }

    pub(crate) fn pseudo(&self, pseudo: PseudoElement) -> Option<&SelectorBuckets> {
        self.pseudos
            .iter()
            .find(|(p, _)| *p == pseudo)
            .map(|(_, buckets)| buckets)
    }

    fn pseudo_mut(&mut self, pseudo: PseudoElement) -> &mut SelectorBuckets {
        if let Some(pos) = self.pseudos.iter().position(|(p, _)| *p == pseudo) {
            return &mut self.pseudos[pos].1;
        }
        self.pseudos.push((pseudo, SelectorBuckets::default()));
        &mut self.pseudos.last_mut().expect("just pushed").1
    }
}

fn insert_subject(
    buckets: &mut SelectorBuckets,
    simples: &[SimpleSelector],
    class_freq: &HashMap<u32, u32>,
    attr_freq: &HashMap<u32, u32>,
    entry: SelectorEntry,
) {
    let mut best_class: Option<(u32, u32)> = None;
    let mut first_tag: Option<u32> = None;
    let mut best_attr: Option<(u32, u32)> = None;

    for simple in simples {
        match simple {
            SimpleSelector::Id(id) => {
                buckets
                    .by_id
                    .entry(hash_str(ID_SALT, id))
                    .or_default()
                    .push(entry);
                return;
            }
            SimpleSelector::Class(class) => {
                let h = hash_str(CLASS_SALT, class);
                let freq = class_freq.get(&h).copied().unwrap_or(u32::MAX);
                if best_class.is_none_or(|(_, best)| freq < best) {
                    best_class = Some((h, freq));
                }
            }
            SimpleSelector::Type { local, .. } => {
                if first_tag.is_none() {
                    first_tag = Some(hash_str(TAG_SALT, local));
                }
            }
            SimpleSelector::Attribute(attr) => {
                let h = hash_str(ATTR_SALT, &attr.local);
                let freq = attr_freq.get(&h).copied().unwrap_or(u32::MAX);
                if best_attr.is_none_or(|(_, best)| freq < best) {
                    best_attr = Some((h, freq));
                }
            }
            _ => {}
        }
    }

    if let Some((h, _)) = best_class {
        buckets.by_class.entry(h).or_default().push(entry);
    } else if let Some(h) = first_tag {
        buckets.by_tag.entry(h).or_default().push(entry);
    } else if let Some((h, _)) = best_attr {
        buckets.by_attr.entry(h).or_default().push(entry);
    } else {
        buckets.universal.push(entry);
    }
}

/// Pre-hashed lookup keys extracted once per element before scanning sheets.
#[derive(Clone, Debug, Default)]
pub(crate) struct ElementKeys {
    pub(crate) tag: u32,
    pub(crate) id: Option<u32>,
    pub(crate) classes: Vec<u32>,
    pub(crate) attrs: Vec<u32>,
}

impl ElementKeys {
    /// Extract deduplicated ASCII-case-folded lookup keys from `element`.
    pub(crate) fn of<E: ElementView>(element: E) -> Self {
        let tag = hash_str(TAG_SALT, element.local_name());
        let mut id = None;
        let mut classes = Vec::new();
        let mut attrs = Vec::new();

        for attr in element.attributes() {
            attrs.push(hash_str(ATTR_SALT, attr.local));
            if attr.namespace.is_some() {
                continue;
            }
            if attr.local == "id" {
                if id.is_none() {
                    id = Some(hash_units(ID_SALT, attr.value.iter().copied()));
                }
            } else if attr.local == "class" {
                for token in attr.value.split(|&u| is_html_whitespace(u)) {
                    if !token.is_empty() {
                        classes.push(hash_units(CLASS_SALT, token.iter().copied()));
                    }
                }
            }
        }

        classes.sort_unstable();
        classes.dedup();
        attrs.sort_unstable();
        attrs.dedup();

        Self {
            tag,
            id,
            classes,
            attrs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::MatchCache;
    use crate::{Cascade, ComputedStyle, DomElement, MatchContext, Origin, StyleInputs};
    use rustic_css::{CssParser, PropertyId};
    use rustic_html::HtmlDocumentParser;

    fn parse_sheet(css: &str) -> StyleSheet {
        StyleSheet::parse(&CssParser::default(), css, Origin::Author)
            .expect("sheet")
            .0
    }

    fn parse_doc(html: &str) -> rustic_html::ParsedDocument {
        let mut parser = HtmlDocumentParser::default();
        parser.feed(html.as_bytes()).expect("feed");
        parser.finish().expect("finish")
    }

    fn find_by_id<'a>(doc: &'a rustic_dom::Document, id: &str) -> DomElement<'a> {
        let mut stack = vec![doc.root()];
        while let Some(node) = stack.pop() {
            if let Some(el) = DomElement::new(doc, node) {
                if el
                    .attributes()
                    .any(|a| a.local == "id" && String::from_utf16_lossy(a.value) == id)
                {
                    return el;
                }
            }
            for child in doc.children(node).expect("children") {
                stack.push(child);
            }
        }
        panic!("element with id={id} not found");
    }

    #[test]
    fn picks_rarest_class_bucket_for_framework_scoping_classes() {
        let sheet = parse_sheet(
            "
            .style-scope.alpha { color: red; }
            .style-scope.beta { color: green; }
            .style-scope.gamma { color: blue; }
            .style-scope.delta { color: black; }
            ",
        );
        let index = RuleIndex::build(&sheet);

        let common = hash_str(CLASS_SALT, "style-scope");
        let alpha = hash_str(CLASS_SALT, "alpha");
        let beta = hash_str(CLASS_SALT, "beta");

        assert!(
            !index.normal.by_class.contains_key(&common),
            "common .style-scope class must not collect rules that have a rarer class"
        );
        assert_eq!(index.normal.by_class.get(&alpha).map(Vec::len), Some(1));
        assert_eq!(index.normal.by_class.get(&beta).map(Vec::len), Some(1));
    }

    #[test]
    fn multi_selector_rule_matches_once_with_max_specificity() {
        let parsed = parse_doc(r#"<!doctype html><div id="t" class="a b"></div>"#);
        let el = find_by_id(parsed.document(), "t");
        let mut cascade = Cascade::new();
        cascade.push(parse_sheet(
            r#"
            .a, div.b { color: red; }
            .c { color: green; }
            "#,
        ));
        // .a (0,1,0) and div.b (0,1,1) belong to the same rule; .c does not match.
        // Adding a competing (0,1,0) rule after it should still lose to div.b's (0,1,1).
        cascade.push(parse_sheet(".a { color: blue; }"));
        let style = cascade.specified_style(el, &MatchContext::html(), &[], None);
        assert_eq!(style.get(PropertyId::Color).to_string(), "rgb(255, 0, 0)");
    }

    #[test]
    fn quirks_and_html_case_folding_have_no_false_negatives() {
        // Quirks mode document (no doctype).
        let parsed = parse_doc(r#"<DIV id="MyId" class="MyClass" DATA-Foo="1"></DIV>"#);
        let el = find_by_id(parsed.document(), "MyId");
        let mut cascade = Cascade::new();
        cascade.push(parse_sheet(
            r#"
            #myid { color: red; }
            .myclass { display: flex; }
            div { margin-top: 4px; }
            [data-foo] { padding-top: 2px; }
            "#,
        ));
        let cx = MatchContext {
            html_document: true,
            quirks: true,
            scope: None,
        };
        let style = cascade.specified_style(el, &cx, &[], None);
        assert_eq!(style.get(PropertyId::Color).to_string(), "rgb(255, 0, 0)");
        assert_eq!(style.get(PropertyId::Display).to_string(), "flex");
        assert_eq!(style.get(PropertyId::MarginTop).to_string(), "4px");
        assert_eq!(style.get(PropertyId::PaddingTop).to_string(), "2px");
    }

    #[test]
    fn pseudo_element_and_scope_rules_match_identically() {
        let parsed =
            parse_doc(r#"<!doctype html><div id="root"><span id="t" class="hit">x</span></div>"#);
        let el = find_by_id(parsed.document(), "t");
        let mut cascade = Cascade::new();
        cascade.push(parse_sheet(
            r#"
            @scope (#root) {
                .hit { color: green; }
                .hit::before { content: "ok"; color: blue; }
            }
            .hit::after { color: red; }
            "#,
        ));
        let cx = MatchContext::html();
        let style = cascade.specified_style(el, &cx, &[], None);
        assert_eq!(style.get(PropertyId::Color).to_string(), "rgb(0, 128, 0)");

        let originating = ComputedStyle::initial();
        let cache = MatchCache::default();
        let inputs = StyleInputs::document();
        let before = cascade
            .core()
            .specified_pseudo_style_cached_with_bloom(
                el,
                PseudoElement::Before,
                &cx,
                &inputs,
                &originating,
                &cache,
                None,
                None,
            )
            .expect("::before style");
        assert_eq!(before.get(PropertyId::Color).to_string(), "rgb(0, 0, 255)");

        let after = cascade
            .core()
            .specified_pseudo_style_cached_with_bloom(
                el,
                PseudoElement::After,
                &cx,
                &inputs,
                &originating,
                &cache,
                None,
                None,
            )
            .expect("::after style");
        assert_eq!(after.get(PropertyId::Color).to_string(), "rgb(255, 0, 0)");
    }
}
