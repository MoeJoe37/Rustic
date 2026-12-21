//! Content attributes on the live Element, plus `Attr` and `NamedNodeMap`.

use std::cell::RefCell;
use std::rc::Rc;

use rustic_dom::{Attribute, DomString, Element, HTML_NAMESPACE, NodeId, NodeKind, QualifiedName};
use rustic_js::runtime::{
    Abrupt, Agent, JsResult, LiveIndexAccess, LiveNameAccess, NativeFn, ObjectId, OutOfMemory,
    PropertyDescriptor, PropertyKey, StringId, Value,
};

use crate::dom_exception;
use crate::webidl::{
    DomStringConversion, IntegerConversion, from_dom_string, to_dom_string, to_nullable_dom_string,
    to_unsigned_long,
};

use super::creation::{
    document_receiver, excluded_name_char, invalid_name, qualified, scalar_name, string,
};
use super::traversal::{read_doc, wrap_node};
use super::{
    elements, illegal_constructor, install_interface, prototype, read_node, require_receiver,
    required_arg, with_mut_tree,
};

const ATTR_INTERFACE: &str = "Attr";
const NAMED_NODE_MAP: &str = "NamedNodeMap";
const ATTRIBUTE_NODE: f64 = 2.0;

pub(super) fn install(agent: &mut Agent, prototype: ObjectId) -> JsResult<()> {
    install_attr_interface(agent)?;
    install_named_node_map(agent)?;
    for (name, operation, length) in [
        ("getAttribute", get_attribute as NativeFn, 1),
        ("hasAttribute", has_attribute, 1),
        ("setAttribute", set_attribute, 2),
        ("removeAttribute", remove_attribute, 1),
        ("getAttributeNS", get_attribute_ns, 2),
        ("hasAttributeNS", has_attribute_ns, 2),
        ("setAttributeNS", set_attribute_ns, 3),
        ("removeAttributeNS", remove_attribute_ns, 2),
        ("getAttributeNames", get_attribute_names, 0),
        ("hasAttributes", has_attributes, 0),
        ("toggleAttribute", toggle_attribute, 1),
        ("getAttributeNode", get_attribute_node, 1),
        ("getAttributeNodeNS", get_attribute_node_ns, 2),
        ("setAttributeNode", set_attribute_node, 1),
        ("setAttributeNodeNS", set_attribute_node_ns, 1),
        ("removeAttributeNode", remove_attribute_node, 1),
    ] {
        let key = agent.heap.key(name)?;
        agent.define_method(prototype, key, operation, name, length)?;
    }
    let reflected: [(&str, NativeFn, NativeFn); 3] = [
        (
            "id",
            |agent, receiver, _| reflect_get(agent, receiver, "id"),
            |agent, receiver, args| reflect_set(agent, receiver, args, "id"),
        ),
        (
            "className",
            |agent, receiver, _| reflect_get(agent, receiver, "class"),
            |agent, receiver, args| reflect_set(agent, receiver, args, "class"),
        ),
        (
            "slot",
            |agent, receiver, _| reflect_get(agent, receiver, "slot"),
            |agent, receiver, args| reflect_set(agent, receiver, args, "slot"),
        ),
    ];
    for (name, get, set) in reflected {
        elements::accessor(agent, prototype, name, get, Some(set))?;
    }
    elements::accessor(agent, prototype, "attributes", element_attributes, None)?;
    Ok(())
}

fn reflect_get(agent: &mut Agent, receiver: Value, local: &str) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    read_node(agent, receiver, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        match element.attributes().iter().find(|attribute| {
            attribute.name().namespace().is_none() && attribute.name().local() == local
        }) {
            Some(attribute) => from_dom_string(agent, attribute.value()),
            None => agent.string(""),
        }
    })
}

fn reflect_set(agent: &mut Agent, receiver: Value, args: &[Value], local: &str) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let value = to_dom_string(agent, value, DomStringConversion::Default)?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        let name = QualifiedName::from_parsed(None, None, local)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        document
            .set_attribute(id, name, value)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(Value::UNDEFINED)
    })
}

