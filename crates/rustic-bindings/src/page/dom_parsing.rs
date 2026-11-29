//! DOM Parsing and Serialization (WHATWG HTML §8.5 "DOM parsing and
//! serialization APIs", reviewed 2026-11-29): `innerHTML`, `outerHTML`,
//! `insertAdjacentHTML()`, `getHTML()`, `setHTMLUnsafe()`,
//! `Document.parseHTMLUnsafe()`, `DOMParser` and
//! `Range.createContextualFragment()`.
//!
//! Markup is parsed by Rustic's fragment and document parsers
//! (`rustic-html`) into a scratch document, imported into the target
//! document as a fragment, and inserted through the ordinary node methods
//! (`replaceChildren`, `replaceWith`, `before`/`prepend`/`append`/`after`),
//! so mutation observers, custom element reactions, ranges and the
//! selection see an ordinary DOM change. Scripts parsed this way never
//! run. Serialization uses [`rustic_dom::Document::serialize_children`].
//!
//! XML documents serialize and parse as HTML (TD-233), and `DOMParser`
//! has no XML parser: XML MIME types return a document holding a
//! `parsererror` element. Declarative shadow roots are not attached by
//! `setHTMLUnsafe` and `parseHTMLUnsafe` (TD-233).

use rustic_base::CancellationToken;
use rustic_dom::{
    Document, DocumentFormat, HTML_NAMESPACE, MATHML_NAMESPACE, NodeId, NodeKind, SVG_NAMESPACE,
    SerializeOptions,
};
use rustic_html::{
    FragmentContext, HtmlDocumentParser, HtmlFragmentParser, ParserLimits, Scripting,
};
use rustic_js::runtime::{Agent, JsResult, NativeFn, ObjectId, PropertyDescriptor, Value};

use super::editing::call_method;
use super::events::{define_method, with_root};
use super::traversal::{node_of, read_doc, wrap_node};
use super::{creation, install_interface, prototype, with_page};

/// Longest serialization returned to script, in code units.
pub(super) const MAX_SERIALIZED: usize = 64 * 1024 * 1024;

fn exception(agent: &mut Agent, name: &str, message: &str) -> rustic_js::runtime::Abrupt {
    creation::exception(agent, name, message)
}

pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    let element = prototype(agent, "Element")?;
    accessor(
        agent,
        element,
        "innerHTML",
        inner_html,
        Some(set_inner_html),
    )?;
    accessor(
        agent,
        element,
        "outerHTML",
        outer_html,
        Some(set_outer_html),
    )?;
    for (name, method, length) in [
        ("insertAdjacentHTML", insert_adjacent_html as NativeFn, 2),
        ("getHTML", get_html, 0),
        ("setHTMLUnsafe", set_html_unsafe, 1),
    ] {
        define_method(agent, element, name, method, length)?;
    }
    if let Ok(shadow) = prototype(agent, "ShadowRoot") {
        accessor(agent, shadow, "innerHTML", inner_html, Some(set_inner_html))?;
        define_method(agent, shadow, "getHTML", get_html, 0)?;
        define_method(agent, shadow, "setHTMLUnsafe", set_html_unsafe, 1)?;
    }
    if let Ok(template) = prototype(agent, "HTMLTemplateElement") {
        accessor(agent, template, "content", template_content, None)?;
    }
    let range = prototype(agent, "Range")?;
    define_method(
        agent,
        range,
        "createContextualFragment",
        create_contextual_fragment,
        1,
    )?;
    install_interface(
        agent,
        "DOMParser",
        None,
        construct_parser,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "parseFromString", parse_from_string, 2),
    )?;
    // `Document.parseHTMLUnsafe(html)`, a static method.
    let document = prototype(agent, "Document")?;
    let key = rustic_js::runtime::PropertyKey::String(agent.names.constructor);
    if let Some(constructor) = agent.get(document, key)?.as_object() {
        define_method(agent, constructor, "parseHTMLUnsafe", parse_html_unsafe, 1)?;
    }
    Ok(())
}

fn accessor(
    agent: &mut Agent,
    object: ObjectId,
    name: &str,
    get: NativeFn,
    set: Option<NativeFn>,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(get, &format!("get {name}"), 0)?);
    let set = match set {
        Some(set) => Value::object(agent.new_native_function(set, &format!("set {name}"), 1)?),
        None => Value::UNDEFINED,
    };
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        object,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

