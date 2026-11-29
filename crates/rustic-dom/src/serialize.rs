//! HTML fragment serialization (WHATWG HTML §13.3 "Serializing HTML
//! fragments", reviewed 2026-11-29), as `innerHTML`, `outerHTML` and
//! `getHTML()` produce it.
//!
//! The walk is iterative (no recursion on content depth) and produces
//! UTF-16 code units. Attribute values escape `&`, U+00A0, `"`, `<` and
//! `>`; text escapes `&`, U+00A0, `<` and `>` except inside raw-text
//! parents. Template contents serialize in place of the template's
//! (empty) children, and serializable shadow roots (when asked for, as
//! `getHTML({serializableShadowRoots})` does) as a declarative
//! `<template shadowrootmode>` first child.

use crate::document::Document;
use crate::error::DomError;
use crate::name::{HTML_NAMESPACE, MATHML_NAMESPACE, SVG_NAMESPACE};
use crate::node::{NodeKind, ShadowRootMode};
use rustic_base::NodeId;

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";
const XLINK_NAMESPACE: &str = "http://www.w3.org/1999/xlink";

/// HTML void elements: no children or end tag are serialized.
const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// Parents whose text children are serialized without escaping.
const RAW_TEXT: &[&str] = &[
    "style",
    "script",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

/// What to include.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SerializeOptions {
    /// Serialize shadow roots whose `serializable` flag is set.
    pub serializable_shadow_roots: bool,
    /// Whether `noscript` content is raw text (scripting enabled).
    pub scripting: bool,
}

enum Step {
    /// Serialize this node (start tag or leaf).
    Open(NodeId),
    /// Write the end tag of this element.
    Close(NodeId),
    /// Literal text.
    Literal(&'static str),
}

fn push_str(out: &mut Vec<u16>, text: &str) {
    out.extend(text.encode_utf16());
}

fn is_html(document: &Document, node: NodeId, names: &[&str]) -> bool {
    match document.node(node).map(|n| n.kind()) {
        Ok(NodeKind::Element(element)) => {
            element.name().namespace() == Some(HTML_NAMESPACE)
                && names.contains(&element.name().local())
        }
        _ => false,
    }
}

/// The serialized tag name of an element.
fn tag_name(out: &mut Vec<u16>, namespace: Option<&str>, prefix: Option<&str>, local: &str) {
    match namespace {
        Some(HTML_NAMESPACE | SVG_NAMESPACE | MATHML_NAMESPACE) => push_str(out, local),
        _ => {
            if let Some(prefix) = prefix {
                push_str(out, prefix);
                out.push(u16::from(b':'));
            }
            push_str(out, local);
        }
    }
}

fn escape(out: &mut Vec<u16>, units: &[u16], attribute: bool) {
    for &unit in units {
        match unit {
            0x26 => push_str(out, "&amp;"),
            0xA0 => push_str(out, "&nbsp;"),
            0x22 if attribute => push_str(out, "&quot;"),
            0x3C => push_str(out, "&lt;"),
            0x3E => push_str(out, "&gt;"),
            _ => out.push(unit),
        }
    }
}

fn check_size(out: &[u16], limit: usize) -> Result<(), DomError> {
    if out.len() > limit {
        Err(DomError::DataLimit)
    } else {
        Ok(())
    }
}

impl Document {
    /// Serialize the children of `node` as HTML (the HTML fragment
    /// serialization algorithm). Output longer than `limit` code units
    /// fails with [`DomError::DataLimit`] rather than being truncated.
    pub fn serialize_children(
        &self,
        node: NodeId,
        options: SerializeOptions,
        limit: usize,
    ) -> Result<Vec<u16>, DomError> {
        let current = self.node(node)?;
        let mut out = Vec::new();
        let mut stack: Vec<Step> = Vec::new();
        // A template serializes its contents.
        let container = match current.kind() {
            NodeKind::Element(element) => element.template_contents().unwrap_or(node),
            _ => node,
        };
        self.push_children(&mut stack, container)?;
        if let NodeKind::Element(element) = current.kind() {
            if options.serializable_shadow_roots {
                self.push_shadow(&mut stack, element)?;
            }
        }
        self.run(&mut out, stack, options, limit)?;
        Ok(out)
    }

    /// Serialize `node` itself and its descendants (as `outerHTML`).
    pub fn serialize_node(
        &self,
        node: NodeId,
        options: SerializeOptions,
        limit: usize,
    ) -> Result<Vec<u16>, DomError> {
        self.node(node)?;
        let mut out = Vec::new();
        self.run(&mut out, vec![Step::Open(node)], options, limit)?;
        Ok(out)
    }

    fn push_children(&self, stack: &mut Vec<Step>, parent: NodeId) -> Result<(), DomError> {
        let children: Vec<NodeId> = self.children(parent)?.collect();
        stack
            .try_reserve(children.len())
            .map_err(|_| DomError::AllocationFailed)?;
        for child in children.into_iter().rev() {
            stack.push(Step::Open(child));
        }
        Ok(())
    }