/// `Element.getAttributeNames()` ([DOM §4.9]): qualified names in order.
///
/// [DOM §4.9]: https://dom.spec.whatwg.org/#dom-element-getattributenames
fn get_attribute_names(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let names: Vec<String> = read_node(agent, receiver, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(element
            .attributes()
            .iter()
            .map(|attribute| match attribute.name().prefix() {
                Some(prefix) => format!("{prefix}:{}", attribute.name().local()),
                None => attribute.name().local().to_owned(),
            })
            .collect())
    })?;
    let mut values = Vec::with_capacity(names.len());
    for name in &names {
        values.push(agent.string(name)?);
    }
    agent.create_array_from_list(&values).map(Value::object)
}

fn element_receiver(agent: &mut Agent, receiver: Value) -> JsResult<NodeId> {
    require_receiver(
        agent,
        receiver,
        |kind| matches!(kind, NodeKind::Element(_)),
        "expected an Element receiver",
    )
}

fn normalize(document: &rustic_dom::Document, element: &Element, name: &mut str) {
    if document.is_html() && element.name().namespace() == Some(HTML_NAMESPACE) {
        name.make_ascii_lowercase();
    }
}

fn find_attribute<'a>(element: &'a Element, name: &str) -> Option<&'a Attribute> {
    element.attributes().iter().find(|attribute| {
        let qualified = attribute.name();
        match qualified.prefix() {
            Some(prefix) => {
                name.strip_prefix(prefix)
                    .and_then(|name| name.strip_prefix(':'))
                    == Some(qualified.local())
            }
            None => name == qualified.local(),
        }
    })
}

fn read_attribute(
    agent: &mut Agent,
    receiver: Value,
    args: &[Value],
    read: impl FnOnce(&mut Agent, Option<&Attribute>) -> JsResult<Value>,
) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let value = required_arg(agent, args, 0)?;
    let value = string(agent, value)?;
    let Some(mut name) = scalar_name(&value)? else {
        return read(agent, None);
    };
    read_node(agent, receiver, |agent, _, document, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        normalize(document, element, &mut name);
        read(agent, find_attribute(element, &name))
    })
}

fn get_attribute(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    read_attribute(agent, receiver, args, |agent, attribute| match attribute {
        Some(attribute) => from_dom_string(agent, attribute.value()),
        None => Ok(Value::NULL),
    })
}

fn has_attribute(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    read_attribute(agent, receiver, args, |_, attribute| {
        Ok(Value::boolean(attribute.is_some()))
    })
}

fn set_attribute(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let id = element_receiver(agent, receiver)?;
    let name = required_arg(agent, args, 0)?;
    let value = required_arg(agent, args, 1)?;
    let name = string(agent, name)?;
    let value = string(agent, value)?;
    let mut name = scalar_name(&name)?
        .filter(|name| !name.is_empty() && !name.chars().any(|c| c == '=' || excluded_name_char(c)))
        .ok_or_else(|| invalid_name(agent))?;

    let lower_name = name.to_ascii_lowercase();
    let watched = elements::watch_attribute(agent, id, false, &name)?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        let node = document
            .node(id)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        normalize(document, element, &mut name);
        let name = match find_attribute(element, &name) {
            Some(existing) => existing.name().clone(),
            None => QualifiedName::from_parsed(None, None, &name)
                .map_err(|error| dom_exception::from_dom_error(agent, error))?,
        };
        document
            .set_attribute(id, name, value)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(())
    })?;
    elements::attribute_changed(agent, receiver, watched)?;
    if matches!(lower_name.as_str(), "src" | "href" | "rel") {
        super::browser_compat::maybe_activate_nodes(agent, &[id])?;
    }
    Ok(Value::UNDEFINED)
}

