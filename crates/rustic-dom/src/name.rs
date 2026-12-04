use crate::DomError;
use crate::static_names::STATIC_NAMES;

/// Namespace used for HTML elements.
pub const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
/// Namespace used for SVG elements.
pub const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
/// Namespace used for MathML elements.
pub const MATHML_NAMESPACE: &str = "http://www.w3.org/1998/Math/MathML";
const XLINK_NAMESPACE: &str = "http://www.w3.org/1999/xlink";
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// The namespaces a name refers to by code (`code - 1` indexes it).
const NAMESPACES: [&str; 6] = [
    HTML_NAMESPACE,
    SVG_NAMESPACE,
    MATHML_NAMESPACE,
    XLINK_NAMESPACE,
    XML_NAMESPACE,
    XMLNS_NAMESPACE,
];
/// No namespace.
const NO_NAMESPACE: u8 = 0;
/// A namespace outside [`NAMESPACES`], kept in [`NameExtra`].
const OTHER_NAMESPACE: u8 = u8::MAX;

/// A well-known local name's index in [`STATIC_NAMES`], if it is one.
fn static_index(value: &str) -> Option<u16> {
    // The table has a few hundred entries (a test checks it fits).
    STATIC_NAMES
        .binary_search(&value)
        .ok()
        .map(|index| index as u16)
}

/// What few names have: a prefix, or a namespace outside the known ones.
#[derive(Clone)]
struct NameExtra {
    namespace: Option<Box<str>>,
    prefix: Option<Box<str>>,
}

/// Namespace, optional prefix, and local name supplied by a trusted parser.
///
/// This low-level representation preserves case and does not implement public
/// `createElement`/`createElementNS` validation or HTML name normalization.
///
/// Stored compactly (PERF-10, ADR 0119): well-known local names point into
/// a static table, the common namespaces are a one-byte code, and the rare
/// prefix or other namespace is boxed. Every element and attribute has one,
/// so this is 32 bytes with usually no allocation, where three owned
/// strings took 48 bytes and two or three allocations.
#[derive(Clone)]
pub struct QualifiedName {
    /// The local name when it is not well known.
    owned_local: Option<Box<str>>,
    extra: Option<Box<NameExtra>>,
    /// The local name's index in [`STATIC_NAMES`] when `owned_local` is
    /// `None`.
    local_index: u16,
    namespace: u8,
}

impl std::fmt::Debug for QualifiedName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QualifiedName")
            .field("namespace", &self.namespace())
            .field("prefix", &self.prefix())
            .field("local", &self.local())
            .finish()
    }
}

impl PartialEq for QualifiedName {
    fn eq(&self, other: &Self) -> bool {
        self.same_expanded_name(other) && self.prefix() == other.prefix()
    }
}

impl Eq for QualifiedName {}

impl QualifiedName {
    /// Retain a parsed name; empty namespace/prefix strings become absent.
    pub fn from_parsed(
        namespace: Option<&str>,
        prefix: Option<&str>,
        local: &str,
    ) -> Result<Self, DomError> {
        let namespace = namespace.filter(|value| !value.is_empty());
        let prefix = prefix.filter(|value| !value.is_empty());
        if local.is_empty() || (prefix.is_some() && namespace.is_none()) {
            return Err(DomError::InvalidName);
        }
        let code = match namespace {
            None => NO_NAMESPACE,
            Some(namespace) => NAMESPACES
                .iter()
                .position(|&known| known == namespace)
                // At most six known namespaces.
                .map_or(OTHER_NAMESPACE, |index| index as u8 + 1),
        };
        let other = namespace.filter(|_| code == OTHER_NAMESPACE);
        let extra = (other.is_some() || prefix.is_some()).then(|| {
            Box::new(NameExtra {
                namespace: other.map(Into::into),
                prefix: prefix.map(Into::into),
            })
        });
        let index = static_index(local);
        Ok(Self {
            owned_local: index.is_none().then(|| local.into()),
            local_index: index.unwrap_or(0),
            extra,
            namespace: code,
        })
    }