    /// Push a serializable shadow root as a declarative template, to be
    /// written before the host's children (pushed last, so popped first).
    fn push_shadow(
        &self,
        stack: &mut Vec<Step>,
        element: &crate::node::Element,
    ) -> Result<(), DomError> {
        let (Some(root), Some(options)) = (element.shadow_root(), element.shadow_root_options())
        else {
            return Ok(());
        };
        if !options.serializable {
            return Ok(());
        }
        stack.push(Step::Literal("</template>"));
        self.push_children(stack, root)?;
        stack.push(Step::Literal(">"));
        if options.delegates_focus {
            stack.push(Step::Literal(" shadowrootdelegatesfocus=\"\""));
        }
        if options.clonable {
            stack.push(Step::Literal(" shadowrootclonable=\"\""));
        }
        stack.push(Step::Literal(" shadowrootserializable=\"\""));
        stack.push(Step::Literal(match options.mode {
            ShadowRootMode::Open => "<template shadowrootmode=\"open\"",
            ShadowRootMode::Closed => "<template shadowrootmode=\"closed\"",
        }));
        Ok(())
    }

    fn run(
        &self,
        out: &mut Vec<u16>,
        mut stack: Vec<Step>,
        options: SerializeOptions,
        limit: usize,
    ) -> Result<(), DomError> {
        while let Some(step) = stack.pop() {
            check_size(out, limit)?;
            let node = match step {
                Step::Literal(text) => {
                    push_str(out, text);
                    continue;
                }
                Step::Close(node) => {
                    if let NodeKind::Element(element) = self.node(node)?.kind() {
                        push_str(out, "</");
                        let name = element.name();
                        tag_name(out, name.namespace(), name.prefix(), name.local());
                        out.push(u16::from(b'>'));
                    }
                    continue;
                }
                Step::Open(node) => node,
            };
            let current = self.node(node)?;
            match current.kind() {
                NodeKind::Element(element) => {
                    let name = element.name();
                    out.push(u16::from(b'<'));
                    tag_name(out, name.namespace(), name.prefix(), name.local());
                    for attribute in element.attributes() {
                        out.push(u16::from(b' '));
                        let attribute_name = attribute.name();
                        match attribute_name.namespace() {
                            None => push_str(out, attribute_name.local()),
                            Some(XML_NAMESPACE) => {
                                push_str(out, "xml:");
                                push_str(out, attribute_name.local());
                            }
                            Some(XMLNS_NAMESPACE) if attribute_name.local() == "xmlns" => {
                                push_str(out, "xmlns");
                            }
                            Some(XMLNS_NAMESPACE) => {
                                push_str(out, "xmlns:");
                                push_str(out, attribute_name.local());
                            }
                            Some(XLINK_NAMESPACE) => {
                                push_str(out, "xlink:");
                                push_str(out, attribute_name.local());
                            }
                            Some(_) => {
                                if let Some(prefix) = attribute_name.prefix() {
                                    push_str(out, prefix);
                                    out.push(u16::from(b':'));
                                }
                                push_str(out, attribute_name.local());
                            }
                        }
                        push_str(out, "=\"");
                        escape(out, attribute.value().as_units(), true);
                        out.push(u16::from(b'"'));
                    }
                    out.push(u16::from(b'>'));
                    let html = name.namespace() == Some(HTML_NAMESPACE);
                    if html && VOID.contains(&name.local()) {
                        continue;
                    }
                    stack.push(Step::Close(node));
                    let container = element.template_contents().unwrap_or(node);
                    self.push_children(&mut stack, container)?;
                    if options.serializable_shadow_roots {
                        self.push_shadow(&mut stack, element)?;
                    }
                }
                NodeKind::Text(text) | NodeKind::CdataSection(text) => {
                    let parent = current.parent();
                    let raw = parent.is_some_and(|parent| {
                        is_html(self, parent, RAW_TEXT)
                            || options.scripting && is_html(self, parent, &["noscript"])
                    });
                    if raw {
                        out.extend_from_slice(text.as_units());
                    } else {
                        escape(out, text.as_units(), false);
                    }
                }
                NodeKind::Comment(text) => {
                    push_str(out, "<!--");
                    out.extend_from_slice(text.as_units());
                    push_str(out, "-->");
                }
                NodeKind::ProcessingInstruction(instruction) => {
                    push_str(out, "<?");
                    out.extend_from_slice(instruction.target().as_units());
                    out.push(u16::from(b' '));
                    out.extend_from_slice(instruction.data().as_units());
                    out.push(u16::from(b'>'));
                }
                NodeKind::DocumentType(doctype) => {
                    push_str(out, "<!DOCTYPE ");
                    out.extend_from_slice(doctype.name.as_units());
                    out.push(u16::from(b'>'));
                }
                NodeKind::Document | NodeKind::DocumentFragment => {
                    self.push_children(&mut stack, node)?;
                }
            }
        }
        check_size(out, limit)
    }
}