fn remove_attribute(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let id = element_receiver(agent, receiver)?;
    let name = required_arg(agent, args, 0)?;
    let name = string(agent, name)?;
    let Some(mut name) = scalar_name(&name)? else {
        return Ok(Value::UNDEFINED);
    };
    let watched = elements::watch_attribute(agent, id, false, &name)?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        let node = document
            .node(id)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        normalize(document, element, &mut name);
        if let Some(attribute) = find_attribute(element, &name) {
            let qualified = attribute.name().clone();
            document
                .remove_attribute(id, qualified.namespace(), qualified.local())
                .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        }
        Ok(())
    })?;
    elements::attribute_changed(agent, receiver, watched)?;
    Ok(Value::UNDEFINED)
}

fn expanded_arguments(
    agent: &mut Agent,
    args: &[Value],
) -> JsResult<(Option<DomString>, DomString)> {
    let namespace = required_arg(agent, args, 0)?;
    let local = required_arg(agent, args, 1)?;
    let namespace =
        to_nullable_dom_string(agent, namespace)?.filter(|ns| !ns.as_units().is_empty());
    let local = string(agent, local)?;
    Ok((namespace, local))
}

fn find_expanded<'a>(
    element: &'a Element,
    namespace: Option<&DomString>,
    local: &DomString,
) -> Option<&'a Attribute> {
    element.attributes().iter().find(|attribute| {
        let name = attribute.name();
        let ns_equal = match (name.namespace(), namespace) {
            (None, None) => true,
            (Some(stored), Some(input)) => {
                stored.encode_utf16().eq(input.as_units().iter().copied())
            }
            _ => false,
        };
        ns_equal
            && name
                .local()
                .encode_utf16()
                .eq(local.as_units().iter().copied())
    })
}

fn read_attribute_ns(
    agent: &mut Agent,
    receiver: Value,
    args: &[Value],
    read: impl FnOnce(&mut Agent, Option<&Attribute>) -> JsResult<Value>,
) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let (namespace, local) = expanded_arguments(agent, args)?;
    read_node(agent, receiver, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        read(agent, find_expanded(element, namespace.as_ref(), &local))
    })
}

fn get_attribute_ns(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    read_attribute_ns(agent, receiver, args, |agent, attribute| match attribute {
        Some(attribute) => from_dom_string(agent, attribute.value()),
        None => Ok(Value::NULL),
    })
}

fn has_attribute_ns(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    read_attribute_ns(agent, receiver, args, |_, attribute| {
        Ok(Value::boolean(attribute.is_some()))
    })
}

fn set_attribute_ns(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let id = element_receiver(agent, receiver)?;
    let value = required_arg(agent, args, 2)?;
    let (namespace, name) = expanded_arguments(agent, args)?;
    let value = string(agent, value)?;
    let name = qualified(agent, namespace.as_ref(), &name, true)?;
    let watched = elements::watch_attribute(agent, id, name.namespace().is_some(), name.local())?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        let node = document
            .node(id)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        let existing = element
            .attributes()
            .iter()
            .find(|attribute| {
                attribute.name().namespace() == name.namespace()
                    && attribute.name().local() == name.local()
            })
            .map(|attribute| attribute.name().clone());
        let name = existing.unwrap_or(name);
        document
            .set_attribute(id, name, value)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(())
    })?;
    elements::attribute_changed(agent, receiver, watched)?;
    Ok(Value::UNDEFINED)
}

fn remove_attribute_ns(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let id = element_receiver(agent, receiver)?;
    let (namespace, local) = expanded_arguments(agent, args)?;
    let watched = elements::watch_attribute(
        agent,
        id,
        namespace.is_some(),
        &String::from_utf16_lossy(local.as_units()),
    )?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        let node = document
            .node(id)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        if let Some(attribute) = find_expanded(element, namespace.as_ref(), &local) {
            let name = attribute.name().clone();
            document
                .remove_attribute(id, name.namespace(), name.local())
                .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        }
        Ok(())
    })?;
    elements::attribute_changed(agent, receiver, watched)?;
    Ok(Value::UNDEFINED)
}