    /// An already-normalized HTML local name.
    pub fn html(local: &str) -> Result<Self, DomError> {
        Self::from_parsed(Some(HTML_NAMESPACE), None, local)
    }

    /// Namespace URI; absent and empty namespaces have one representation.
    pub fn namespace(&self) -> Option<&str> {
        match self.namespace {
            NO_NAMESPACE => None,
            OTHER_NAMESPACE => self.extra.as_ref()?.namespace.as_deref(),
            code => NAMESPACES.get(usize::from(code) - 1).copied(),
        }
    }

    /// Namespace prefix, if present.
    pub fn prefix(&self) -> Option<&str> {
        self.extra.as_ref()?.prefix.as_deref()
    }

    /// Local name, preserving the parser's case.
    pub fn local(&self) -> &str {
        match &self.owned_local {
            Some(local) => local,
            None => STATIC_NAMES[usize::from(self.local_index)],
        }
    }

    pub(crate) fn same_expanded_name(&self, other: &Self) -> bool {
        self.namespace() == other.namespace() && self.local() == other.local()
    }

    pub(crate) fn data_bytes(&self) -> Result<usize, DomError> {
        self.local()
            .len()
            .checked_add(self.namespace().map_or(0, str::len))
            .and_then(|bytes| bytes.checked_add(self.prefix().map_or(0, str::len)))
            .ok_or(DomError::DataLimit)
    }
}

/// Whether `value` matches the XML 1.0 (Fifth Edition) `Name` production.
pub(crate) fn is_xml_name(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(is_name_start) && chars.all(is_name_char)
}

fn is_name_start(c: char) -> bool {
    matches!(c,
        ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start(c)
        || matches!(c,
            '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

#[cfg(test)]
mod tests {
    use super::is_xml_name;

    #[test]
    fn xml_name_production_boundaries() {
        for name in [
            "a",
            "xml-stylesheet",
            "_x.1",
            ":",
            "é",
            "a\u{B7}",
            "\u{10000}",
        ] {
            assert!(is_xml_name(name), "{name:?}");
        }
        for name in [
            "", "1a", "-a", ".a", "a b", "a?", "\u{B7}", "\u{D7}", "\u{FFFE}",
        ] {
            assert!(!is_xml_name(name), "{name:?}");
        }
    }
}

#[cfg(test)]
mod compact_tests {
    use super::*;

    #[test]
    fn static_names_are_sorted_and_unique() {
        assert!(STATIC_NAMES.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(STATIC_NAMES.len() <= usize::from(u16::MAX));
    }

    #[test]
    fn compact_names_read_back_exactly() {
        // Four words: 32 bytes on 64-bit targets, 16 on 32-bit ones.
        assert_eq!(size_of::<QualifiedName>(), 4 * size_of::<usize>());
        let cases = [
            (Some(HTML_NAMESPACE), None, "div"),
            (Some(SVG_NAMESPACE), None, "foreignObject"),
            (Some(XLINK_NAMESPACE), Some("xlink"), "href"),
            (Some("urn:example"), Some("ex"), "custom-thing"),
            (Some("urn:example"), None, "p"),
            (None, None, "data-unknown-attribute"),
            (None, None, "class"),
        ];
        for (namespace, prefix, local) in cases {
            let name = QualifiedName::from_parsed(namespace, prefix, local).unwrap();
            assert_eq!(name.namespace(), namespace);
            assert_eq!(name.prefix(), prefix);
            assert_eq!(name.local(), local);
            assert_eq!(name.clone(), name);
        }
        let html = QualifiedName::html("p").unwrap();
        let other = QualifiedName::from_parsed(Some("urn:example"), None, "p").unwrap();
        assert_ne!(html, other);
        assert!(!html.same_expanded_name(&other));
        let prefixed = QualifiedName::from_parsed(Some(SVG_NAMESPACE), Some("s"), "g").unwrap();
        let plain = QualifiedName::from_parsed(Some(SVG_NAMESPACE), None, "g").unwrap();
        assert_ne!(prefixed, plain);
        assert!(prefixed.same_expanded_name(&plain));
        assert_eq!(prefixed.data_bytes().unwrap(), 1 + SVG_NAMESPACE.len() + 1);
    }
}