fn serialized(
    agent: &mut Agent,
    result: Result<Vec<u16>, rustic_dom::DomError>,
) -> JsResult<Value> {
    match result {
        Ok(units) => crate::webidl::from_dom_units(agent, &units),
        Err(rustic_dom::DomError::DataLimit) => Err(exception(
            agent,
            "NotSupportedError",
            "the serialization is too long",
        )),
        Err(error) => Err(super::dom_exception::from_dom_error(agent, error)),
    }
}

/// `HTMLTemplateElement.content`: the template contents fragment.
fn template_content(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let contents = read_doc(agent, node, |d| match d.node(node).map(|n| n.kind()) {
        Ok(NodeKind::Element(element)) => element.template_contents(),
        _ => None,
    })?;
    match contents {
        Some(contents) => wrap_node(agent, contents),
        None => agent.type_error("expected an HTMLTemplateElement receiver"),
    }
}

fn inner_html(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let result = read_doc(agent, node, |d| {
        d.serialize_children(node, SerializeOptions::default(), MAX_SERIALIZED)
    })?;
    serialized(agent, result)
}

fn outer_html(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let result = read_doc(agent, node, |d| {
        d.serialize_node(node, SerializeOptions::default(), MAX_SERIALIZED)
    })?;
    serialized(agent, result)
}

/// `getHTML({ serializableShadowRoots, shadowRoots })`: shadow roots are
/// included when serializable and asked for (the `shadowRoots` list is
/// not supported, TD-233).
fn get_html(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let mut options = SerializeOptions::default();
    if let Some(object) = args.first().and_then(|v| v.as_object()) {
        let key = agent.heap.key("serializableShadowRoots")?;
        let value = agent.get(object, key)?;
        options.serializable_shadow_roots = agent.to_boolean(value);
    }
    let result = read_doc(agent, node, |d| {
        d.serialize_children(node, options, MAX_SERIALIZED)
    })?;
    serialized(agent, result)
}

/// The fragment parsing context for children of `node` (an element, a
/// shadow root's host, or `body` for others).
fn context_of(document: &Document, node: NodeId) -> FragmentContext {
    let element = match document.node(node).map(|n| n.kind()) {
        Ok(NodeKind::Element(_)) => Some(node),
        Ok(NodeKind::DocumentFragment) => document.node(node).ok().and_then(|n| n.shadow_host()),
        _ => None,
    };
    let Some(Ok(NodeKind::Element(element))) = element.map(|e| document.node(e).map(|n| n.kind()))
    else {
        return FragmentContext::html("body");
    };
    let name = element.name();
    let mut context = match name.namespace() {
        Some(SVG_NAMESPACE) => FragmentContext::svg(name.local()),
        Some(MATHML_NAMESPACE) => FragmentContext::mathml(name.local()),
        Some(HTML_NAMESPACE) => FragmentContext::html(name.local()),
        _ => FragmentContext::html("body"),
    };
    for attribute in element.attributes() {
        if attribute.name().namespace().is_none() && attribute.name().local() == "encoding" {
            let value = String::from_utf16_lossy(attribute.value().as_units());
            context = context.with_attribute("encoding", &value);
        }
    }
    context
}

/// Parse `markup` for `context` and import the result into `node`'s
/// document as a new fragment; the fragment's wrapper.
fn parse_fragment(agent: &mut Agent, context_node: NodeId, markup: &[u16]) -> JsResult<Value> {
    let (context, limits) = read_doc(agent, context_node, |d| {
        (context_of(d, context_node), d.limits())
    })?;
    let text = String::from_utf16_lossy(markup);
    let limits = ParserLimits {
        document: limits,
        ..ParserLimits::default()
    };
    let parsed = HtmlFragmentParser::new_with_scripting(
        &context,
        limits,
        CancellationToken::default(),
        Scripting::Enabled,
    )
    .and_then(|mut parser| {
        parser.feed(text.as_bytes())?;
        parser.finish()
    });
    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(exception(
                agent,
                "NotSupportedError",
                &format!("the markup could not be parsed: {error:?}"),
            ));
        }
    };
    let fragment = with_page(agent, |agent, page| {
        page.write(agent, context_node.document(), |agent, document| {
            import_children(document, parsed.document(), parsed.root())
                .map_err(|error| super::dom_exception::from_dom_error(agent, error))
        })
    })?;
    wrap_node(agent, fragment)
}