// ============================================================================
// Attr, NamedNodeMap, Element.attributes, hasAttributes, toggleAttribute
// ============================================================================

#[derive(Debug)]
struct AttrState {
    owner: RefCell<Option<NodeId>>,
    namespace: Option<String>,
    prefix: Option<String>,
    local_name: String,
    value: RefCell<DomString>,
}

impl AttrState {
    fn qualified_name(&self) -> String {
        match &self.prefix {
            Some(prefix) => format!("{prefix}:{}", self.local_name),
            None => self.local_name.clone(),
        }
    }

    fn byte_size(&self) -> usize {
        self.namespace.as_ref().map_or(0, String::len)
            + self.prefix.as_ref().map_or(0, String::len)
            + self.local_name.len()
            + self.value.borrow().as_units().len() * 2
    }
}

fn qualified_name_string(name: &QualifiedName) -> String {
    match name.prefix() {
        Some(prefix) => format!("{prefix}:{}", name.local()),
        None => name.local().to_owned(),
    }
}

fn make_attr(agent: &mut Agent, state: AttrState) -> JsResult<Value> {
    let proto = prototype(agent, ATTR_INTERFACE)?;
    let bytes = state.byte_size();
    let obj = agent.new_host_state(ATTR_INTERFACE, proto, state, bytes)?;
    Ok(Value::object(obj))
}

fn make_attr_from_dom(
    agent: &mut Agent,
    owner: Option<NodeId>,
    attribute: &Attribute,
) -> JsResult<Value> {
    let name = attribute.name();
    make_attr(
        agent,
        AttrState {
            owner: RefCell::new(owner),
            namespace: name.namespace().map(str::to_owned),
            prefix: name.prefix().map(str::to_owned),
            local_name: name.local().to_owned(),
            value: RefCell::new(attribute.value().clone()),
        },
    )
}

fn attr_state(agent: &mut Agent, receiver: Value) -> JsResult<Rc<AttrState>> {
    let Some(obj) = receiver.as_object() else {
        return agent.type_error("expected an Attr receiver");
    };
    agent
        .host_state::<AttrState>(obj, ATTR_INTERFACE)
        .ok_or_else(|| {
            agent.throw(
                rustic_js::runtime::ErrorKind::TypeError,
                "expected an Attr receiver",
            )
        })
}

fn attr_owner_live(agent: &mut Agent, state: &AttrState) -> JsResult<Option<NodeId>> {
    let Some(owner_id) = *state.owner.borrow() else {
        return Ok(None);
    };
    let live = read_doc(agent, owner_id, |doc| {
        let Ok(node) = doc.node(owner_id) else {
            return false;
        };
        let NodeKind::Element(element) = node.kind() else {
            return false;
        };
        element.attributes().iter().any(|attr| {
            attr.name().namespace() == state.namespace.as_deref()
                && attr.name().local() == state.local_name.as_str()
        })
    })?;
    Ok(live.then_some(owner_id))
}

fn install_attr_interface(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        ATTR_INTERFACE,
        Some("Node"),
        illegal_constructor,
        0,
        &[
            ("name", "get name", attr_name),
            ("nodeName", "get nodeName", attr_name),
            ("nodeType", "get nodeType", attr_node_type),
            ("localName", "get localName", attr_local_name),
            ("namespaceURI", "get namespaceURI", attr_namespace_uri),
            ("prefix", "get prefix", attr_prefix),
            ("ownerElement", "get ownerElement", attr_owner_element),
            ("specified", "get specified", attr_specified),
        ],
        |agent, proto| {
            for prop in ["value", "nodeValue", "textContent"] {
                elements::accessor(agent, proto, prop, attr_get_value, Some(attr_set_value))?;
            }
            Ok(())
        },
    )
}

