//! Content attributes on the live Element.

use rustic_dom::{Attribute, DomString, Element, HTML_NAMESPACE, NodeId, NodeKind, QualifiedName};
use rustic_js::runtime::{Agent, JsResult, NativeFn, ObjectId, Value};

use crate::dom_exception;
use crate::webidl::{DomStringConversion, from_dom_string, to_dom_string, to_nullable_dom_string};

use super::creation::{excluded_name_char, invalid_name, qualified, scalar_name, string};
use super::{elements, read_node, require_receiver, required_arg, with_mut_tree};

pub(super) fn install(agent: &mut Agent, prototype: ObjectId) -> JsResult<()> {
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