fn import_children(
    document: &mut Document,
    source: &Document,
    root: NodeId,
) -> Result<NodeId, rustic_dom::DomError> {
    let fragment = document.create_document_fragment()?;
    let children: Vec<NodeId> = source.children(root)?.collect();
    for child in children {
        let copy = document.import_node(source, child, true)?;
        document.append_child(fragment, copy)?;
    }
    Ok(fragment)
}

fn markup_arg(agent: &mut Agent, args: &[Value], at: usize) -> JsResult<Vec<u16>> {
    let value = args.get(at).copied().unwrap_or(Value::UNDEFINED);
    Ok(crate::webidl::to_dom_string(
        agent,
        value,
        crate::webidl::DomStringConversion::LegacyNullToEmptyString,
    )?
    .as_units()
    .to_vec())
}

fn set_inner_html(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let markup = markup_arg(agent, args, 0)?;
    replace_children(agent, this, node, &markup)?;
    Ok(Value::UNDEFINED)
}

/// Replace the children of `node` (a template's contents for a template)
/// with `markup` parsed in its context.
fn replace_children(agent: &mut Agent, this: Value, node: NodeId, markup: &[u16]) -> JsResult<()> {
    let fragment = parse_fragment(agent, node, markup)?;
    with_root(agent, fragment, |agent| {
        let contents = read_doc(agent, node, |d| match d.node(node).map(|n| n.kind()) {
            Ok(NodeKind::Element(element)) => element.template_contents(),
            _ => None,
        })?;
        let target = match contents {
            Some(contents) => wrap_node(agent, contents)?,
            None => this,
        };
        call_method(agent, target, "replaceChildren", &[fragment]).map(drop)
    })
}

fn set_html_unsafe(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let value = super::required_arg(agent, args, 0)?;
    let markup =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    replace_children(agent, this, node, markup.as_units())?;
    Ok(Value::UNDEFINED)
}

fn set_outer_html(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let markup = markup_arg(agent, args, 0)?;
    let parent = read_doc(agent, node, |d| {
        let parent = d.node(node).ok()?.parent()?;
        Some((
            parent,
            matches!(d.node(parent).map(|n| n.kind()), Ok(NodeKind::Document)),
        ))
    })?;
    let Some((parent, is_document)) = parent else {
        return Ok(Value::UNDEFINED);
    };
    if is_document {
        return Err(exception(
            agent,
            "NoModificationAllowedError",
            "the document element cannot be replaced through outerHTML",
        ));
    }
    let fragment = parse_fragment(agent, parent, &markup)?;
    with_root(agent, fragment, |agent| {
        call_method(agent, this, "replaceWith", &[fragment]).map(drop)
    })?;
    Ok(Value::UNDEFINED)
}

fn insert_adjacent_html(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let node = node_of(agent, this)?;
    let position = super::required_arg(agent, args, 0)?;
    let position =
        crate::webidl::to_dom_string(agent, position, crate::webidl::DomStringConversion::Default)?;
    let position = String::from_utf16_lossy(position.as_units()).to_ascii_lowercase();
    let value = super::required_arg(agent, args, 1)?;
    let markup =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    let (method, outside) = match position.as_str() {
        "beforebegin" => ("before", true),
        "afterbegin" => ("prepend", false),
        "beforeend" => ("append", false),
        "afterend" => ("after", true),
        _ => {
            return Err(exception(
                agent,
                "SyntaxError",
                "the position must be beforebegin, afterbegin, beforeend or afterend",
            ));
        }
    };
    let context = if outside {
        let parent = read_doc(agent, node, |d| {
            let parent = d.node(node).ok()?.parent()?;
            (!matches!(d.node(parent).map(|n| n.kind()), Ok(NodeKind::Document))).then_some(parent)
        })?;
        match parent {
            Some(parent) => parent,
            None => {
                return Err(exception(
                    agent,
                    "NoModificationAllowedError",
                    "the element has no parent element to insert beside it",
                ));
            }
        }
    } else {
        node
    };
    let fragment = parse_fragment(agent, context, markup.as_units())?;
    with_root(agent, fragment, |agent| {
        call_method(agent, this, method, &[fragment]).map(drop)
    })?;
    Ok(Value::UNDEFINED)
}