fn attr_name(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = attr_state(agent, receiver)?;
    agent.string(&state.qualified_name())
}

fn attr_node_type(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let _ = attr_state(agent, receiver)?;
    Ok(Value::number(ATTRIBUTE_NODE))
}

fn attr_local_name(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = attr_state(agent, receiver)?;
    agent.string(&state.local_name)
}

fn attr_namespace_uri(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = attr_state(agent, receiver)?;
    match &state.namespace {
        Some(ns) => agent.string(ns),
        None => Ok(Value::NULL),
    }
}

fn attr_prefix(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = attr_state(agent, receiver)?;
    match &state.prefix {
        Some(prefix) => agent.string(prefix),
        None => Ok(Value::NULL),
    }
}

fn attr_specified(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let _ = attr_state(agent, receiver)?;
    Ok(Value::boolean(true))
}

fn attr_owner_element(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = attr_state(agent, receiver)?;
    match attr_owner_live(agent, &state)? {
        Some(id) => wrap_node(agent, id),
        None => Ok(Value::NULL),
    }
}

fn attr_get_value(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let state = attr_state(agent, receiver)?;
    if let Some(owner_id) = attr_owner_live(agent, &state)? {
        let live_val = read_doc(agent, owner_id, |doc| {
            let NodeKind::Element(element) = doc.node(owner_id).ok()?.kind() else {
                return None;
            };
            element
                .attributes()
                .iter()
                .find(|attr| {
                    attr.name().namespace() == state.namespace.as_deref()
                        && attr.name().local() == state.local_name.as_str()
                })
                .map(|attr| attr.value().clone())
        })?;
        if let Some(val) = live_val {
            return from_dom_string(agent, &val);
        }
    }
    let cached = state.value.borrow().clone();
    from_dom_string(agent, &cached)
}

fn attr_set_value(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let state = attr_state(agent, receiver)?;
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    let value = to_dom_string(agent, raw, DomStringConversion::Default)?;
    *state.value.borrow_mut() = value.clone();
    if let Some(owner_id) = attr_owner_live(agent, &state)? {
        let owner_wrapper = wrap_node(agent, owner_id)?;
        let watched = elements::watch_attribute(
            agent,
            owner_id,
            state.namespace.is_some(),
            &state.local_name,
        )?;
        with_mut_tree(agent, owner_wrapper, |agent, document, _, id| {
            let qname = QualifiedName::from_parsed(
                state.namespace.as_deref(),
                state.prefix.as_deref(),
                &state.local_name,
            )
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
            document
                .set_attribute(id, qname, value)
                .map_err(|error| dom_exception::from_dom_error(agent, error))?;
            Ok(())
        })?;
        elements::attribute_changed(agent, owner_wrapper, watched)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn create_attribute(
    agent: &mut Agent,
    receiver: Value,
    args: &[Value],
) -> JsResult<Value> {
    let doc_id = document_receiver(agent, receiver)?;
    let arg = required_arg(agent, args, 0)?;
    let raw = string(agent, arg)?;
    let mut name = scalar_name(&raw)?
        .filter(|name| !name.is_empty() && !name.chars().any(|c| c == '=' || excluded_name_char(c)))
        .ok_or_else(|| invalid_name(agent))?;
    let is_html = read_doc(agent, doc_id, |doc| doc.is_html())?;
    if is_html {
        name.make_ascii_lowercase();
    }
    let (prefix, local_name) = match name.split_once(':') {
        Some((p, l)) => (Some(p.to_owned()), l.to_owned()),
        None => (None, name),
    };
    make_attr(
        agent,
        AttrState {
            owner: RefCell::new(None),
            namespace: None,
            prefix,
            local_name,
            value: RefCell::new(DomString::from_units(Vec::new())),
        },
    )
}

// ---- NamedNodeMap ----

static ATTRS_NAMED: LiveNameAccess = LiveNameAccess {
    contains: attrs_named_contains,
    item: attrs_named_item,
    keys: attrs_named_keys,
};

static ATTRS_ACCESS: LiveIndexAccess = LiveIndexAccess {
    length: attrs_len,
    item: attrs_item,
    named: Some(&ATTRS_NAMED),
};

fn attrs_len(agent: &mut Agent, source: Value) -> JsResult<u32> {
    let len = read_node(agent, source, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(element.attributes().len())
    })?;
    u32::try_from(len).map_err(|_| OutOfMemory.into())
}

fn attrs_item(agent: &mut Agent, source: Value, index: u32) -> JsResult<Option<Value>> {
    let found = read_node(agent, source, |agent, _, _, id, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(element
            .attributes()
            .get(index as usize)
            .map(|attr| (id, attr.clone())))
    })?;
    let Some((id, attr)) = found else {
        return Ok(None);
    };
    make_attr_from_dom(agent, Some(id), &attr).map(Some)
}

