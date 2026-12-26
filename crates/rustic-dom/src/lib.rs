//! Document-owned node storage for Rustic's parser and future host bindings.
//!
//! This is an internal tree core, not a complete implementation of browser DOM
//! APIs. Detached nodes remain allocated until explicitly destroyed. Destruction
//! is an engine operation; garbage collection marks whole trees through
//! [`TreeMarks`] from the JavaScript heap's collector (`rustic-bindings`).
//!
//! ```
//! use rustic_dom::{Document, DocumentLimits, DomString, NodeKind, QualifiedName};
//! let mut document = Document::new(DocumentLimits::default())?;
//! let element = document.create_element(QualifiedName::html("html")?)?;
//! document.append_child(document.root(), element)?;
//! let text = document.create_text("Hello, Rustic")?;
//! document.append_child(element, text)?;
//! document.append_utf8_character_data(text, " 🚀")?;
//! let NodeKind::Text(value) = document.node(text)?.kind() else { unreachable!() };
//! assert_eq!(value, &DomString::from("Hello, Rustic 🚀"));
//! assert_eq!(document.node(text)?.parent(), Some(element));
//! # Ok::<(), rustic_dom::DomError>(())
//! ```

#![warn(missing_docs)]

mod document;
mod dump;
mod error;
mod name;
mod node;
mod serialize;
mod static_names;
mod storage;
mod string;
mod traversal;

pub use document::is_custom_element_name;
pub use document::marking::TreeMarks;
pub use document::{
    Adopted, BoundaryPoint, Document, DocumentFormat, DocumentLimits, FlatWalk, InvariantViolation,
    IteratorState, LiveId, MAX_LIVE_ENTRIES, MutationEntry, ReadyState, SlotMap, StyleMutation,
    TopLayer,
};
pub use dump::DumpError;
pub use error::DomError;
pub use name::{HTML_NAMESPACE, MATHML_NAMESPACE, QualifiedName, SVG_NAMESPACE};
pub use node::{
    Attribute, DocumentType, Element, Node, NodeKind, ProcessingInstruction, ShadowRootMode,
    ShadowRootOptions, SlotAssignment,
};
pub use rustic_base::{DocumentId, NodeId};
pub use serialize::SerializeOptions;
pub use string::DomString;
pub use traversal::Walk;
