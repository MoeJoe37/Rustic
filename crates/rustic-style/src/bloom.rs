//! The ancestor Bloom filter (`perf.style`, PERF-06).
//!
//! A style walk keeps a counting Bloom filter of the tag names, IDs and
//! classes of the element's ancestors. Each selector of a cascade carries
//! the hashes its ancestor compounds require ([`SelectorHashes`], computed
//! once when the sheet joins the cascade), so a descendant or child
//! selector whose required ancestor tag, ID or class is certainly absent is
//! rejected without walking the ancestors.
//!
//! The filter never gives a false negative: names are ASCII-lowercased on
//! both sides (matching is never looser than that), counters that reach
//! `u8::MAX` stay pinned, and a selector only requires what every match
//! needs. A false positive just runs the full match. It is only used for
//! the document tree (no shadow roots), where the flat-tree path the walk
//! keeps is the element's real ancestor chain.

use rustic_css::{Combinator, ComplexSelector, SimpleSelector};

use crate::ElementView;
use crate::text::is_html_whitespace;

/// Bits in the filter: hashes are reduced to 12-bit indexes.
const BITS: usize = 4096;
const INDEX_MASK: u32 = (BITS as u32) - 1;
/// At most this many required hashes are kept per selector; dropping the
/// rest only makes the test weaker, never wrong.
const MAX_HASHES: usize = 6;

pub(crate) const TAG_SALT: u32 = 0x5441_4721;
pub(crate) const ID_SALT: u32 = 0x4944_2321;
pub(crate) const CLASS_SALT: u32 = 0x434c_2e21;
pub(crate) const ATTR_SALT: u32 = 0x4154_5452;

/// FNV-1a over ASCII-lowercased UTF-16 code units, salted by kind.
pub(crate) fn hash_units(salt: u32, units: impl Iterator<Item = u16>) -> u32 {
    let mut hash = 0x811c_9dc5_u32 ^ salt;
    for unit in units {
        let folded = if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
            unit + 32
        } else {
            unit
        };
        for byte in folded.to_le_bytes() {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
    }
    // Mix the high bits down so both 12-bit indexes see all of them.
    hash ^ (hash >> 15)
}

pub(crate) fn hash_str(salt: u32, text: &str) -> u32 {
    hash_units(salt, text.encode_utf16())
}

/// The two filter bits of one hash.
fn indexes(hash: u32) -> (usize, usize) {
    (
        (hash & INDEX_MASK) as usize,
        ((hash >> 12) & INDEX_MASK) as usize,
    )
}

/// What a selector's ancestor compounds require: hashes that must all be
/// in the filter, and whether any ancestor is needed at all.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SelectorHashes {
    hashes: [u32; MAX_HASHES],
    len: u8,
    needs_ancestor: bool,
}

impl SelectorHashes {
    /// The requirements of `selector`. Walking right to left from the
    /// subject, a compound reached through `>` or a descendant combinator
    /// is matched against an ancestor of the subject (even after sibling
    /// combinators, since siblings share their parent); a compound reached
    /// through `+` or `~` is a sibling of one and is not required here.
    pub(crate) fn new(selector: &ComplexSelector) -> Self {
        let mut out = Self::default();
        let compounds = selector.compounds();
        let combinators = selector.combinators();
        for index in (0..compounds.len().saturating_sub(1)).rev() {
            if !matches!(
                combinators.get(index),
                Some(Combinator::Child | Combinator::Descendant)
            ) {
                continue;
            }
            out.needs_ancestor = true;
            for simple in compounds[index].simple_selectors() {
                let hash = match simple {
                    SimpleSelector::Type { local, .. } => hash_str(TAG_SALT, local),
                    SimpleSelector::Id(id) => hash_str(ID_SALT, id),
                    SimpleSelector::Class(class) => hash_str(CLASS_SALT, class),
                    _ => continue,
                };
                if usize::from(out.len) < MAX_HASHES {
                    out.hashes[usize::from(out.len)] = hash;
                    out.len += 1;
                }
            }
        }
        out
    }

    fn hashes(&self) -> &[u32] {
        &self.hashes[..usize::from(self.len)]
    }
}