fn attrs_named_contains(agent: &mut Agent, source: Value, name: StringId) -> JsResult<bool> {
    let target = agent.heap.string(name).to_text();
    if target.is_empty() {
        return Ok(false);
    }
    read_node(agent, source, |agent, _, document, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        let mut normalized = target;
        normalize(document, element, &mut normalized);
        Ok(find_attribute(element, &normalized).is_some())
    })
}

fn attrs_named_item(agent: &mut Agent, source: Value, name: StringId) -> JsResult<Option<Value>> {
    let target = agent.heap.string(name).to_text();
    if target.is_empty() {
        return Ok(None);
    }
    let found = read_node(agent, source, |agent, _, document, id, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        let mut normalized = target;
        normalize(document, element, &mut normalized);
        Ok(find_attribute(element, &normalized).map(|attr| (id, attr.clone())))
    })?;
    let Some((id, attr)) = found else {
        return Ok(None);
    };
    make_attr_from_dom(agent, Some(id), &attr).map(Some)
}

fn attrs_named_keys(agent: &mut Agent, source: Value) -> JsResult<Vec<StringId>> {
    let names = read_node(agent, source, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(element
            .attributes()
            .iter()
            .map(|attr| qualified_name_string(attr.name()))
            .collect::<Vec<_>>())
    })?;
    let mut out = Vec::with_capacity(names.len());
    for name in &names {
        out.push(agent.heap.intern_str(name)?);
    }
    Ok(out)
}

fn install_named_node_map(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        NAMED_NODE_MAP,
        None,
        illegal_constructor,
        0,
        &[("length", "get length", map_length)],
        |agent, proto| {
            for (name, func, len) in [
                ("item", map_item as NativeFn, 1),
                ("getNamedItem", map_get_named_item, 1),
                ("getNamedItemNS", map_get_named_item_ns, 2),
                ("setNamedItem", map_set_named_item, 1),
                ("setNamedItemNS", map_set_named_item_ns, 1),
                ("removeNamedItem", map_remove_named_item, 1),
                ("removeNamedItemNS", map_remove_named_item_ns, 2),
            ] {
                let key = agent.heap.key(name)?;
                agent.define_method(proto, key, func, name, len)?;
            }
            agent.define_property_or_throw(
                proto,
                PropertyKey::Symbol(agent.symbols.iterator),
                PropertyDescriptor::data_with(
                    Value::object(agent.intrinsics.array_values),
                    true,
                    false,
                    true,
                ),
            )
        },
    )
}

fn map_source(agent: &mut Agent, this: Value) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a NamedNodeMap receiver");
    };
    agent
        .indexed_host_source(obj, NAMED_NODE_MAP)
        .ok_or_else(|| {
            agent.throw(
                rustic_js::runtime::ErrorKind::TypeError,
                "expected a NamedNodeMap receiver",
            )
        })
}

fn element_attributes(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let proto = prototype(agent, NAMED_NODE_MAP)?;
    let map = agent.new_indexed_view(NAMED_NODE_MAP, proto, receiver, &ATTRS_ACCESS)?;
    Ok(Value::object(map))
}