fn create_contextual_fragment(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let (start, _) = super::ranges::points(agent, this)?;
    let value = super::required_arg(agent, args, 0)?;
    let markup =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    let context = read_doc(agent, start.node, |d| {
        match d.node(start.node).map(|n| n.kind()) {
            Ok(NodeKind::Element(_)) => start.node,
            _ => d
                .node(start.node)
                .ok()
                .and_then(|n| n.parent())
                .unwrap_or(start.node),
        }
    })?;
    parse_fragment(agent, context, markup.as_units())
}

fn construct_parser(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("DOMParser requires new");
    };
    let proto = agent.host_prototype_from_new_target("DOMParser", target)?;
    Ok(Value::object(agent.new_object_with(Some(proto))?))
}

/// Parse a whole HTML document into a new, script-disabled document.
fn parse_document(agent: &mut Agent, markup: &[u16]) -> JsResult<Value> {
    let limits = with_page(agent, |agent, page| {
        page.read(agent, page.main, |_, document| Ok(document.limits()))
    })?;
    let text = String::from_utf16_lossy(markup);
    let parsed = HtmlDocumentParser::new(
        ParserLimits {
            document: limits,
            ..ParserLimits::default()
        },
        CancellationToken::default(),
    )
    .and_then(|mut parser| {
        parser.set_initial_encoding(rustic_html::Encoding::Utf8)?;
        parser.feed(text.as_bytes())?;
        parser.finish()
    });
    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(exception(
                agent,
                "NotSupportedError",
                &format!("the markup could not be parsed: {error:?}"),
            ));
        }
    };
    let quirks = parsed.mode() == rustic_html::DocumentMode::Quirks;
    super::documents::register(agent, parsed.into_document(), None, quirks, None)
}

fn parse_html_unsafe(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = super::required_arg(agent, args, 0)?;
    let markup =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    parse_document(agent, markup.as_units())
}

fn parse_from_string(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = super::required_arg(agent, args, 0)?;
    let markup =
        crate::webidl::to_dom_string(agent, value, crate::webidl::DomStringConversion::Default)?;
    let kind = super::required_arg(agent, args, 1)?;
    let kind =
        crate::webidl::to_dom_string(agent, kind, crate::webidl::DomStringConversion::Default)?;
    let kind = String::from_utf16_lossy(kind.as_units());
    match kind.as_str() {
        "text/html" => parse_document(agent, markup.as_units()),
        "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml" => {
            xml_error_document(agent)
        }
        _ => agent.type_error("DOMParser type must be a supported MIME type"),
    }
}

/// An XML document holding a `parsererror` element (no XML parser yet,
/// TD-233).
fn xml_error_document(agent: &mut Agent) -> JsResult<Value> {
    let limits = with_page(agent, |agent, page| {
        page.read(agent, page.main, |_, document| Ok(document.limits()))
    })?;
    let built = (|| {
        let mut document = Document::new_with_format(limits, DocumentFormat::Xml)?;
        let name = rustic_dom::QualifiedName::from_parsed(
            Some("http://www.mozilla.org/newlayout/xml/parsererror.xml"),
            None,
            "parsererror",
        )?;
        let error = document.create_element(name)?;
        let root = document.root();
        document.append_child(root, error)?;
        let text = document.create_text("XML parsing is not supported")?;
        document.append_child(error, text)?;
        Ok::<_, rustic_dom::DomError>(document)
    })();
    let document = built.map_err(|error| super::dom_exception::from_dom_error(agent, error))?;
    super::documents::register(agent, document, None, false, None)
}

/// `execCommand("insertHTML")`: replace the selection in `host` with the
/// parsed markup; whether anything changed.
pub(super) fn insert_html(agent: &mut Agent, host: NodeId, markup: &[u16]) -> JsResult<bool> {
    let Some((start, _)) = super::editing::selection_in(agent, host)? else {
        return Ok(false);
    };
    let context = read_doc(agent, host, |d| {
        match d.node(start.node).map(|n| n.kind()) {
            Ok(NodeKind::Element(_)) => start.node,
            _ => d
                .node(start.node)
                .ok()
                .and_then(|n| n.parent())
                .unwrap_or(host),
        }
    })?;
    let fragment = parse_fragment(agent, context, markup)?;
    let fragment_id = node_of(agent, fragment)?;
    with_root(agent, fragment, |agent| {
        super::editing::apply(agent, host, move |d, h, s, e| {
            let caret = super::editing::ops::delete_range(d, h, s, e)?;
            super::editing::commands::insert_node_at(d, caret, fragment_id)
        })
    })?;
    Ok(true)
}