/// A counting Bloom filter of the walk's current ancestors.
#[derive(Clone, Debug)]
pub(crate) struct AncestorFilter {
    counts: Vec<u8>,
    bits: Vec<u64>,
    /// Hashes pushed per ancestor, so a pop removes exactly them.
    pushed: Vec<u32>,
    marks: Vec<usize>,
}

impl AncestorFilter {
    /// An empty filter (no ancestors).
    pub(crate) fn new() -> Self {
        Self {
            counts: vec![0; BITS],
            bits: vec![0; BITS / 64],
            pushed: Vec::new(),
            marks: Vec::new(),
        }
    }

    /// A filter holding the ancestors of `element`, outermost first.
    pub(crate) fn with_ancestors<E: ElementView>(element: Option<E>) -> Self {
        let mut chain = Vec::new();
        let mut at = element;
        while let Some(e) = at {
            at = e.parent_element();
            chain.push(e);
        }
        let mut filter = Self::new();
        for e in chain.into_iter().rev() {
            filter.push(&e);
        }
        filter
    }

    fn insert(&mut self, hash: u32) {
        self.pushed.push(hash);
        let (a, b) = indexes(hash);
        for i in [a, b] {
            self.counts[i] = self.counts[i].saturating_add(1);
            self.bits[i / 64] |= 1 << (i % 64);
        }
    }

    fn remove(&mut self, hash: u32) {
        let (a, b) = indexes(hash);
        for i in [a, b] {
            // A pinned counter may hide more insertions than it counts.
            if self.counts[i] != u8::MAX {
                self.counts[i] -= 1;
                if self.counts[i] == 0 {
                    self.bits[i / 64] &= !(1 << (i % 64));
                }
            }
        }
    }

    fn contains(&self, hash: u32) -> bool {
        let (a, b) = indexes(hash);
        self.bits[a / 64] & (1 << (a % 64)) != 0 && self.bits[b / 64] & (1 << (b % 64)) != 0
    }

    /// Push `element` (the next ancestor, innermost so far).
    pub(crate) fn push<E: ElementView>(&mut self, element: &E) {
        self.marks.push(self.pushed.len());
        self.insert(hash_str(TAG_SALT, element.local_name()));
        for attr in element.attributes() {
            if attr.namespace.is_some() {
                continue;
            }
            if attr.local == "id" {
                self.insert(hash_units(ID_SALT, attr.value.iter().copied()));
            } else if attr.local == "class" {
                for token in attr.value.split(|&u| is_html_whitespace(u)) {
                    if !token.is_empty() {
                        self.insert(hash_units(CLASS_SALT, token.iter().copied()));
                    }
                }
            }
        }
    }

    /// Pop the innermost ancestor.
    pub(crate) fn pop(&mut self) {
        let Some(mark) = self.marks.pop() else {
            return;
        };
        for i in mark..self.pushed.len() {
            self.remove(self.pushed[i]);
        }
        self.pushed.truncate(mark);
    }

    /// Whether a selector with `requirements` might match an element whose
    /// ancestors are in the filter; `false` means it certainly does not.
    pub(crate) fn might_match(&self, requirements: &SelectorHashes) -> bool {
        if requirements.needs_ancestor && self.marks.is_empty() {
            return false;
        }
        requirements.hashes().iter().all(|&h| self.contains(h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_fold_ascii_case_and_agree_across_encodings() {
        assert_eq!(hash_str(TAG_SALT, "DIV"), hash_str(TAG_SALT, "div"));
        let units: Vec<u16> = "Main".encode_utf16().collect();
        assert_eq!(
            hash_units(CLASS_SALT, units.iter().copied()),
            hash_str(CLASS_SALT, "main")
        );
        assert_ne!(hash_str(CLASS_SALT, "a"), hash_str(ID_SALT, "a"));
    }

    #[test]
    fn saturated_counters_never_forget() {
        let mut filter = AncestorFilter::new();
        let hash = hash_str(CLASS_SALT, "x");
        for _ in 0..300 {
            filter.marks.push(filter.pushed.len());
            filter.insert(hash);
        }
        for _ in 0..299 {
            filter.pop();
        }
        assert!(filter.contains(hash));
    }
}