fn map_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    Ok(Value::number(f64::from(attrs_len(agent, source)?)))
}

fn map_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    let index = required_arg(agent, args, 0)?;
    let index = to_unsigned_long(agent, index, IntegerConversion::Wrap)?;
    Ok(attrs_item(agent, source, index)?.unwrap_or(Value::NULL))
}

fn map_get_named_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    get_attribute_node(agent, source, args)
}

fn map_get_named_item_ns(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    get_attribute_node_ns(agent, source, args)
}

fn map_set_named_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    set_attribute_node(agent, source, args)
}

fn map_set_named_item_ns(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    set_attribute_node_ns(agent, source, args)
}

fn map_remove_named_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    let name_arg = required_arg(agent, args, 0)?;
    let raw = string(agent, name_arg)?;
    let Some(mut name) = scalar_name(&raw)? else {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "NotFoundError",
            "attribute not found",
        )?));
    };
    let owner_id = element_receiver(agent, source)?;
    let removed = read_node(agent, source, |agent, _, document, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        normalize(document, element, &mut name);
        Ok(find_attribute(element, &name).cloned())
    })?;
    let Some(existing) = removed else {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "NotFoundError",
            "attribute not found",
        )?));
    };
    let qname = existing.name().clone();
    let watched =
        elements::watch_attribute(agent, owner_id, qname.namespace().is_some(), qname.local())?;
    with_mut_tree(agent, source, |agent, document, _, id| {
        document
            .remove_attribute(id, qname.namespace(), qname.local())
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(())
    })?;
    elements::attribute_changed(agent, source, watched)?;
    make_attr_from_dom(agent, None, &existing)
}

fn map_remove_named_item_ns(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let source = map_source(agent, this)?;
    let (namespace, local) = expanded_arguments(agent, args)?;
    let owner_id = element_receiver(agent, source)?;
    let removed = read_node(agent, source, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(find_expanded(element, namespace.as_ref(), &local).cloned())
    })?;
    let Some(existing) = removed else {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "NotFoundError",
            "attribute not found",
        )?));
    };
    let qname = existing.name().clone();
    let watched =
        elements::watch_attribute(agent, owner_id, qname.namespace().is_some(), qname.local())?;
    with_mut_tree(agent, source, |agent, document, _, id| {
        document
            .remove_attribute(id, qname.namespace(), qname.local())
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(())
    })?;
    elements::attribute_changed(agent, source, watched)?;
    make_attr_from_dom(agent, None, &existing)
}

// ---- Element attribute helpers ----

fn has_attributes(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let has = read_node(agent, receiver, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(!element.attributes().is_empty())
    })?;
    Ok(Value::boolean(has))
}

fn toggle_attribute(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let id = element_receiver(agent, receiver)?;
    let name_arg = required_arg(agent, args, 0)?;
    let raw = string(agent, name_arg)?;
    let mut name = scalar_name(&raw)?
        .filter(|name| !name.is_empty() && !name.chars().any(|c| c == '=' || excluded_name_char(c)))
        .ok_or_else(|| invalid_name(agent))?;
    let force = args
        .get(1)
        .copied()
        .filter(|&v| v != Value::UNDEFINED)
        .map(|v| agent.to_boolean(v));
    let exists = read_node(agent, receiver, |agent, _, document, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        normalize(document, element, &mut name);
        Ok(find_attribute(element, &name).is_some())
    })?;
    if !exists {
        if force == Some(false) {
            return Ok(Value::boolean(false));
        }
        let empty = agent.string("")?;
        set_attribute(agent, receiver, &[name_arg, empty])?;
        return Ok(Value::boolean(true));
    }
    if force == Some(true) {
        return Ok(Value::boolean(true));
    }
    let watched = elements::watch_attribute(agent, id, false, &name)?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        let node = document
            .node(id)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        if let Some(existing) = find_attribute(element, &name) {
            let qname = existing.name().clone();
            document
                .remove_attribute(id, qname.namespace(), qname.local())
                .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        }
        Ok(())
    })?;
    elements::attribute_changed(agent, receiver, watched)?;
    Ok(Value::boolean(false))
}

fn get_attribute_node(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let arg = required_arg(agent, args, 0)?;
    let raw = string(agent, arg)?;
    let Some(mut name) = scalar_name(&raw)? else {
        return Ok(Value::NULL);
    };
    let found = read_node(agent, receiver, |agent, _, document, id, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        normalize(document, element, &mut name);
        Ok(find_attribute(element, &name).map(|attr| (id, attr.clone())))
    })?;
    match found {
        Some((id, attr)) => make_attr_from_dom(agent, Some(id), &attr),
        None => Ok(Value::NULL),
    }
}

fn get_attribute_node_ns(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    element_receiver(agent, receiver)?;
    let (namespace, local) = expanded_arguments(agent, args)?;
    let found = read_node(agent, receiver, |agent, _, _, id, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(find_expanded(element, namespace.as_ref(), &local).map(|attr| (id, attr.clone())))
    })?;
    match found {
        Some((id, attr)) => make_attr_from_dom(agent, Some(id), &attr),
        None => Ok(Value::NULL),
    }
}

fn set_attribute_node(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let owner_id = element_receiver(agent, receiver)?;
    let attr_val = required_arg(agent, args, 0)?;
    let state = attr_state(agent, attr_val)?;
    if let Some(existing_owner) = attr_owner_live(agent, &state)? {
        if existing_owner != owner_id {
            return Err(Abrupt::Throw(dom_exception::new(
                agent,
                "InUseAttributeError",
                "attribute is already owned by another element",
            )?));
        }
        return Ok(attr_val);
    }
    let old = read_node(agent, receiver, |agent, _, _, _, node| {
        let NodeKind::Element(element) = node.kind() else {
            return agent.type_error("expected an Element receiver");
        };
        Ok(element
            .attributes()
            .iter()
            .find(|a| {
                a.name().namespace() == state.namespace.as_deref()
                    && a.name().local() == state.local_name.as_str()
            })
            .cloned())
    })?;
    let val = state.value.borrow().clone();
    let watched = elements::watch_attribute(
        agent,
        owner_id,
        state.namespace.is_some(),
        &state.local_name,
    )?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        let qname = QualifiedName::from_parsed(
            state.namespace.as_deref(),
            state.prefix.as_deref(),
            &state.local_name,
        )
        .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        document
            .set_attribute(id, qname, val)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(())
    })?;
    *state.owner.borrow_mut() = Some(owner_id);
    elements::attribute_changed(agent, receiver, watched)?;
    match old {
        Some(prev) => make_attr_from_dom(agent, None, &prev),
        None => Ok(Value::NULL),
    }
}

fn set_attribute_node_ns(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    set_attribute_node(agent, receiver, args)
}

fn remove_attribute_node(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let owner_id = element_receiver(agent, receiver)?;
    let attr_val = required_arg(agent, args, 0)?;
    let state = attr_state(agent, attr_val)?;
    if attr_owner_live(agent, &state)? != Some(owner_id) {
        return Err(Abrupt::Throw(dom_exception::new(
            agent,
            "NotFoundError",
            "attribute is not owned by this element",
        )?));
    }
    let watched = elements::watch_attribute(
        agent,
        owner_id,
        state.namespace.is_some(),
        &state.local_name,
    )?;
    with_mut_tree(agent, receiver, |agent, document, _, id| {
        document
            .remove_attribute(id, state.namespace.as_deref(), &state.local_name)
            .map_err(|error| dom_exception::from_dom_error(agent, error))?;
        Ok(())
    })?;
    *state.owner.borrow_mut() = None;
    elements::attribute_changed(agent, receiver, watched)?;
    Ok(attr_val)
}
