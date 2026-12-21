//! Broad browser web-compatibility Web APIs (`render.browser_compat`):
//!
//! - `Document`: `head`, `scrollingElement`, `URL`, `documentURI`, `referrer`,
//!   `domain`, `dir`, `cookie` (via optional [`super::CookieHost`] or bounded
//!   in-page fallback), `scripts`, `forms`, `images`, `links`, `anchors`,
//!   `getElementsByName`, `elementFromPoint`, `elementsFromPoint`,
//!   `adoptedStyleSheets`.
//! - Constructable `CSSStyleSheet` (`new CSSStyleSheet`, `replaceSync`, `replace`,
//!   `insertRule`, `deleteRule`, writable `disabled`, dynamic `cssRules`/`rules`),
//!   `HTMLStyleElement.prototype.sheet`, `HTMLLinkElement.prototype.sheet`, and
//!   `ShadowRoot.prototype.{adoptedStyleSheets, elementFromPoint, elementsFromPoint}`.
//! - `Element`: `clientWidth`, `clientHeight`, `clientTop`, `clientLeft`,
//!   `scrollWidth`, `scrollHeight`, `getClientRects` (`DOMRectList`),
//!   `insertAdjacentElement`, `insertAdjacentText`.
//! - `HTMLElement`: `dataset` (`DOMStringMap` Proxy), `innerText`, `offsetHeight`,
//!   `offsetTop`, `offsetLeft`, `offsetParent`.
//! - `HTMLScriptElement`: `src`, `type`, `async`, `defer`, `noModule`, `crossOrigin`,
//!   `integrity`, `referrerPolicy`, `charset`, `nonce`, `text`.
//! - `SVGElement` and `SVGSVGElement`.
//! - `Window`: `innerWidth`, `innerHeight`, `outerWidth`, `outerHeight`,
//!   `devicePixelRatio`, `screenX`, `screenY`, `screenLeft`, `screenTop`, `screen`,
//!   `visualViewport`, `trustedTypes`, `Image`, `Option`, `XMLSerializer`,
//!   `MediaMetadata`.
//! - `Performance.prototype.timing` (`PerformanceTiming`).
//! - `Navigator`: `permissions`, `mediaSession`, `connection`, `userAgentData`,
//!   `maxTouchPoints`.
//! - Activation of dynamically inserted `<script>` and `<link rel="stylesheet">`
//!   elements via [`super::window::WindowScheduler`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustic_css::CssParser;
use rustic_dom::{
    Document, DomString, Element, HTML_NAMESPACE, NodeId, NodeKind, QualifiedName, SVG_NAMESPACE,
    SerializeOptions,
};
use rustic_js::Source;
use rustic_js::module::{GraphLimits, ModuleGraph};
use rustic_js::runtime::{
    Abrupt, Agent, ErrorKind, HostRoot, JsResult, JsStr, Kind, LiveIndexAccess, LiveNameAccess,
    NativeFn, ObjectId, OutOfMemory, PropertyDescriptor, PropertyKey, StringId, Value,
};
use rustic_url::Url;

use super::creation::{document_receiver, exception, string};
use super::editing::call_method;
use super::events::{
    self, PrivateArray, define_method, fire_plain, report_callback_error, with_root,
};
use super::fetch::{ScriptRequest, read_script_body};
use super::traversal::{node_of, read_doc, wrap_node};
use super::window::TimerHandler;
use super::{
    ElementMetrics, dom_exception, dom_rect, illegal_constructor, install_interface, prototype,
    quirks_mode, read_layout, read_node, required_arg, with_mut_tree, with_page, wrap,
};
use crate::webidl::{DomStringConversion, from_dom_units, to_dom_string};

const MAX_FALLBACK_COOKIES: usize = 180;
const MAX_SERIALIZED: usize = 16 * 1024 * 1024;
const MAX_DYNAMIC_RULES: usize = 65_536;
const MAX_DYNAMIC_SCRIPT_BYTES: usize = 32 * 1024 * 1024;

// Slots inside `CompatState::objects` (`PrivateArray`).
const OBJ_PROXY_CTOR: u32 = 0;
const OBJ_SCREEN: u32 = 1;
const OBJ_VISUAL_VIEWPORT: u32 = 2;
const OBJ_TT_FACTORY: u32 = 3;
const OBJ_TT_DEFAULT_POLICY: u32 = 4;
const OBJ_TIMING: u32 = 5;
const OBJ_PERMISSIONS: u32 = 6;
const OBJ_MEDIA_SESSION: u32 = 7;
const OBJ_CONNECTION: u32 = 8;
const OBJ_UA_DATA: u32 = 9;
const OBJ_EMPTY_HTML: u32 = 10;
const OBJ_EMPTY_SCRIPT: u32 = 11;
const OBJ_DYNAMIC_TASK: u32 = 12;
const OBJ_LEN: usize = 13;

// Slots inside constructed `CSSStyleSheet` `PrivateArray`.
const SHEET_RULES_LIST: u32 = 0;
const SHEET_CSS_TEXT: u32 = 1;
const SHEET_DISABLED: u32 = 2;
const SHEET_RULE_SOURCES: u32 = 3;

// Slots inside `TrustedTypePolicy` `PrivateArray`.
const POLICY_NAME: u32 = 0;
const POLICY_HTML: u32 = 1;
const POLICY_SCRIPT: u32 = 2;
const POLICY_SCRIPT_URL: u32 = 3;

/// Per-page compatibility bindings state rooted with the realm.
#[derive(Debug)]
pub(super) struct CompatState {
    objects: PrivateArray,
    datasets_by_target: ObjectId,
    datasets_by_element: ObjectId,
    constructed_sheets: ObjectId,
    link_sheets: ObjectId,
    tt_strings: ObjectId,
    policy_records: ObjectId,
    adopted_by_root: RefCell<HashMap<Option<NodeId>, HostRoot>>,
    fallback_cookies: RefCell<Vec<(String, String)>>,
    referrer: RefCell<String>,
    domain_override: RefCell<Option<String>>,
    created_scripts: RefCell<HashSet<NodeId>>,
    started_scripts: RefCell<HashSet<NodeId>>,
    notified_links: RefCell<HashSet<NodeId>>,
    page_origin_ms: f64,
    is_worker: bool,
}

impl CompatState {
    pub(super) fn new(agent: &mut Agent) -> JsResult<Self> {
        let proxy_key = agent.heap.key("Proxy")?;
        let proxy_ctor = agent.get(agent.intrinsics.global, proxy_key)?;
        let dynamic_task = Value::object(agent.new_native_function(
            run_dynamic_element_task,
            "runDynamicElementTask",
            1,
        )?);
        let init = [
            proxy_ctor,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            dynamic_task,
        ];
        debug_assert_eq!(init.len(), OBJ_LEN);
        let objects = PrivateArray::new(agent, &init)?;
        agent.root(objects.value())?;
        let datasets_by_target = agent.new_weak_map()?;
        agent.root(Value::object(datasets_by_target))?;
        let datasets_by_element = agent.new_weak_map()?;
        agent.root(Value::object(datasets_by_element))?;
        let constructed_sheets = agent.new_weak_map()?;
        agent.root(Value::object(constructed_sheets))?;
        let link_sheets = agent.new_weak_map()?;
        agent.root(Value::object(link_sheets))?;
        let tt_strings = agent.new_weak_map()?;
        agent.root(Value::object(tt_strings))?;
        let policy_records = agent.new_weak_map()?;
        agent.root(Value::object(policy_records))?;
        let page_origin_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        Ok(Self {
            objects,
            datasets_by_target,
            datasets_by_element,
            constructed_sheets,
            link_sheets,
            tt_strings,
            policy_records,
            adopted_by_root: RefCell::new(HashMap::new()),
            fallback_cookies: RefCell::new(Vec::new()),
            referrer: RefCell::new(String::new()),
            domain_override: RefCell::new(None),
            created_scripts: RefCell::new(HashSet::new()),
            started_scripts: RefCell::new(HashSet::new()),
            notified_links: RefCell::new(HashSet::new()),
            page_origin_ms,
            is_worker: false,
        })
    }

    pub(super) fn new_worker(agent: &mut Agent) -> JsResult<Self> {
        let mut st = Self::new(agent)?;
        st.is_worker = true;
        Ok(st)
    }
}

/// Install all Window-only compatibility interfaces, properties, and constructors.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_document_extensions(agent)?;
    install_css_stylesheet_extensions(agent)?;
    install_element_extensions(agent)?;
    install_html_element_extensions(agent)?;
    install_script_and_style_elements(agent)?;
    install_svg_interfaces(agent)?;
    install_window_extensions(agent)?;
    install_performance_timing(agent)?;
    install_navigator_extensions(agent)?;
    install_compat_events(agent)?;
    Ok(())
}

fn array_from_values(agent: &mut Agent, values: &[Value]) -> JsResult<Value> {
    let arr = agent.new_array()?;
    let val = Value::object(arr);
    with_root(agent, val, |agent| {
        for (i, &item) in values.iter().enumerate() {
            agent.create_data_property_or_throw(arr, PropertyKey::Index(i as u32), item)?;
        }
        Ok(val)
    })
}

fn to_len(agent: &mut Agent, value: Value) -> JsResult<usize> {
    let n = agent.to_number(value)?;
    if !n.is_finite() || n <= 0.0 {
        return Ok(0);
    }
    Ok((n.trunc() as usize).min(MAX_DYNAMIC_RULES))
}

// ============================================================================
// 1. Document Extensions & Live Collections
// ============================================================================

fn install_document_extensions(agent: &mut Agent) -> JsResult<()> {
    let doc = prototype(agent, "Document")?;
    define_accessor(agent, doc, "head", doc_head, None)?;
    define_accessor(agent, doc, "scrollingElement", doc_scrolling_element, None)?;
    define_accessor(agent, doc, "URL", doc_url, None)?;
    define_accessor(agent, doc, "documentURI", doc_url, None)?;
    define_accessor(agent, doc, "referrer", doc_referrer, None)?;
    define_accessor(agent, doc, "domain", doc_domain, Some(doc_set_domain))?;
    define_accessor(agent, doc, "dir", doc_dir, Some(doc_set_dir))?;
    define_accessor(agent, doc, "title", doc_title, Some(doc_set_title))?;
    define_accessor(agent, doc, "cookie", doc_cookie, Some(doc_set_cookie))?;
    define_accessor(agent, doc, "scripts", doc_scripts, None)?;
    define_accessor(agent, doc, "forms", doc_forms, None)?;
    define_accessor(agent, doc, "images", doc_images, None)?;
    define_accessor(agent, doc, "links", doc_links, None)?;
    define_accessor(agent, doc, "anchors", doc_anchors, None)?;
    define_accessor(
        agent,
        doc,
        "adoptedStyleSheets",
        adopted_style_sheets,
        Some(set_adopted_style_sheets),
    )?;
    define_method(agent, doc, "getElementsByName", doc_get_elements_by_name, 1)?;
    define_method(agent, doc, "elementFromPoint", element_from_point, 2)?;
    define_method(agent, doc, "elementsFromPoint", elements_from_point, 2)?;
    define_method(
        agent,
        doc,
        "createAttribute",
        super::attributes::create_attribute,
        1,
    )?;

    let shadow = prototype(agent, "ShadowRoot")?;
    define_accessor(agent, shadow, "styleSheets", shadow_style_sheets, None)?;
    define_accessor(
        agent,
        shadow,
        "adoptedStyleSheets",
        adopted_style_sheets,
        Some(set_adopted_style_sheets),
    )?;
    define_method(agent, shadow, "elementFromPoint", element_from_point, 2)?;
    define_method(agent, shadow, "elementsFromPoint", elements_from_point, 2)?;
    Ok(())
}

fn first_html_child_of_root_element(document: &Document, tag: &str) -> Option<NodeId> {
    let root_el = document.children(document.root()).ok()?.find(|&id| {
        document
            .node(id)
            .is_ok_and(|n| matches!(n.kind(), NodeKind::Element(_)))
    })?;
    document.children(root_el).ok()?.find(|&id| {
        document.node(id).is_ok_and(|n| {
            matches!(
                n.kind(),
                NodeKind::Element(el)
                    if el.name().namespace() == Some(HTML_NAMESPACE) && el.name().local() == tag
            )
        })
    })
}

fn doc_head(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    document_receiver(agent, receiver)?;
    read_node(agent, receiver, |agent, wrappers, document, _, _| {
        match first_html_child_of_root_element(document, "head") {
            Some(id) => wrap(wrappers, agent, document, id),
            None => Ok(Value::NULL),
        }
    })
}

fn doc_scrolling_element(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let owner = document_receiver(agent, receiver)?;
    let quirks = quirks_mode(agent, owner)?;
    read_node(agent, receiver, |agent, wrappers, document, _, _| {
        if quirks {
            if let Some(body) = first_html_child_of_root_element(document, "body") {
                return wrap(wrappers, agent, document, body);
            }
            return Ok(Value::NULL);
        }
        let doc_el = document
            .children(document.root())
            .map_err(|e| dom_exception::from_dom_error(agent, e))?
            .find(|&id| {
                document
                    .node(id)
                    .is_ok_and(|n| matches!(n.kind(), NodeKind::Element(_)))
            });
        match doc_el {
            Some(id) => wrap(wrappers, agent, document, id),
            None => Ok(Value::NULL),
        }
    })
}

fn doc_url(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let id = document_receiver(agent, receiver)?;
    let url = with_page(agent, |_, page| {
        if id.document() == page.main {
            Ok(page.modern_web.current_url().serialize())
        } else {
            Ok("about:blank".to_owned())
        }
    })?;
    agent.string(&url)
}

fn doc_referrer(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let id = document_receiver(agent, receiver)?;
    let ref_str = with_page(agent, |_, page| {
        if id.document() == page.main {
            Ok(page.compat.referrer.borrow().clone())
        } else {
            Ok(String::new())
        }
    })?;
    agent.string(&ref_str)
}

fn doc_domain(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let id = document_receiver(agent, receiver)?;
    let domain = with_page(agent, |_, page| {
        if id.document() != page.main {
            return Ok(String::new());
        }
        if let Some(over) = page.compat.domain_override.borrow().as_deref() {
            return Ok(over.to_owned());
        }
        let url = page.modern_web.current_url();
        Ok(url.host().map_or_else(String::new, |h| h.serialize()))
    })?;
    agent.string(&domain)
}

fn doc_set_domain(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let id = document_receiver(agent, receiver)?;
    let val = required_arg(agent, args, 0)?;
    let requested = js_to_string(agent, val)?;
    let current_host = with_page(agent, |_, page| {
        if id.document() != page.main {
            return Ok(None);
        }
        Ok(page
            .modern_web
            .current_url()
            .host()
            .map(|h| h.serialize().to_ascii_lowercase()))
    })?;
    let Some(host) = current_host else {
        return Err(exception(agent, "SecurityError", "document has no domain"));
    };
    let req_lower = requested.to_ascii_lowercase();
    if req_lower == host || (host.ends_with(&format!(".{req_lower}")) && req_lower.contains('.')) {
        with_page(agent, |_, page| {
            *page.compat.domain_override.borrow_mut() = Some(req_lower);
            Ok(())
        })?;
        return Ok(Value::UNDEFINED);
    }
    Err(exception(
        agent,
        "SecurityError",
        "invalid document.domain assignment",
    ))
}

fn doc_dir(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    document_receiver(agent, receiver)?;
    let dir = read_node(agent, receiver, |_, _, document, _, _| {
        let Some(root_el) = document.children(document.root()).ok().and_then(|mut c| {
            c.find(|&id| {
                document
                    .node(id)
                    .is_ok_and(|n| matches!(n.kind(), NodeKind::Element(_)))
            })
        }) else {
            return Ok(String::new());
        };
        if let Ok(NodeKind::Element(el)) = document.node(root_el).map(|n| n.kind()) {
            if let Some(attr) = el
                .attributes()
                .iter()
                .find(|a| a.name().namespace().is_none() && a.name().local() == "dir")
            {
                let v = String::from_utf16_lossy(attr.value().as_units()).to_ascii_lowercase();
                if matches!(v.as_str(), "ltr" | "rtl" | "auto") {
                    return Ok(v);
                }
            }
        }
        Ok(String::new())
    })?;
    agent.string(&dir)
}

fn doc_set_dir(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    document_receiver(agent, receiver)?;
    let val = required_arg(agent, args, 0)?;
    let dir = to_dom_string(agent, val, DomStringConversion::Default)?;
    with_mut_tree(agent, receiver, |agent, document, _, _| {
        let Some(root_el) = document.children(document.root()).ok().and_then(|mut c| {
            c.find(|&id| {
                document
                    .node(id)
                    .is_ok_and(|n| matches!(n.kind(), NodeKind::Element(_)))
            })
        }) else {
            return Ok(Value::UNDEFINED);
        };
        let q = QualifiedName::from_parsed(None, None, "dir")
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        document
            .set_attribute(root_el, q, dir)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        Ok(Value::UNDEFINED)
    })
}

fn first_html_title_element(document: &Document) -> Option<NodeId> {
    let mut stack = vec![document.root()];
    while let Some(node) = stack.pop() {
        if let Ok(NodeKind::Element(el)) = document.node(node).map(|n| n.kind()) {
            if el.name().namespace() == Some(HTML_NAMESPACE) && el.name().local() == "title" {
                return Some(node);
            }
        }
        if let Ok(children) = document.children(node) {
            let kids: Vec<NodeId> = children.collect();
            for kid in kids.into_iter().rev() {
                stack.push(kid);
            }
        }
    }
    None
}

fn strip_and_collapse_ascii_ws(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_ws = true;
    for ch in input.chars() {
        if matches!(ch, '\t' | '\n' | '\u{000C}' | '\r' | ' ') {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn doc_title(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    document_receiver(agent, receiver)?;
    let title = read_node(agent, receiver, |_, _, document, _, _| {
        let Some(title_el) = first_html_title_element(document) else {
            return Ok(String::new());
        };
        let mut units = Vec::new();
        if let Ok(children) = document.children(title_el) {
            for cid in children {
                if let Ok(NodeKind::Text(t)) = document.node(cid).map(|n| n.kind()) {
                    units.extend_from_slice(t.as_units());
                }
            }
        }
        Ok(strip_and_collapse_ascii_ws(&String::from_utf16_lossy(
            &units,
        )))
    })?;
    agent.string(&title)
}

fn doc_set_title(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    document_receiver(agent, receiver)?;
    let val = required_arg(agent, args, 0)?;
    let text = to_dom_string(agent, val, DomStringConversion::Default)?;
    with_mut_tree(agent, receiver, |agent, document, _, _| {
        let title_el = match first_html_title_element(document) {
            Some(id) => id,
            None => {
                let Some(head) = first_html_child_of_root_element(document, "head") else {
                    return Ok(Value::UNDEFINED);
                };
                let q = QualifiedName::html("title")
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                let el = document
                    .create_element(q)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                document
                    .append_child(head, el)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                el
            }
        };
        let existing: Vec<NodeId> = document
            .children(title_el)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?
            .collect();
        for child in existing {
            document
                .detach(child)
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        }
        if !text.as_units().is_empty() {
            let text_node = document
                .create_text(text)
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            document
                .append_child(title_el, text_node)
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        }
        Ok(Value::UNDEFINED)
    })
}

fn shadow_style_sheets(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let Ok(root_id) = node_of(agent, receiver) else {
        return agent.type_error("expected a ShadowRoot receiver");
    };
    let owners = with_page(agent, |agent, page| {
        let Ok(mut wrappers) = page.wrappers.try_borrow_mut() else {
            return agent.type_error("DOM bindings are busy");
        };
        page.read(agent, root_id.document(), |agent, document| {
            let mut out = Vec::new();
            let mut stack = vec![root_id];
            while let Some(node) = stack.pop() {
                if let Ok(NodeKind::Element(el)) = document.node(node).map(|n| n.kind()) {
                    if el.name().namespace() == Some(HTML_NAMESPACE) && el.name().local() == "style"
                    {
                        let mut units = Vec::new();
                        if let Ok(children) = document.children(node) {
                            for cid in children {
                                if let Ok(NodeKind::Text(t)) = document.node(cid).map(|n| n.kind())
                                {
                                    units.extend_from_slice(t.as_units());
                                }
                            }
                        }
                        let text = String::from_utf16_lossy(&units);
                        let media = element_attr(el, "media").unwrap_or_default();
                        let wrapper = wrap(&mut wrappers, agent, document, node)?;
                        let root = agent.root(wrapper)?;
                        out.push((wrapper, root, text, media));
                    }
                }
                if let Ok(children) = document.children(node) {
                    let kids: Vec<NodeId> = children.collect();
                    for kid in kids.into_iter().rev() {
                        stack.push(kid);
                    }
                }
            }
            Ok(out)
        })
    })?;
    let mut sheets = Vec::new();
    let mut err = None;
    for (owner, _, text, media) in &owners {
        match super::cssom::style_element_sheet(agent, *owner, text, media) {
            Ok(sheet) => sheets.push(sheet),
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    for (_, root, _, _) in owners {
        agent.unroot(root);
    }
    if let Some(e) = err {
        return Err(e);
    }
    array_from_values(agent, &sheets)
}

fn doc_cookie(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let id = document_receiver(agent, receiver)?;
    let s = with_page(agent, |_, page| {
        if id.document() != page.main {
            return Ok(String::new());
        }
        if let Some(host) = page.cookies.borrow().as_ref() {
            return Ok(host.cookie_string());
        }
        let url = page.modern_web.current_url();
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(String::new());
        }
        let list = page.compat.fallback_cookies.borrow();
        let out = list
            .iter()
            .map(|(k, v)| {
                if k.is_empty() {
                    v.clone()
                } else {
                    format!("{k}={v}")
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        Ok(out)
    })?;
    agent.string(&s)
}

fn doc_set_cookie(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let id = document_receiver(agent, receiver)?;
    let val = required_arg(agent, args, 0)?;
    let raw = js_to_string(agent, val)?;
    with_page(agent, |_, page| {
        if id.document() != page.main {
            return Ok(());
        }
        if let Some(host) = page.cookies.borrow().as_ref() {
            host.set_cookie(&raw);
            return Ok(());
        }
        let url = page.modern_web.current_url();
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(());
        }
        apply_fallback_cookie(&mut page.compat.fallback_cookies.borrow_mut(), &raw);
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

fn apply_fallback_cookie(store: &mut Vec<(String, String)>, raw: &str) {
    let mut parts = raw.split(';');
    let Some(nv) = parts.next() else {
        return;
    };
    let (name, value) = match nv.split_once('=') {
        Some((k, v)) => (k.trim().to_owned(), v.trim().to_owned()),
        None => (String::new(), nv.trim().to_owned()),
    };
    if name.is_empty() && value.is_empty() {
        return;
    }
    let mut delete = false;
    for attr in parts {
        let attr = attr.trim();
        if let Some((ak, av)) = attr.split_once('=') {
            if ak.trim().eq_ignore_ascii_case("max-age") {
                if let Ok(age) = av.trim().parse::<i64>() {
                    if age <= 0 {
                        delete = true;
                    }
                }
            } else if ak.trim().eq_ignore_ascii_case("expires")
                && (av.contains("1970") || av.contains("1999") || av.contains("2000"))
            {
                delete = true;
            }
        }
    }
    if delete {
        store.retain(|(k, _)| k != &name);
        return;
    }
    if let Some((_, slot)) = store.iter_mut().find(|(k, _)| k == &name) {
        *slot = value;
    } else if store.len() < MAX_FALLBACK_COOKIES {
        store.push((name, value));
    }
}

#[derive(Clone, Copy)]
enum DocCollectionKind {
    Scripts,
    Forms,
    Images,
    Links,
    Anchors,
}

fn matches_doc_collection(element: &Element, kind: DocCollectionKind) -> bool {
    if element.name().namespace() != Some(HTML_NAMESPACE) {
        return false;
    }
    let local = element.name().local();
    match kind {
        DocCollectionKind::Scripts => local == "script",
        DocCollectionKind::Forms => local == "form",
        DocCollectionKind::Images => local == "img",
        DocCollectionKind::Links => {
            (local == "a" || local == "area")
                && element
                    .attributes()
                    .iter()
                    .any(|a| a.name().namespace().is_none() && a.name().local() == "href")
        }
        DocCollectionKind::Anchors => {
            local == "a"
                && element
                    .attributes()
                    .iter()
                    .any(|a| a.name().namespace().is_none() && a.name().local() == "name")
        }
    }
}

fn collect_doc_collection(
    agent: &mut Agent,
    source: Value,
    kind: DocCollectionKind,
) -> JsResult<Vec<NodeId>> {
    read_node(agent, source, |agent, _, document, root_id, _| {
        let mut out = Vec::new();
        let walk = document
            .walk(root_id)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        for (id, _) in walk.skip(1) {
            agent.check_native_work()?;
            if let Ok(NodeKind::Element(el)) = document.node(id).map(|n| n.kind()) {
                if matches_doc_collection(el, kind) {
                    out.try_reserve(1).map_err(|_| OutOfMemory)?;
                    out.push(id);
                }
            }
        }
        Ok(out)
    })
}

fn doc_coll_len<const K: u8>(agent: &mut Agent, source: Value) -> JsResult<u32> {
    let kind = doc_kind(K);
    let list = collect_doc_collection(agent, source, kind)?;
    u32::try_from(list.len()).map_err(|_| OutOfMemory.into())
}

fn doc_coll_item<const K: u8>(
    agent: &mut Agent,
    source: Value,
    index: u32,
) -> JsResult<Option<Value>> {
    let kind = doc_kind(K);
    let list = collect_doc_collection(agent, source, kind)?;
    let Some(&id) = list.get(index as usize) else {
        return Ok(None);
    };
    wrap_node(agent, id).map(Some)
}

fn doc_coll_named_item<const K: u8>(
    agent: &mut Agent,
    source: Value,
    name: StringId,
) -> JsResult<Option<Value>> {
    let target = agent.heap.string(name).to_text();
    if target.is_empty() {
        return Ok(None);
    }
    let kind = doc_kind(K);
    read_node(agent, source, |agent, wrappers, document, root_id, _| {
        let walk = document
            .walk(root_id)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        for (id, _) in walk.skip(1) {
            agent.check_native_work()?;
            if let Ok(NodeKind::Element(el)) = document.node(id).map(|n| n.kind()) {
                if matches_doc_collection(el, kind)
                    && el.attributes().iter().any(|a| {
                        a.name().namespace().is_none()
                            && matches!(a.name().local(), "id" | "name")
                            && String::from_utf16_lossy(a.value().as_units()) == target
                    })
                {
                    return wrap(wrappers, agent, document, id).map(Some);
                }
            }
        }
        Ok(None)
    })
}

fn doc_coll_named_contains<const K: u8>(
    agent: &mut Agent,
    source: Value,
    name: StringId,
) -> JsResult<bool> {
    let target = agent.heap.string(name).to_text();
    if target.is_empty() {
        return Ok(false);
    }
    let kind = doc_kind(K);
    read_node(agent, source, |agent, _, document, root_id, _| {
        let walk = document
            .walk(root_id)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        for (id, _) in walk.skip(1) {
            agent.check_native_work()?;
            if let Ok(NodeKind::Element(el)) = document.node(id).map(|n| n.kind()) {
                if matches_doc_collection(el, kind)
                    && el.attributes().iter().any(|a| {
                        a.name().namespace().is_none()
                            && matches!(a.name().local(), "id" | "name")
                            && String::from_utf16_lossy(a.value().as_units()) == target
                    })
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}

fn doc_coll_named_keys<const K: u8>(agent: &mut Agent, source: Value) -> JsResult<Vec<StringId>> {
    let kind = doc_kind(K);
    let names = read_node(agent, source, |agent, _, document, root_id, _| {
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        let walk = document
            .walk(root_id)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        for (id, _) in walk.skip(1) {
            agent.check_native_work()?;
            if let Ok(NodeKind::Element(el)) = document.node(id).map(|n| n.kind()) {
                if matches_doc_collection(el, kind) {
                    for attr in el.attributes() {
                        if attr.name().namespace().is_none()
                            && matches!(attr.name().local(), "id" | "name")
                        {
                            let s = String::from_utf16_lossy(attr.value().as_units());
                            if !s.is_empty() && seen.insert(s.clone()) {
                                keys.push(s);
                            }
                        }
                    }
                }
            }
        }
        Ok(keys)
    })?;
    let mut out = Vec::with_capacity(names.len());
    for key in &names {
        out.push(agent.heap.intern_str(key)?);
    }
    Ok(out)
}

const fn doc_kind(k: u8) -> DocCollectionKind {
    match k {
        0 => DocCollectionKind::Scripts,
        1 => DocCollectionKind::Forms,
        2 => DocCollectionKind::Images,
        3 => DocCollectionKind::Links,
        _ => DocCollectionKind::Anchors,
    }
}

macro_rules! doc_collection_access {
    ($name:ident, $named:ident, $k:expr) => {
        static $named: LiveNameAccess = LiveNameAccess {
            contains: doc_coll_named_contains::<$k>,
            item: doc_coll_named_item::<$k>,
            keys: doc_coll_named_keys::<$k>,
        };
        static $name: LiveIndexAccess = LiveIndexAccess {
            length: doc_coll_len::<$k>,
            item: doc_coll_item::<$k>,
            named: Some(&$named),
        };
    };
}

doc_collection_access!(SCRIPTS_ACCESS, SCRIPTS_NAMED, 0);
doc_collection_access!(FORMS_ACCESS, FORMS_NAMED, 1);
doc_collection_access!(IMAGES_ACCESS, IMAGES_NAMED, 2);
doc_collection_access!(LINKS_ACCESS, LINKS_NAMED, 3);
doc_collection_access!(ANCHORS_ACCESS, ANCHORS_NAMED, 4);

fn make_doc_collection(
    agent: &mut Agent,
    receiver: Value,
    access: &'static LiveIndexAccess,
) -> JsResult<Value> {
    document_receiver(agent, receiver)?;
    let proto = prototype(agent, "HTMLCollection")?;
    let object = agent.new_indexed_view("HTMLCollection", proto, receiver, access)?;
    Ok(Value::object(object))
}

fn doc_scripts(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    make_doc_collection(agent, r, &SCRIPTS_ACCESS)
}
fn doc_forms(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    make_doc_collection(agent, r, &FORMS_ACCESS)
}
fn doc_images(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    make_doc_collection(agent, r, &IMAGES_ACCESS)
}
fn doc_links(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    make_doc_collection(agent, r, &LINKS_ACCESS)
}
fn doc_anchors(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    make_doc_collection(agent, r, &ANCHORS_ACCESS)
}

fn doc_get_elements_by_name(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    document_receiver(agent, receiver)?;
    let arg = required_arg(agent, args, 0)?;
    let target = string(agent, arg)?;
    let ids = read_node(agent, receiver, |agent, _, document, root_id, _| {
        let mut out = Vec::new();
        let walk = document
            .walk(root_id)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        for (id, _) in walk.skip(1) {
            agent.check_native_work()?;
            if let Ok(NodeKind::Element(el)) = document.node(id).map(|n| n.kind()) {
                if el.attributes().iter().any(|a| {
                    a.name().namespace().is_none()
                        && a.name().local() == "name"
                        && a.value().as_units() == target.as_units()
                }) {
                    out.try_reserve(1).map_err(|_| OutOfMemory)?;
                    out.push(id);
                }
            }
        }
        Ok(out)
    })?;
    let mut values = Vec::with_capacity(ids.len());
    for id in ids {
        values.push(wrap_node(agent, id)?);
    }
    let proto = prototype(agent, "NodeList")?;
    Ok(Value::object(agent.new_indexed_snapshot(
        "NodeList",
        proto,
        values.into_boxed_slice(),
    )?))
}

fn element_from_point(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let arg0 = required_arg(agent, args, 0)?;
    let arg1 = required_arg(agent, args, 1)?;
    let x = agent.to_number(arg0)?;
    let y = agent.to_number(arg1)?;
    let root_id = node_of(agent, receiver)?;
    let hit = with_page(agent, |_, page| {
        if root_id.document() != page.main {
            return Ok(None);
        }
        Ok(page.tree.element_from_point(x, y).ok().flatten())
    })?;
    match hit {
        Some(id) => wrap_node(agent, id),
        None => Ok(Value::NULL),
    }
}

fn elements_from_point(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let arg0 = required_arg(agent, args, 0)?;
    let arg1 = required_arg(agent, args, 1)?;
    let x = agent.to_number(arg0)?;
    let y = agent.to_number(arg1)?;
    let root_id = node_of(agent, receiver)?;
    let hits = with_page(agent, |_, page| {
        if root_id.document() != page.main {
            return Ok(Vec::new());
        }
        Ok(page.tree.elements_from_point(x, y).unwrap_or_default())
    })?;
    let mut vals = Vec::with_capacity(hits.len());
    for id in hits {
        vals.push(wrap_node(agent, id)?);
    }
    array_from_values(agent, &vals)
}

// ============================================================================
// 2. Constructable CSSStyleSheet, <style>/<link>.sheet, & adoptedStyleSheets
// ============================================================================

fn install_css_stylesheet_extensions(agent: &mut Agent) -> JsResult<()> {
    let proto = prototype(agent, "CSSStyleSheet")?;
    define_accessor(agent, proto, "cssRules", css_sheet_rules, None)?;
    define_accessor(agent, proto, "rules", css_sheet_rules, None)?;
    define_accessor(
        agent,
        proto,
        "disabled",
        css_sheet_disabled,
        Some(css_sheet_set_disabled),
    )?;
    define_method(agent, proto, "replaceSync", css_sheet_replace_sync, 1)?;
    define_method(agent, proto, "replace", css_sheet_replace, 1)?;
    define_method(agent, proto, "insertRule", css_sheet_insert_rule, 1)?;
    define_method(agent, proto, "deleteRule", css_sheet_delete_rule, 1)?;
    Ok(())
}

pub(super) fn construct_css_style_sheet(
    agent: &mut Agent,
    _: Value,
    args: &[Value],
) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("CSSStyleSheet constructor requires 'new'");
    };
    let proto = agent.host_prototype_from_new_target("CSSStyleSheet", target)?;
    let sheet_obj = Value::object(agent.new_object_with(Some(proto))?);
    let mut disabled = false;
    let mut media_text = String::new();
    if let Some(opts) = args.first().and_then(|v| v.as_object()) {
        let dk = agent.heap.key("disabled")?;
        let dv = agent.get(opts, dk)?;
        if dv != Value::UNDEFINED {
            disabled = agent.to_boolean(dv);
        }
        let mk = agent.heap.key("media")?;
        let mv = agent.get(opts, mk)?;
        if mv != Value::UNDEFINED {
            if let Some(m_obj) = mv.as_object() {
                let mt_k = agent.heap.key("mediaText")?;
                let mt_v = agent.get(m_obj, mt_k)?;
                if mt_v != Value::UNDEFINED {
                    media_text = js_to_string(agent, mt_v)?;
                } else {
                    media_text = js_to_string(agent, mv)?;
                }
            } else {
                media_text = js_to_string(agent, mv)?;
            }
        }
    }
    with_root(agent, sheet_obj, |agent| {
        let rules_list = super::cssom::sheet_rules_from_css(agent, sheet_obj, "")?;
        let media = super::cssom::sheet_media_list(agent, &media_text)?;
        let rule_sources = PrivateArray::new(agent, &[])?;
        let css_text = agent.string("")?;
        let data = PrivateArray::new(
            agent,
            &[
                rules_list,
                css_text,
                Value::boolean(disabled),
                rule_sources.value(),
            ],
        )?;
        with_page(agent, |agent, page| {
            agent.weak_map_set(page.compat.constructed_sheets, sheet_obj, data.value())
        })?;
        super::cssom::register_sheet_slots(
            agent,
            sheet_obj,
            Value::NULL,
            media,
            rules_list,
            css_text,
        )?;
        Ok(sheet_obj)
    })
}

fn constructed_sheet_data(agent: &mut Agent, sheet: Value) -> JsResult<Option<PrivateArray>> {
    with_page(agent, |agent, page| {
        let v = agent.weak_map_get(page.compat.constructed_sheets, sheet);
        Ok(PrivateArray::from_value(v))
    })
}

fn css_sheet_rules(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(data) = constructed_sheet_data(agent, this)? {
        return data.get(agent, SHEET_RULES_LIST);
    }
    super::cssom::sheet_slot_rules(agent, this)
}

fn css_sheet_disabled(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(data) = constructed_sheet_data(agent, this)? {
        return data.get(agent, SHEET_DISABLED);
    }
    let owner = super::cssom::sheet_owner_node(agent, this)?;
    if let Ok(id) = node_of(agent, owner) {
        let disabled = read_doc(agent, id, |d| match d.node(id).map(|n| n.kind()) {
            Ok(NodeKind::Element(el)) => element_attr(el, "disabled").is_some(),
            _ => false,
        })?;
        return Ok(Value::boolean(disabled));
    }
    Ok(Value::FALSE)
}

fn css_sheet_set_disabled(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let val = required_arg(agent, args, 0)?;
    let disabled = agent.to_boolean(val);
    if let Some(data) = constructed_sheet_data(agent, this)? {
        data.set(agent, SHEET_DISABLED, Value::boolean(disabled))?;
        return Ok(Value::UNDEFINED);
    }
    let owner = super::cssom::sheet_owner_node(agent, this)?;
    if owner.as_object().is_some() {
        let _ = with_mut_tree(agent, owner, |agent, document, _, id| {
            let res = if disabled {
                let q = QualifiedName::from_parsed(None, None, "disabled")
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                document
                    .set_attribute(id, q, DomString::default())
                    .map(|_| ())
            } else {
                document.remove_attribute(id, None, "disabled").map(|_| ())
            };
            res.map_err(|e| dom_exception::from_dom_error(agent, e))
        });
    }
    Ok(Value::UNDEFINED)
}

fn rebuild_constructed_sheet(agent: &mut Agent, sheet: Value, text: &str) -> JsResult<()> {
    let Some(data) = constructed_sheet_data(agent, sheet)? else {
        return Err(exception(
            agent,
            "NotAllowedError",
            "can only modify constructed CSSStyleSheet",
        ));
    };
    let rules_list = super::cssom::sheet_rules_from_css(agent, sheet, text)?;
    let css_val = agent.string(text)?;
    data.set(agent, SHEET_RULES_LIST, rules_list)?;
    data.set(agent, SHEET_CSS_TEXT, css_val)?;
    Ok(())
}

fn split_top_level_rules(css: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut in_string: Option<char> = None;
    let mut escaped = false;
    let mut in_comment = false;
    let mut chars = css.chars().peekable();
    while let Some(c) = chars.next() {
        if in_comment {
            current.push(c);
            if c == '*' && chars.peek() == Some(&'/') {
                current.push('/');
                chars.next();
                in_comment = false;
            }
            continue;
        }
        if let Some(q) = in_string {
            current.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                in_string = None;
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            current.push('/');
            current.push('*');
            chars.next();
            in_comment = true;
            continue;
        }
        if c == '"' || c == '\'' {
            in_string = Some(c);
            current.push(c);
            continue;
        }
        match c {
            '{' => {
                depth = depth.saturating_add(1);
                current.push(c);
            }
            '}' => {
                current.push(c);
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        let trimmed = current.trim().to_owned();
                        if !trimmed.is_empty() {
                            rules.push(trimmed);
                        }
                        current.clear();
                    }
                }
            }
            ';' if depth == 0 => {
                current.push(c);
                let trimmed = current.trim().to_owned();
                if !trimmed.is_empty() {
                    rules.push(trimmed);
                }
                current.clear();
            }
            _ => current.push(c),
        }
    }
    let tail = current.trim();
    if !tail.is_empty() && rules.is_empty() {
        rules.push(tail.to_owned());
    }
    rules
}

fn apply_replace_sync(agent: &mut Agent, this: Value, text: &str) -> JsResult<()> {
    let Some(data) = constructed_sheet_data(agent, this)? else {
        return Err(exception(
            agent,
            "NotAllowedError",
            "can only call replaceSync on constructed CSSStyleSheet",
        ));
    };
    let parsed_sources = split_top_level_rules(text);
    let mut source_vals = Vec::with_capacity(parsed_sources.len().min(MAX_DYNAMIC_RULES));
    for src in parsed_sources.iter().take(MAX_DYNAMIC_RULES) {
        source_vals.push(agent.string(src)?);
    }
    let rule_sources = PrivateArray::new(agent, &source_vals)?;
    data.set(agent, SHEET_RULE_SOURCES, rule_sources.value())?;
    rebuild_constructed_sheet(agent, this, text)
}

fn css_sheet_replace_sync(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let arg = required_arg(agent, args, 0)?;
    let text = js_to_string(agent, arg)?;
    apply_replace_sync(agent, this, &text)?;
    Ok(Value::UNDEFINED)
}

fn css_sheet_replace(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    let result = (|| -> JsResult<()> {
        let arg = required_arg(agent, args, 0)?;
        let text = js_to_string(agent, arg)?;
        apply_replace_sync(agent, this, &text)
    })();
    match result {
        Ok(()) => {
            agent.resolve_host_promise(promise, this)?;
        }
        Err(Abrupt::Throw(err)) => {
            agent.reject_host_promise(promise, err);
        }
        Err(other) => return Err(other),
    }
    Ok(Value::object(promise))
}

fn read_rule_sources(agent: &mut Agent, data: PrivateArray) -> JsResult<Vec<String>> {
    let arr = PrivateArray::from_value(data.get(agent, SHEET_RULE_SOURCES)?)
        .ok_or(Abrupt::Throw(Value::NULL))?;
    let len = arr.len(agent)?;
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        let item = arr.get(agent, i)?;
        out.push(js_to_string(agent, item)?);
    }
    Ok(out)
}

fn write_rule_sources(
    agent: &mut Agent,
    sheet: Value,
    data: PrivateArray,
    sources: &[String],
) -> JsResult<()> {
    let mut vals = Vec::with_capacity(sources.len());
    for s in sources {
        vals.push(agent.string(s)?);
    }
    let arr = PrivateArray::new(agent, &vals)?;
    data.set(agent, SHEET_RULE_SOURCES, arr.value())?;
    let combined = sources.join("\n");
    rebuild_constructed_sheet(agent, sheet, &combined)
}

fn style_owner_text(agent: &mut Agent, sheet: Value) -> JsResult<Option<(Value, String)>> {
    let owner = super::cssom::sheet_owner_node(agent, sheet)?;
    let Ok(id) = node_of(agent, owner) else {
        return Ok(None);
    };
    let text = read_doc(agent, id, |d| match d.node(id).map(|n| n.kind()) {
        Ok(NodeKind::Element(el))
            if el.name().namespace() == Some(HTML_NAMESPACE) && el.name().local() == "style" =>
        {
            let mut units = Vec::new();
            if let Ok(children) = d.children(id) {
                for cid in children {
                    if let Ok(NodeKind::Text(t)) = d.node(cid).map(|n| n.kind()) {
                        units.extend_from_slice(t.as_units());
                    }
                }
            }
            Some(String::from_utf16_lossy(&units))
        }
        _ => None,
    })?;
    Ok(text.map(|t| (owner, t)))
}

fn set_style_owner_text(agent: &mut Agent, owner: Value, css: &str) -> JsResult<()> {
    let dom_str = DomString::from(css);
    with_mut_tree(agent, owner, |agent, document, _, id| {
        document
            .replace_children_with_text(id, dom_str)
            .map_err(|e| dom_exception::from_dom_error(agent, e))
    })
}

fn css_sheet_insert_rule(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let arg0 = required_arg(agent, args, 0)?;
    let rule = js_to_string(agent, arg0)?;
    let index = match args.get(1).copied() {
        None | Some(Value::UNDEFINED) => 0usize,
        Some(v) => {
            let n = agent.to_number(v)?;
            if !n.is_finite() || n < 0.0 {
                return Err(exception(agent, "IndexSizeError", "invalid rule index"));
            }
            n.trunc() as usize
        }
    };
    let parser = CssParser::default();
    if rustic_style::StyleSheet::parse(&parser, &rule, rustic_style::Origin::Author).is_err() {
        return Err(exception(agent, "SyntaxError", "failed to parse CSS rule"));
    }
    if let Some(data) = constructed_sheet_data(agent, this)? {
        let mut sources = read_rule_sources(agent, data)?;
        if index > sources.len() {
            return Err(exception(
                agent,
                "IndexSizeError",
                "rule index out of bounds",
            ));
        }
        sources.insert(index, rule);
        write_rule_sources(agent, this, data, &sources)?;
        return Ok(Value::number(index as f64));
    }
    if let Some((owner, current_css)) = style_owner_text(agent, this)? {
        let mut sources = split_top_level_rules(&current_css);
        if index > sources.len() {
            return Err(exception(
                agent,
                "IndexSizeError",
                "rule index out of bounds",
            ));
        }
        sources.insert(index, rule);
        let next_css = sources.join("\n");
        set_style_owner_text(agent, owner, &next_css)?;
        let _ = super::cssom::style_element_sheet(agent, owner, &next_css, "");
        return Ok(Value::number(index as f64));
    }
    Err(exception(
        agent,
        "NotAllowedError",
        "insertRule requires a modifiable CSSStyleSheet",
    ))
}

fn css_sheet_delete_rule(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let v = required_arg(agent, args, 0)?;
    let n = agent.to_number(v)?;
    if !n.is_finite() || n < 0.0 {
        return Err(exception(agent, "IndexSizeError", "invalid rule index"));
    }
    let index = n.trunc() as usize;
    if let Some(data) = constructed_sheet_data(agent, this)? {
        let mut sources = read_rule_sources(agent, data)?;
        if index >= sources.len() {
            return Err(exception(
                agent,
                "IndexSizeError",
                "rule index out of bounds",
            ));
        }
        sources.remove(index);
        write_rule_sources(agent, this, data, &sources)?;
        return Ok(Value::UNDEFINED);
    }
    if let Some((owner, current_css)) = style_owner_text(agent, this)? {
        let mut sources = split_top_level_rules(&current_css);
        if index >= sources.len() {
            return Err(exception(
                agent,
                "IndexSizeError",
                "rule index out of bounds",
            ));
        }
        sources.remove(index);
        let next_css = sources.join("\n");
        set_style_owner_text(agent, owner, &next_css)?;
        let _ = super::cssom::style_element_sheet(agent, owner, &next_css, "");
        return Ok(Value::UNDEFINED);
    }
    Err(exception(
        agent,
        "NotAllowedError",
        "deleteRule requires a modifiable CSSStyleSheet",
    ))
}

fn adopted_root_key(agent: &mut Agent, receiver: Value) -> JsResult<Option<NodeId>> {
    read_node(agent, receiver, |agent, _, doc, id, node| {
        if matches!(node.kind(), NodeKind::Document) {
            return with_page(agent, |agent, page| {
                if id.document() == page.main {
                    Ok(None)
                } else {
                    agent.type_error(
                        "adoptedStyleSheets only supported on main Document or ShadowRoot",
                    )
                }
            });
        }
        if node.shadow_host().is_some() {
            return with_page(agent, |agent, page| {
                if id.document() == page.main && doc.node(id).is_ok() {
                    Ok(Some(id))
                } else {
                    agent.type_error("expected a main-document ShadowRoot")
                }
            });
        }
        agent.type_error("expected Document or ShadowRoot receiver")
    })
}

fn adopted_style_sheets(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let key = adopted_root_key(agent, receiver)?;
    if let Some(val) = with_page(agent, |agent, page| {
        Ok(page
            .compat
            .adopted_by_root
            .borrow()
            .get(&key)
            .and_then(|root| agent.rooted(*root)))
    })? {
        return Ok(val);
    }
    let arr = array_from_values(agent, &[])?;
    let root = agent.root(arr)?;
    with_page(agent, |_, page| {
        page.compat.adopted_by_root.borrow_mut().insert(key, root);
        Ok(())
    })?;
    Ok(arr)
}

fn set_adopted_style_sheets(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let key = adopted_root_key(agent, receiver)?;
    let arg = required_arg(agent, args, 0)?;
    let Some(list_obj) = arg.as_object() else {
        return agent.type_error("adoptedStyleSheets must be an array");
    };
    let len_key = agent.heap.key("length")?;
    let len_val = agent.get(list_obj, len_key)?;
    let len = to_len(agent, len_val)?;
    let mut validated = Vec::with_capacity(len);
    for i in 0..len {
        let item = agent.get(list_obj, PropertyKey::Index(i as u32))?;
        if constructed_sheet_data(agent, item)?.is_none() {
            return Err(exception(
                agent,
                "NotAllowedError",
                "adoptedStyleSheets entries must be constructed CSSStyleSheet objects",
            ));
        }
        validated.push(item);
    }
    let arr = array_from_values(agent, &validated)?;
    let root = agent.root(arr)?;
    let prev = with_page(agent, |_, page| {
        Ok(page.compat.adopted_by_root.borrow_mut().insert(key, root))
    })?;
    if let Some(old_root) = prev {
        agent.unroot(old_root);
    }
    Ok(Value::UNDEFINED)
}

/// Collect active `adoptedStyleSheets` CSS texts for the main document (`None`)
/// and each shadow root (`Some(shadow_root_node_id)`).
pub(super) fn adopted_stylesheets(agent: &mut Agent) -> Vec<(Option<NodeId>, String)> {
    let Ok(pairs) = with_page(agent, |agent, page| {
        let mut out = Vec::new();
        let entries: Vec<(Option<NodeId>, HostRoot)> = page
            .compat
            .adopted_by_root
            .borrow()
            .iter()
            .map(|(&k, &r)| (k, r))
            .collect();
        for (target, root) in entries {
            if let Some(sr_id) = target {
                let connected = page
                    .read(agent, page.main, |_, doc| Ok(doc.node(sr_id).is_ok()))
                    .unwrap_or(false);
                if !connected {
                    continue;
                }
            }
            let Some(arr_val) = agent.rooted(root) else {
                continue;
            };
            let Some(arr_obj) = arr_val.as_object() else {
                continue;
            };
            let len_key = agent.heap.key("length")?;
            let len_val = agent.get(arr_obj, len_key)?;
            let len = to_len(agent, len_val)?;
            let mut css = String::new();
            for i in 0..len {
                let sheet_val = agent.get(arr_obj, PropertyKey::Index(i as u32))?;
                let v = agent.weak_map_get(page.compat.constructed_sheets, sheet_val);
                let Some(data) = PrivateArray::from_value(v) else {
                    continue;
                };
                if data.get(agent, SHEET_DISABLED)? == Value::boolean(true) {
                    continue;
                }
                let css_val = data.get(agent, SHEET_CSS_TEXT)?;
                let text = js_to_string(agent, css_val)?;
                if !text.is_empty() {
                    css.push_str(&text);
                    css.push('\n');
                }
            }
            if !css.is_empty() {
                out.push((target, css));
            }
        }
        Ok(out)
    }) else {
        return Vec::new();
    };
    pairs
}

// ============================================================================
// 3. HTMLScriptElement, HTMLStyleElement.sheet, HTMLLinkElement.sheet
// ============================================================================

const SCRIPT_STR_ATTRS: [(&str, &str); 7] = [
    ("src", "src"),
    ("type", "type"),
    ("crossOrigin", "crossorigin"),
    ("integrity", "integrity"),
    ("referrerPolicy", "referrerpolicy"),
    ("charset", "charset"),
    ("nonce", "nonce"),
];

const SCRIPT_BOOL_ATTRS: [(&str, &str); 3] = [
    ("async", "async"),
    ("defer", "defer"),
    ("noModule", "nomodule"),
];

fn install_script_and_style_elements(agent: &mut Agent) -> JsResult<()> {
    let script = prototype(agent, "HTMLScriptElement")?;
    for (idx, &(idl, _)) in SCRIPT_STR_ATTRS.iter().enumerate() {
        let (get, set): (NativeFn, NativeFn) = match idx {
            0 => (script_get_str::<0>, script_set_str::<0>),
            1 => (script_get_str::<1>, script_set_str::<1>),
            2 => (script_get_str::<2>, script_set_str::<2>),
            3 => (script_get_str::<3>, script_set_str::<3>),
            4 => (script_get_str::<4>, script_set_str::<4>),
            5 => (script_get_str::<5>, script_set_str::<5>),
            _ => (script_get_str::<6>, script_set_str::<6>),
        };
        define_accessor(agent, script, idl, get, Some(set))?;
    }
    for (idx, &(idl, _)) in SCRIPT_BOOL_ATTRS.iter().enumerate() {
        let (get, set): (NativeFn, NativeFn) = match idx {
            0 => (script_get_bool::<0>, script_set_bool::<0>),
            1 => (script_get_bool::<1>, script_set_bool::<1>),
            _ => (script_get_bool::<2>, script_set_bool::<2>),
        };
        define_accessor(agent, script, idl, get, Some(set))?;
    }
    define_accessor(
        agent,
        script,
        "text",
        script_get_text,
        Some(script_set_text),
    )?;

    let style = prototype(agent, "HTMLStyleElement")?;
    define_accessor(agent, style, "sheet", style_el_sheet, None)?;
    define_accessor(agent, style, "disabled", el_disabled, Some(el_set_disabled))?;

    let link = prototype(agent, "HTMLLinkElement")?;
    define_accessor(agent, link, "sheet", link_el_sheet, None)?;
    define_accessor(agent, link, "disabled", el_disabled, Some(el_set_disabled))?;
    Ok(())
}

fn require_html_tag(agent: &mut Agent, this: Value, expected: &str) -> JsResult<NodeId> {
    let id = node_of(agent, this)?;
    let ok = read_doc(agent, id, |d| match d.node(id).map(|n| n.kind()) {
        Ok(NodeKind::Element(e)) => {
            e.name().namespace() == Some(HTML_NAMESPACE) && e.name().local() == expected
        }
        _ => false,
    })?;
    if !ok {
        return agent.type_error(&format!("expected HTML <{expected}> element"));
    }
    Ok(id)
}

fn script_get_str<const N: usize>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_html_tag(agent, this, "script")?;
    let attr = SCRIPT_STR_ATTRS[N].1;
    let val = read_node(agent, this, |_, _, _, _, node| match node.kind() {
        NodeKind::Element(e) => Ok(element_attr(e, attr)),
        _ => Ok(None),
    })?;
    match val {
        Some(v) => agent.string(&v),
        None if attr == "crossorigin" => Ok(Value::NULL),
        None => agent.string(""),
    }
}

fn script_set_str<const N: usize>(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let id = require_html_tag(agent, this, "script")?;
    let attr = SCRIPT_STR_ATTRS[N].1;
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    let remove = attr == "crossorigin" && raw.is_nullish();
    let dom_val = if remove {
        None
    } else {
        Some(to_dom_string(agent, raw, DomStringConversion::Default)?)
    };
    with_mut_tree(agent, this, |agent, document, _, node_id| {
        let res = match dom_val {
            Some(v) => {
                let q = QualifiedName::from_parsed(None, None, attr)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                document.set_attribute(node_id, q, v).map(|_| ())
            }
            None => document.remove_attribute(node_id, None, attr).map(|_| ()),
        };
        res.map_err(|e| dom_exception::from_dom_error(agent, e))
    })?;
    if attr == "src" {
        maybe_activate_nodes(agent, &[id])?;
    }
    Ok(Value::UNDEFINED)
}

fn script_get_bool<const N: usize>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_html_tag(agent, this, "script")?;
    let attr = SCRIPT_BOOL_ATTRS[N].1;
    let present = read_node(agent, this, |_, _, _, _, node| match node.kind() {
        NodeKind::Element(e) => Ok(e
            .attributes()
            .iter()
            .any(|a| a.name().namespace().is_none() && a.name().local() == attr)),
        _ => Ok(false),
    })?;
    Ok(Value::boolean(present))
}

fn script_set_bool<const N: usize>(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    require_html_tag(agent, this, "script")?;
    let attr = SCRIPT_BOOL_ATTRS[N].1;
    let on = args.first().is_some_and(|&v| agent.to_boolean(v));
    with_mut_tree(agent, this, |agent, document, _, id| {
        let res = if on {
            let q = QualifiedName::from_parsed(None, None, attr)
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            document
                .set_attribute(id, q, DomString::default())
                .map(|_| ())
        } else {
            document.remove_attribute(id, None, attr).map(|_| ())
        };
        res.map_err(|e| dom_exception::from_dom_error(agent, e))
    })?;
    Ok(Value::UNDEFINED)
}

fn script_get_text(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_html_tag(agent, this, "script")?;
    let s = read_node(agent, this, |_, _, document, id, _| {
        let mut units = Vec::new();
        if let Ok(children) = document.children(id) {
            for cid in children {
                if let Ok(NodeKind::Text(t)) = document.node(cid).map(|n| n.kind()) {
                    units.extend_from_slice(t.as_units());
                }
            }
        }
        Ok(String::from_utf16_lossy(&units))
    })?;
    agent.string(&s)
}

fn script_set_text(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let id = require_html_tag(agent, this, "script")?;
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let dom_val = to_dom_string(agent, val, DomStringConversion::LegacyNullToEmptyString)?;
    with_mut_tree(agent, this, |agent, document, _, node_id| {
        document
            .replace_children_with_text(node_id, dom_val)
            .map_err(|e| dom_exception::from_dom_error(agent, e))
    })?;
    maybe_activate_nodes(agent, &[id])?;
    Ok(Value::UNDEFINED)
}

fn style_el_sheet(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = require_html_tag(agent, this, "style")?;
    let info = read_doc(agent, id, |d| {
        if !events::connected(d, id) {
            return None;
        }
        let media = match d.node(id).ok().map(|n| n.kind()) {
            Some(NodeKind::Element(el)) => element_attr(el, "media").unwrap_or_default(),
            _ => String::new(),
        };
        let mut units = Vec::new();
        if let Ok(children) = d.children(id) {
            for cid in children {
                if let Ok(NodeKind::Text(t)) = d.node(cid).map(|n| n.kind()) {
                    units.extend_from_slice(t.as_units());
                }
            }
        }
        Some((String::from_utf16_lossy(&units), media))
    })?;
    match info {
        Some((text, media)) => super::cssom::style_element_sheet(agent, this, &text, &media),
        None => Ok(Value::NULL),
    }
}

fn link_el_sheet(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = require_html_tag(agent, this, "link")?;
    let is_sheet = read_doc(agent, id, |d| {
        if !events::connected(d, id) {
            return None;
        }
        let NodeKind::Element(el) = d.node(id).ok()?.kind() else {
            return None;
        };
        let rel = element_attr(el, "rel")?;
        if !rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
        {
            return None;
        }
        Some(element_attr(el, "media").unwrap_or_default())
    })?;
    let Some(media_text) = is_sheet else {
        return Ok(Value::NULL);
    };
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = agent.weak_map_get(page.compat.link_sheets, this);
        Ok(v.as_object().map(|_| v))
    })? {
        return Ok(cached);
    }
    let proto = prototype(agent, "CSSStyleSheet")?;
    let sheet_obj = Value::object(agent.new_object_with(Some(proto))?);
    with_root(agent, sheet_obj, |agent| {
        let rules = super::cssom::sheet_rules_from_css(agent, sheet_obj, "")?;
        let media = super::cssom::sheet_media_list(agent, &media_text)?;
        let empty = agent.string("")?;
        super::cssom::register_sheet_slots(agent, sheet_obj, this, media, rules, empty)?;
        with_page(agent, |agent, page| {
            agent.weak_map_set(page.compat.link_sheets, this, sheet_obj)
        })?;
        Ok(sheet_obj)
    })
}

fn el_disabled(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let id = node_of(agent, this)?;
    let on = read_doc(agent, id, |d| match d.node(id).map(|n| n.kind()) {
        Ok(NodeKind::Element(el)) => element_attr(el, "disabled").is_some(),
        _ => false,
    })?;
    Ok(Value::boolean(on))
}

fn el_set_disabled(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    node_of(agent, this)?;
    let on = args.first().is_some_and(|&v| agent.to_boolean(v));
    with_mut_tree(agent, this, |agent, document, _, id| {
        let res = if on {
            let q = QualifiedName::from_parsed(None, None, "disabled")
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            document
                .set_attribute(id, q, DomString::default())
                .map(|_| ())
        } else {
            document.remove_attribute(id, None, "disabled").map(|_| ())
        };
        res.map_err(|e| dom_exception::from_dom_error(agent, e))
    })?;
    Ok(Value::UNDEFINED)
}

// ============================================================================
// 4. Element & HTMLElement Box Metrics, Rects, innerText, dataset, insertAdjacent
// ============================================================================

fn install_element_extensions(agent: &mut Agent) -> JsResult<()> {
    let el = prototype(agent, "Element")?;
    define_accessor(agent, el, "clientWidth", client_width, None)?;
    define_accessor(agent, el, "clientHeight", client_height, None)?;
    define_accessor(agent, el, "clientTop", client_top, None)?;
    define_accessor(agent, el, "clientLeft", client_left, None)?;
    define_accessor(agent, el, "scrollWidth", scroll_width, None)?;
    define_accessor(agent, el, "scrollHeight", scroll_height, None)?;
    define_method(agent, el, "getClientRects", get_client_rects, 0)?;
    define_method(
        agent,
        el,
        "insertAdjacentElement",
        insert_adjacent_element,
        2,
    )?;
    define_method(agent, el, "insertAdjacentText", insert_adjacent_text, 2)?;

    install_interface(
        agent,
        "DOMRectList",
        None,
        illegal_constructor,
        0,
        &[("length", "get length", dom_rect_list_length)],
        |agent, proto| define_method(agent, proto, "item", dom_rect_list_item, 1),
    )?;
    Ok(())
}

fn install_html_element_extensions(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        "DOMStringMap",
        None,
        illegal_constructor,
        0,
        &[],
        |_, _| Ok(()),
    )?;

    let html = prototype(agent, "HTMLElement")?;
    define_accessor(agent, html, "offsetHeight", offset_height, None)?;
    define_accessor(agent, html, "offsetTop", offset_top, None)?;
    define_accessor(agent, html, "offsetLeft", offset_left, None)?;
    define_accessor(agent, html, "offsetParent", offset_parent, None)?;
    define_accessor(agent, html, "dataset", dataset_getter, None)?;
    define_accessor(agent, html, "innerText", inner_text, Some(set_inner_text))?;
    Ok(())
}

fn install_svg_interfaces(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        "SVGElement",
        Some("Element"),
        illegal_constructor,
        0,
        &[
            ("ownerSVGElement", "get ownerSVGElement", svg_owner_element),
            (
                "viewportElement",
                "get viewportElement",
                svg_viewport_element,
            ),
            ("dataset", "get dataset", dataset_getter),
        ],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        "SVGSVGElement",
        Some("SVGElement"),
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "createSVGPoint", svg_create_point, 0),
    )?;
    for name in [
        "SVGAElement",
        "SVGPathElement",
        "SVGGElement",
        "SVGRectElement",
        "SVGCircleElement",
        "SVGLineElement",
        "SVGPolygonElement",
        "SVGPolylineElement",
        "SVGEllipseElement",
        "SVGTextElement",
        "SVGTSpanElement",
        "SVGDefsElement",
        "SVGUseElement",
        "SVGSymbolElement",
        "SVGImageElement",
        "SVGClipPathElement",
        "SVGMaskElement",
        "SVGLinearGradientElement",
        "SVGRadialGradientElement",
        "SVGStopElement",
        "SVGFilterElement",
        "SVGForeignObjectElement",
        "SVGTitleElement",
        "SVGDescElement",
        "SVGMetadataElement",
    ] {
        install_interface(
            agent,
            name,
            Some("SVGElement"),
            illegal_constructor,
            0,
            &[],
            |_, _| Ok(()),
        )?;
    }
    Ok(())
}

fn read_metrics(agent: &mut Agent, receiver: Value, html_only: bool) -> JsResult<ElementMetrics> {
    read_layout(
        agent,
        receiver,
        html_only,
        ElementMetrics::default(),
        |t, id| t.element_metrics(id),
    )
}

fn client_width(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, false)?.client[2],
    )))
}
fn client_height(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, false)?.client[3],
    )))
}
fn client_left(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, false)?.client[0],
    )))
}
fn client_top(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, false)?.client[1],
    )))
}
fn scroll_width(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, false)?.scroll[0],
    )))
}
fn scroll_height(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, false)?.scroll[1],
    )))
}
fn offset_height(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, true)?.offset[3],
    )))
}
fn offset_left(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, true)?.offset[0],
    )))
}
fn offset_top(agent: &mut Agent, r: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(f64::from(
        read_metrics(agent, r, true)?.offset[1],
    )))
}

fn offset_parent(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let self_id = node_of(agent, receiver)?;
    let (ancestors, self_local) = read_doc(agent, self_id, |d| {
        let NodeKind::Element(e) = d.node(self_id).ok()?.kind() else {
            return None;
        };
        if e.name().namespace() != Some(HTML_NAMESPACE) {
            return None;
        }
        let local = e.name().local().to_owned();
        let mut chain = Vec::new();
        let mut cur = d.node(self_id).ok().and_then(|n| n.parent());
        while let Some(id) = cur {
            if let Ok(NodeKind::Element(anc)) = d.node(id).map(|n| n.kind()) {
                let anc_local = anc.name().local().to_owned();
                chain.push((id, anc_local));
            }
            cur = d.node(id).ok().and_then(|n| n.parent());
        }
        Some((chain, local))
    })?
    .ok_or_else(|| agent.throw(ErrorKind::TypeError, "expected an HTMLElement"))?;
    if matches!(self_local.as_str(), "body" | "html") {
        return Ok(Value::NULL);
    }
    let parent_id = with_page(agent, |_, page| {
        if self_id.document() != page.main {
            return Ok(None);
        }
        if let Ok(style) = page.tree.computed_style(self_id) {
            if style.get("display") == Some("none") || style.get("position") == Some("fixed") {
                return Ok(None);
            }
        }
        for (anc_id, anc_local) in &ancestors {
            if let Ok(style) = page.tree.computed_style(*anc_id) {
                if style.get("position").is_some_and(|p| p != "static") {
                    return Ok(Some(*anc_id));
                }
            }
            if anc_local == "body" || matches!(anc_local.as_str(), "td" | "th" | "table") {
                return Ok(Some(*anc_id));
            }
        }
        Ok(None)
    })?;
    match parent_id {
        Some(id) => wrap_node(agent, id),
        None => Ok(Value::NULL),
    }
}

fn dom_rect_list_length(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected DOMRectList");
    };
    if !agent.has_indexed_brand(obj, "DOMRectList") {
        return agent.type_error("expected DOMRectList");
    }
    Ok(Value::number(f64::from(agent.indexed_host_len(obj)?)))
}

fn dom_rect_list_item(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected DOMRectList");
    };
    if !agent.has_indexed_brand(obj, "DOMRectList") {
        return agent.type_error("expected DOMRectList");
    }
    let idx = agent.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    if !idx.is_finite() || idx < 0.0 || idx >= f64::from(u32::MAX) {
        return Ok(Value::NULL);
    }
    let val = agent.indexed_host_item(obj, idx.trunc() as u32)?;
    Ok(val.unwrap_or(Value::NULL))
}

fn get_client_rects(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let rect = read_layout(agent, receiver, false, [0.0; 4], |t, id| t.client_rect(id))?;
    let proto = prototype(agent, "DOMRectList")?;
    let items: Box<[Value]> = if rect[2] > 0.0 || rect[3] > 0.0 || rect[0] != 0.0 || rect[1] != 0.0
    {
        vec![dom_rect::new_readonly(agent, rect)?].into_boxed_slice()
    } else {
        Vec::new().into_boxed_slice()
    };
    Ok(Value::object(agent.new_indexed_snapshot(
        "DOMRectList",
        proto,
        items,
    )?))
}

fn adjacent_method(agent: &mut Agent, position: Value) -> JsResult<&'static str> {
    let pos = to_dom_string(agent, position, DomStringConversion::Default)?;
    let lower = String::from_utf16_lossy(pos.as_units()).to_ascii_lowercase();
    match lower.as_str() {
        "beforebegin" => Ok("before"),
        "afterbegin" => Ok("prepend"),
        "beforeend" => Ok("append"),
        "afterend" => Ok("after"),
        _ => Err(exception(
            agent,
            "SyntaxError",
            "the position must be beforebegin, afterbegin, beforeend or afterend",
        )),
    }
}

fn insert_adjacent_element(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    node_of(agent, receiver)?;
    let arg0 = required_arg(agent, args, 0)?;
    let method = adjacent_method(agent, arg0)?;
    let elem = required_arg(agent, args, 1)?;
    let id = node_of(agent, elem)?;
    let is_el = read_doc(agent, id, |d| {
        matches!(d.node(id).map(|n| n.kind()), Ok(NodeKind::Element(_)))
    })?;
    if !is_el {
        return agent.type_error("argument 2 is not an Element");
    }
    if matches!(method, "before" | "after") {
        let target_id = node_of(agent, receiver)?;
        let has_parent = read_doc(agent, target_id, |d| {
            d.node(target_id).ok().and_then(|n| n.parent()).is_some()
        })?;
        if !has_parent {
            return Ok(Value::NULL);
        }
    }
    call_method(agent, receiver, method, &[elem])?;
    Ok(elem)
}

fn insert_adjacent_text(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    let target_id = node_of(agent, receiver)?;
    let arg0 = required_arg(agent, args, 0)?;
    let arg1 = required_arg(agent, args, 1)?;
    let method = adjacent_method(agent, arg0)?;
    let data = to_dom_string(agent, arg1, DomStringConversion::Default)?;
    if matches!(method, "before" | "after") {
        let has_parent = read_doc(agent, target_id, |d| {
            d.node(target_id).ok().and_then(|n| n.parent()).is_some()
        })?;
        if !has_parent {
            return Ok(Value::UNDEFINED);
        }
    }
    let text_node = with_mut_tree(agent, receiver, |agent, document, wrappers, _| {
        let text_id = document
            .create_text(data)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        wrap(wrappers, agent, document, text_id)
    })?;
    with_root(agent, text_node, |agent| {
        call_method(agent, receiver, method, &[text_node])
    })?;
    Ok(Value::UNDEFINED)
}

// ---- innerText --------------------------------------------------------------

fn collect_inner_text(
    document: &Document,
    node: NodeId,
    out: &mut String,
    at_line_start: &mut bool,
) {
    let Ok(n) = document.node(node) else {
        return;
    };
    match n.kind() {
        NodeKind::Text(data) => {
            let text = String::from_utf16_lossy(data.as_units());
            for ch in text.chars() {
                if ch.is_ascii_whitespace() {
                    if !*at_line_start && !out.ends_with(' ') && !out.ends_with('\n') {
                        out.push(' ');
                    }
                } else {
                    out.push(ch);
                    *at_line_start = false;
                }
            }
        }
        NodeKind::Element(el) => {
            let html = el.name().namespace() == Some(HTML_NAMESPACE);
            let local = el.name().local();
            if html
                && (matches!(local, "script" | "style" | "noscript" | "template")
                    || el
                        .attributes()
                        .iter()
                        .any(|a| a.name().namespace().is_none() && a.name().local() == "hidden"))
            {
                return;
            }
            if html && local == "br" {
                out.push('\n');
                *at_line_start = true;
                return;
            }
            let block = html
                && matches!(
                    local,
                    "address"
                        | "article"
                        | "aside"
                        | "blockquote"
                        | "dd"
                        | "div"
                        | "dl"
                        | "dt"
                        | "fieldset"
                        | "figcaption"
                        | "figure"
                        | "footer"
                        | "form"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "header"
                        | "hgroup"
                        | "hr"
                        | "li"
                        | "main"
                        | "nav"
                        | "ol"
                        | "p"
                        | "pre"
                        | "section"
                        | "table"
                        | "tr"
                        | "ul"
                );
            if block && !*at_line_start {
                if out.ends_with(' ') {
                    out.pop();
                }
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                *at_line_start = true;
            }
            if let Ok(children) = document.children(node) {
                for child in children {
                    collect_inner_text(document, child, out, at_line_start);
                }
            }
            if block && !*at_line_start {
                if out.ends_with(' ') {
                    out.pop();
                }
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                *at_line_start = true;
            }
        }
        _ => {}
    }
}

fn inner_text(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let text = read_node(agent, receiver, |agent, _, document, id, node| {
        if !matches!(node.kind(), NodeKind::Element(_)) {
            return agent.type_error("expected an Element receiver");
        }
        let mut out = String::new();
        let mut at_line_start = true;
        if let Ok(children) = document.children(id) {
            for child in children {
                agent.check_native_work()?;
                collect_inner_text(document, child, &mut out, &mut at_line_start);
            }
        }
        while out.ends_with('\n') || out.ends_with(' ') {
            out.pop();
        }
        Ok(out)
    })?;
    agent.string(&text)
}

fn set_inner_text(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    node_of(agent, receiver)?;
    let arg = required_arg(agent, args, 0)?;
    let text = to_dom_string(agent, arg, DomStringConversion::LegacyNullToEmptyString)?;
    let raw = String::from_utf16_lossy(text.as_units());
    let fragment = with_mut_tree(agent, receiver, |agent, document, wrappers, _| {
        let frag = document
            .create_document_fragment()
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
        let segments: Vec<&str> = normalized.split('\n').collect();
        for (idx, seg) in segments.iter().enumerate() {
            if !seg.is_empty() {
                let t = document
                    .create_text(DomString::from(*seg))
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                document
                    .append_child(frag, t)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            }
            if idx + 1 < segments.len() {
                let br_name = QualifiedName::from_parsed(Some(HTML_NAMESPACE), None, "br")
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                let br = document
                    .create_element(br_name)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                document
                    .append_child(frag, br)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            }
        }
        wrap(wrappers, agent, document, frag)
    })?;
    with_root(agent, fragment, |agent| {
        call_method(agent, receiver, "replaceChildren", &[fragment])?;
        Ok(())
    })?;
    Ok(Value::UNDEFINED)
}

// ---- dataset (`DOMStringMap` Proxy) ----------------------------------------

fn attr_to_dataset_prop(local: &str) -> Option<String> {
    let rest = local.strip_prefix("data-")?;
    let mut out = String::with_capacity(rest.len());
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_lowercase() {
            out.push((bytes[i + 1] - 32) as char);
            i += 2;
        } else {
            let s = &rest[i..];
            let ch = s.chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Some(out)
}

fn dataset_prop_to_attr(prop: &str) -> Result<String, &'static str> {
    let bytes = prop.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_lowercase() {
            return Err("invalid dataset property name");
        }
    }
    let mut attr = String::with_capacity(5 + prop.len());
    attr.push_str("data-");
    for ch in prop.chars() {
        if ch.is_ascii_uppercase() {
            attr.push('-');
            attr.push(ch.to_ascii_lowercase());
        } else {
            attr.push(ch);
        }
    }
    Ok(attr)
}

fn dataset_element(agent: &mut Agent, target: Value) -> JsResult<Value> {
    let el = with_page(agent, |agent, page| {
        Ok(agent.weak_map_get(page.compat.datasets_by_target, target))
    })?;
    if el.as_object().is_none() {
        return agent.type_error("invalid DOMStringMap target");
    }
    Ok(el)
}

fn dataset_trap_get(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = required_arg(agent, args, 0)?;
    let prop = required_arg(agent, args, 1)?;
    if let Kind::Symbol(sym) = prop.kind() {
        if let Some(obj) = target.as_object() {
            return agent.get(obj, PropertyKey::Symbol(sym));
        }
        return Ok(Value::UNDEFINED);
    }
    let el = dataset_element(agent, target)?;
    let prop_str = js_to_string(agent, prop)?;
    let found = if let Ok(attr_name) = dataset_prop_to_attr(&prop_str) {
        read_node(agent, el, |_, _, _, _, node| {
            let NodeKind::Element(e) = node.kind() else {
                return Ok(None);
            };
            Ok(e.attributes()
                .iter()
                .find(|a| a.name().namespace().is_none() && a.name().local() == attr_name)
                .map(|a| a.value().clone()))
        })?
    } else {
        None
    };
    match found {
        Some(v) => from_dom_units(agent, v.as_units()),
        None => {
            if let Some(obj) = target.as_object() {
                let k = agent.heap.key(&prop_str)?;
                return agent.get(obj, k);
            }
            Ok(Value::UNDEFINED)
        }
    }
}

fn dataset_trap_has(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = required_arg(agent, args, 0)?;
    let prop = required_arg(agent, args, 1)?;
    if matches!(prop.kind(), Kind::Symbol(_)) {
        return Ok(Value::FALSE);
    }
    let el = dataset_element(agent, target)?;
    let prop_str = js_to_string(agent, prop)?;
    let Ok(attr_name) = dataset_prop_to_attr(&prop_str) else {
        return Ok(Value::FALSE);
    };
    let present = read_node(agent, el, |_, _, _, _, node| {
        let NodeKind::Element(e) = node.kind() else {
            return Ok(false);
        };
        Ok(e.attributes()
            .iter()
            .any(|a| a.name().namespace().is_none() && a.name().local() == attr_name))
    })?;
    Ok(Value::boolean(present))
}

fn dataset_trap_set(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = required_arg(agent, args, 0)?;
    let prop = required_arg(agent, args, 1)?;
    let val = required_arg(agent, args, 2)?;
    if matches!(prop.kind(), Kind::Symbol(_)) {
        return Ok(Value::FALSE);
    }
    let el = dataset_element(agent, target)?;
    let prop_str = js_to_string(agent, prop)?;
    let attr_name =
        dataset_prop_to_attr(&prop_str).map_err(|msg| exception(agent, "SyntaxError", msg))?;
    let dom_val = to_dom_string(agent, val, DomStringConversion::Default)?;
    with_mut_tree(agent, el, |agent, document, _, id| {
        let q = QualifiedName::from_parsed(None, None, &attr_name)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        document
            .set_attribute(id, q, dom_val)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        Ok(())
    })?;
    Ok(Value::TRUE)
}

fn dataset_trap_delete(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = required_arg(agent, args, 0)?;
    let prop = required_arg(agent, args, 1)?;
    if matches!(prop.kind(), Kind::Symbol(_)) {
        return Ok(Value::TRUE);
    }
    let el = dataset_element(agent, target)?;
    let prop_str = js_to_string(agent, prop)?;
    let Ok(attr_name) = dataset_prop_to_attr(&prop_str) else {
        return Ok(Value::TRUE);
    };
    with_mut_tree(agent, el, |agent, document, _, id| {
        document
            .remove_attribute(id, None, &attr_name)
            .map_err(|e| dom_exception::from_dom_error(agent, e))?;
        Ok(())
    })?;
    Ok(Value::TRUE)
}

fn dataset_trap_own_keys(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = required_arg(agent, args, 0)?;
    let el = dataset_element(agent, target)?;
    let names = read_node(agent, el, |_, _, _, _, node| {
        let NodeKind::Element(e) = node.kind() else {
            return Ok(Vec::new());
        };
        Ok(e.attributes()
            .iter()
            .filter(|a| a.name().namespace().is_none())
            .filter_map(|a| attr_to_dataset_prop(a.name().local()))
            .collect::<Vec<_>>())
    })?;
    let mut vals = Vec::with_capacity(names.len());
    for name in &names {
        vals.push(agent.string(name)?);
    }
    array_from_values(agent, &vals)
}

fn dataset_trap_desc(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = required_arg(agent, args, 0)?;
    let prop = required_arg(agent, args, 1)?;
    if matches!(prop.kind(), Kind::Symbol(_)) {
        return Ok(Value::UNDEFINED);
    }
    let el = dataset_element(agent, target)?;
    let prop_str = js_to_string(agent, prop)?;
    let Ok(attr_name) = dataset_prop_to_attr(&prop_str) else {
        return Ok(Value::UNDEFINED);
    };
    let found = read_node(agent, el, |_, _, _, _, node| {
        let NodeKind::Element(e) = node.kind() else {
            return Ok(None);
        };
        Ok(e.attributes()
            .iter()
            .find(|a| a.name().namespace().is_none() && a.name().local() == attr_name)
            .map(|a| a.value().clone()))
    })?;
    let Some(val_units) = found else {
        return Ok(Value::UNDEFINED);
    };
    let val = from_dom_units(agent, val_units.as_units())?;
    let desc = agent.new_object()?;
    for (k, v) in [
        ("value", val),
        ("writable", Value::TRUE),
        ("enumerable", Value::TRUE),
        ("configurable", Value::TRUE),
    ] {
        let key = agent.heap.key(k)?;
        agent.define_property_or_throw(desc, key, PropertyDescriptor::data(v))?;
    }
    Ok(Value::object(desc))
}

fn dataset_getter(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    read_node(agent, receiver, |agent, _, _, _, node| match node.kind() {
        NodeKind::Element(e)
            if matches!(e.name().namespace(), Some(HTML_NAMESPACE | SVG_NAMESPACE)) =>
        {
            Ok(())
        }
        _ => agent.type_error("expected an HTMLElement or SVGElement receiver"),
    })?;
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = agent.weak_map_get(page.compat.datasets_by_element, receiver);
        Ok(v.as_object().map(|_| v))
    })? {
        return Ok(cached);
    }
    let target_proto = prototype(agent, "DOMStringMap")?;
    let target = Value::object(agent.new_object_with(Some(target_proto))?);
    let handler = agent.new_object()?;
    let handler_val = Value::object(handler);
    with_root(agent, target, |agent| {
        with_root(agent, handler_val, |agent| {
            for (name, func, len) in [
                ("get", dataset_trap_get as NativeFn, 3),
                ("set", dataset_trap_set, 4),
                ("deleteProperty", dataset_trap_delete, 2),
                ("has", dataset_trap_has, 2),
                ("ownKeys", dataset_trap_own_keys, 1),
                ("getOwnPropertyDescriptor", dataset_trap_desc, 2),
            ] {
                define_method(agent, handler, name, func, len)?;
            }
            let proxy_ctor = with_page(agent, |agent, page| {
                page.compat.objects.get(agent, OBJ_PROXY_CTOR)
            })?;
            let Some(proxy_obj) = proxy_ctor.as_object() else {
                return agent.type_error("Proxy is unavailable");
            };
            with_page(agent, |agent, page| {
                agent.weak_map_set(page.compat.datasets_by_target, target, receiver)
            })?;
            let proxy = agent.construct_with(proxy_ctor, &[target, handler_val], proxy_obj)?;
            with_page(agent, |agent, page| {
                agent.weak_map_set(page.compat.datasets_by_element, receiver, proxy)
            })?;
            Ok(proxy)
        })
    })
}

fn svg_owner_element(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    let id = node_of(agent, receiver)?;
    let found = read_doc(agent, id, |d| {
        let mut cur = d.node(id).ok().and_then(|n| n.parent());
        while let Some(anc) = cur {
            if let Ok(NodeKind::Element(e)) = d.node(anc).map(|n| n.kind()) {
                if e.name().namespace() == Some(SVG_NAMESPACE) && e.name().local() == "svg" {
                    return Some(anc);
                }
            }
            cur = d.node(anc).ok().and_then(|n| n.parent());
        }
        None
    })?;
    match found {
        Some(owner) => wrap_node(agent, owner),
        None => Ok(Value::NULL),
    }
}

fn svg_viewport_element(agent: &mut Agent, receiver: Value, args: &[Value]) -> JsResult<Value> {
    svg_owner_element(agent, receiver, args)
}

fn svg_create_point(agent: &mut Agent, receiver: Value, _: &[Value]) -> JsResult<Value> {
    node_of(agent, receiver)?;
    let obj = agent.new_object()?;
    for name in ["x", "y"] {
        let k = agent.heap.key(name)?;
        agent.define_property_or_throw(obj, k, PropertyDescriptor::data(Value::number(0.0)))?;
    }
    Ok(Value::object(obj))
}

// ============================================================================
// 5. Window Dimensions, Screen, VisualViewport, TrustedTypes, Constructors
// ============================================================================

fn install_window_extensions(agent: &mut Agent) -> JsResult<()> {
    let win = prototype(agent, "Window")?;
    define_accessor(agent, win, "innerWidth", win_inner_width, None)?;
    define_accessor(agent, win, "innerHeight", win_inner_height, None)?;
    define_accessor(agent, win, "outerWidth", win_inner_width, None)?;
    define_accessor(agent, win, "outerHeight", win_inner_height, None)?;
    define_accessor(agent, win, "devicePixelRatio", win_dpr, None)?;
    define_accessor(agent, win, "screenX", zero_getter, None)?;
    define_accessor(agent, win, "screenY", zero_getter, None)?;
    define_accessor(agent, win, "screenLeft", zero_getter, None)?;
    define_accessor(agent, win, "screenTop", zero_getter, None)?;
    define_accessor(agent, win, "screen", win_screen, None)?;
    define_accessor(agent, win, "visualViewport", win_visual_viewport, None)?;
    define_accessor(agent, win, "trustedTypes", win_trusted_types, None)?;

    install_interface(
        agent,
        "Screen",
        None,
        illegal_constructor,
        0,
        &[
            ("width", "get width", screen_width),
            ("height", "get height", screen_height),
            ("availWidth", "get availWidth", screen_width),
            ("availHeight", "get availHeight", screen_height),
            ("colorDepth", "get colorDepth", depth_24),
            ("pixelDepth", "get pixelDepth", depth_24),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        "VisualViewport",
        Some("EventTarget"),
        illegal_constructor,
        0,
        &[
            ("width", "get width", vv_width),
            ("height", "get height", vv_height),
            ("offsetLeft", "get offsetLeft", zero_getter),
            ("offsetTop", "get offsetTop", zero_getter),
            ("pageLeft", "get pageLeft", vv_page_left),
            ("pageTop", "get pageTop", vv_page_top),
            ("scale", "get scale", one_getter),
        ],
        |_, _| Ok(()),
    )?;

    install_trusted_types(agent)?;

    let base_img_proto = prototype(agent, "HTMLImageElement")?;
    let img_proto = agent.new_object_with(Some(base_img_proto))?;
    agent.install_host_interface("Image", construct_image, 0, img_proto, |_, _| Ok(()))?;
    let base_opt_proto = prototype(agent, "HTMLOptionElement")?;
    let opt_proto = agent.new_object_with(Some(base_opt_proto))?;
    agent.install_host_interface("Option", construct_option, 0, opt_proto, |_, _| Ok(()))?;

    install_interface(
        agent,
        "XMLSerializer",
        None,
        construct_xml_serializer,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "serializeToString", serialize_to_string, 1),
    )?;

    install_interface(
        agent,
        "MediaMetadata",
        None,
        construct_media_metadata,
        0,
        &[],
        |_, _| Ok(()),
    )?;
    Ok(())
}

fn viewport_dims(agent: &mut Agent) -> JsResult<(f64, f64, f64)> {
    with_page(agent, |_, page| {
        let env = page.tree.media_environment();
        let w = if env.width > 0.0 { env.width } else { 1280.0 };
        let h = if env.height > 0.0 { env.height } else { 720.0 };
        let dpr = if env.resolution > 0.0 {
            env.resolution
        } else {
            1.0
        };
        Ok((w, h, dpr))
    })
}

fn win_inner_width(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(viewport_dims(agent)?.0))
}
fn win_inner_height(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(viewport_dims(agent)?.1))
}
fn win_dpr(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(viewport_dims(agent)?.2))
}
fn zero_getter(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(0.0))
}
fn one_getter(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(1.0))
}
fn depth_24(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(24.0))
}

fn screen_width(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(viewport_dims(agent)?.0.max(1280.0)))
}
fn screen_height(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(viewport_dims(agent)?.1.max(720.0)))
}

fn win_screen(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_SCREEN)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let proto = prototype(agent, "Screen")?;
    let screen = Value::object(agent.new_object_with(Some(proto))?);
    with_root(agent, screen, |agent| {
        let orientation = Value::object(agent.new_object()?);
        let o_obj = orientation.as_object().unwrap();
        let t_k = agent.heap.key("type")?;
        let t_v = agent.string("landscape-primary")?;
        agent.define_property_or_throw(o_obj, t_k, PropertyDescriptor::data(t_v))?;
        let a_k = agent.heap.key("angle")?;
        agent.define_property_or_throw(o_obj, a_k, PropertyDescriptor::data(Value::number(0.0)))?;
        define_method(agent, o_obj, "addEventListener", noop, 2)?;
        define_method(agent, o_obj, "removeEventListener", noop, 2)?;
        let ok = agent.heap.key("orientation")?;
        agent.define_property_or_throw(
            screen.as_object().unwrap(),
            ok,
            PropertyDescriptor::data(orientation),
        )?;
        with_page(agent, |agent, page| {
            page.compat.objects.set(agent, OBJ_SCREEN, screen)
        })?;
        Ok(screen)
    })
}

fn vv_width(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(viewport_dims(agent)?.0))
}
fn vv_height(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(viewport_dims(agent)?.1))
}
fn vv_page_left(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let x = with_page(agent, |_, page| Ok(page.tree.scroll_position(None).0))?;
    Ok(Value::number(x))
}
fn vv_page_top(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let y = with_page(agent, |_, page| Ok(page.tree.scroll_position(None).1))?;
    Ok(Value::number(y))
}

fn win_visual_viewport(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_VISUAL_VIEWPORT)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let proto = prototype(agent, "VisualViewport")?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    events::register_target(agent, obj)?;
    with_page(agent, |agent, page| {
        page.compat.objects.set(agent, OBJ_VISUAL_VIEWPORT, obj)
    })?;
    Ok(obj)
}

fn install_trusted_types(agent: &mut Agent) -> JsResult<()> {
    for name in ["TrustedHTML", "TrustedScript", "TrustedScriptURL"] {
        install_interface(
            agent,
            name,
            None,
            illegal_constructor,
            0,
            &[],
            |agent, proto| {
                define_method(agent, proto, "toString", tt_to_string, 0)?;
                define_method(agent, proto, "valueOf", tt_to_string, 0)?;
                define_method(agent, proto, "toJSON", tt_to_string, 0)
            },
        )?;
    }
    install_interface(
        agent,
        "TrustedTypePolicy",
        None,
        illegal_constructor,
        0,
        &[("name", "get name", tt_policy_name)],
        |agent, proto| {
            define_method(agent, proto, "createHTML", tt_create_html, 1)?;
            define_method(agent, proto, "createScript", tt_create_script, 1)?;
            define_method(agent, proto, "createScriptURL", tt_create_script_url, 1)
        },
    )?;
    install_interface(
        agent,
        "TrustedTypePolicyFactory",
        None,
        illegal_constructor,
        0,
        &[
            ("emptyHTML", "get emptyHTML", tt_empty_html),
            ("emptyScript", "get emptyScript", tt_empty_script),
            ("defaultPolicy", "get defaultPolicy", tt_default_policy),
        ],
        |agent, proto| {
            define_method(agent, proto, "createPolicy", tt_create_policy, 1)?;
            define_method(agent, proto, "isHTML", tt_is_html, 1)?;
            define_method(agent, proto, "isScript", tt_is_script, 1)?;
            define_method(agent, proto, "isScriptURL", tt_is_script_url, 1)?;
            define_method(agent, proto, "getAttributeType", tt_get_attribute_type, 2)?;
            define_method(agent, proto, "getPropertyType", tt_get_property_type, 2)
        },
    )
}

fn new_trusted_value(agent: &mut Agent, iface: &'static str, s: Value) -> JsResult<Value> {
    let proto = prototype(agent, iface)?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    with_root(agent, obj, |agent| {
        with_page(agent, |agent, page| {
            agent.weak_map_set(page.compat.tt_strings, obj, s)
        })?;
        Ok(obj)
    })
}

fn tt_to_string(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let val = with_page(agent, |agent, page| {
        Ok(agent.weak_map_get(page.compat.tt_strings, this))
    })?;
    if val.as_string().is_some() {
        Ok(val)
    } else {
        agent.type_error("expected a TrustedType object")
    }
}

fn has_tt_brand(agent: &mut Agent, val: Value, iface: &'static str) -> JsResult<bool> {
    let Some(obj) = val.as_object() else {
        return Ok(false);
    };
    let stored = with_page(agent, |agent, page| {
        Ok(agent.weak_map_get(page.compat.tt_strings, val))
    })?;
    if stored.as_string().is_none() {
        return Ok(false);
    }
    let expected = prototype(agent, iface)?;
    let mut cur = agent.get_prototype_of(obj)?;
    for _ in 0..8 {
        let Some(p) = cur else {
            return Ok(false);
        };
        if p == expected {
            return Ok(true);
        }
        cur = agent.get_prototype_of(p)?;
    }
    Ok(false)
}

fn tt_is_html(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(has_tt_brand(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        "TrustedHTML",
    )?))
}
fn tt_is_script(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(has_tt_brand(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        "TrustedScript",
    )?))
}
fn tt_is_script_url(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::boolean(has_tt_brand(
        agent,
        args.first().copied().unwrap_or(Value::UNDEFINED),
        "TrustedScriptURL",
    )?))
}

fn tt_empty_html(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_EMPTY_HTML)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let s = agent.string("")?;
    let val = new_trusted_value(agent, "TrustedHTML", s)?;
    with_page(agent, |agent, page| {
        page.compat.objects.set(agent, OBJ_EMPTY_HTML, val)
    })?;
    Ok(val)
}

fn tt_empty_script(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_EMPTY_SCRIPT)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let s = agent.string("")?;
    let val = new_trusted_value(agent, "TrustedScript", s)?;
    with_page(agent, |agent, page| {
        page.compat.objects.set(agent, OBJ_EMPTY_SCRIPT, val)
    })?;
    Ok(val)
}

fn tt_default_policy(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        page.compat.objects.get(agent, OBJ_TT_DEFAULT_POLICY)
    })
}

fn tt_create_policy(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let name = required_arg(agent, args, 0)?;
    let name_str = js_to_string(agent, name)?;
    let name_val = agent.string(&name_str)?;
    let mut create_html = Value::UNDEFINED;
    let mut create_script = Value::UNDEFINED;
    let mut create_script_url = Value::UNDEFINED;
    if let Some(opts) = args.get(1).and_then(|v| v.as_object()) {
        for (prop, slot) in [
            ("createHTML", &mut create_html),
            ("createScript", &mut create_script),
            ("createScriptURL", &mut create_script_url),
        ] {
            let k = agent.heap.key(prop)?;
            let v = agent.get(opts, k)?;
            if v != Value::UNDEFINED && !agent.is_callable(v) {
                return agent.type_error(&format!("{prop} is not a function"));
            }
            *slot = v;
        }
    }
    let proto = prototype(agent, "TrustedTypePolicy")?;
    let policy = Value::object(agent.new_object_with(Some(proto))?);
    with_root(agent, policy, |agent| {
        let rec = PrivateArray::new(
            agent,
            &[name_val, create_html, create_script, create_script_url],
        )?;
        with_page(agent, |agent, page| {
            agent.weak_map_set(page.compat.policy_records, policy, rec.value())?;
            if name_str == "default" {
                page.compat
                    .objects
                    .set(agent, OBJ_TT_DEFAULT_POLICY, policy)?;
            }
            Ok(())
        })?;
        Ok(policy)
    })
}

fn policy_record(agent: &mut Agent, this: Value) -> JsResult<PrivateArray> {
    let val = with_page(agent, |agent, page| {
        Ok(agent.weak_map_get(page.compat.policy_records, this))
    })?;
    PrivateArray::from_value(val)
        .ok_or_else(|| agent.throw(ErrorKind::TypeError, "expected TrustedTypePolicy"))
}

fn tt_policy_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let rec = policy_record(agent, this)?;
    rec.get(agent, POLICY_NAME)
}

fn run_policy_fn<const SLOT: u32>(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
    iface: &'static str,
) -> JsResult<Value> {
    let rec = policy_record(agent, this)?;
    let cb = rec.get(agent, SLOT)?;
    if cb == Value::UNDEFINED {
        return agent.type_error("policy callback is not implemented");
    }
    let input = required_arg(agent, args, 0)?;
    let s = js_to_string(agent, input)?;
    let input_str = agent.string(&s)?;
    let mut call_args = Vec::with_capacity(args.len().max(1));
    call_args.push(input_str);
    if args.len() > 1 {
        call_args.extend_from_slice(&args[1..]);
    }
    let res = agent.call(cb, Value::UNDEFINED, &call_args)?;
    let out = js_to_string(agent, res)?;
    let out_val = agent.string(&out)?;
    new_trusted_value(agent, iface, out_val)
}

fn tt_create_html(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    run_policy_fn::<POLICY_HTML>(agent, this, args, "TrustedHTML")
}
fn tt_create_script(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    run_policy_fn::<POLICY_SCRIPT>(agent, this, args, "TrustedScript")
}
fn tt_create_script_url(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    run_policy_fn::<POLICY_SCRIPT_URL>(agent, this, args, "TrustedScriptURL")
}

fn tt_get_attribute_type(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let arg0 = required_arg(agent, args, 0)?;
    let arg1 = required_arg(agent, args, 1)?;
    let tag = js_to_string(agent, arg0)?.to_ascii_lowercase();
    let attr = js_to_string(agent, arg1)?.to_ascii_lowercase();
    let ty = match (tag.as_str(), attr.as_str()) {
        ("iframe", "srcdoc") => Some("TrustedHTML"),
        ("script", "src") => Some("TrustedScriptURL"),
        (_, a) if a.starts_with("on") => Some("TrustedScript"),
        _ => None,
    };
    match ty {
        Some(t) => agent.string(t),
        None => Ok(Value::NULL),
    }
}

fn tt_get_property_type(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let arg0 = required_arg(agent, args, 0)?;
    let arg1 = required_arg(agent, args, 1)?;
    let _tag = js_to_string(agent, arg0)?;
    let prop = js_to_string(agent, arg1)?;
    let ty = match prop.as_str() {
        "innerHTML" | "outerHTML" => Some("TrustedHTML"),
        "src" => Some("TrustedScriptURL"),
        "text" | "textContent" | "innerText" => Some("TrustedScript"),
        _ => None,
    };
    match ty {
        Some(t) => agent.string(t),
        None => Ok(Value::NULL),
    }
}

fn win_trusted_types(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_TT_FACTORY)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let proto = prototype(agent, "TrustedTypePolicyFactory")?;
    let factory = Value::object(agent.new_object_with(Some(proto))?);
    with_page(agent, |agent, page| {
        page.compat.objects.set(agent, OBJ_TT_FACTORY, factory)
    })?;
    Ok(factory)
}

fn construct_image(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("Image constructor requires 'new'");
    }
    let w = args.first().copied().filter(|&v| v != Value::UNDEFINED);
    let h = args.get(1).copied().filter(|&v| v != Value::UNDEFINED);
    with_page(agent, |agent, page| {
        let Ok(mut wrappers) = page.wrappers.try_borrow_mut() else {
            return agent.type_error("DOM bindings are busy");
        };
        page.write(agent, page.main, |agent, document| {
            let name = QualifiedName::from_parsed(Some(HTML_NAMESPACE), None, "img")
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            let id = document
                .create_element(name)
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            if let Some(wv) = w {
                let n = agent.to_number(wv)?;
                let u = if n.is_finite() && n >= 0.0 {
                    (n.trunc() as u64).to_string()
                } else {
                    "0".to_owned()
                };
                let q = QualifiedName::from_parsed(None, None, "width").unwrap();
                document
                    .set_attribute(id, q, DomString::from(u.as_str()))
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            }
            if let Some(hv) = h {
                let n = agent.to_number(hv)?;
                let u = if n.is_finite() && n >= 0.0 {
                    (n.trunc() as u64).to_string()
                } else {
                    "0".to_owned()
                };
                let q = QualifiedName::from_parsed(None, None, "height").unwrap();
                document
                    .set_attribute(id, q, DomString::from(u.as_str()))
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            }
            wrap(&mut wrappers, agent, document, id)
        })
    })
}

fn construct_option(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if agent.new_target().is_none() {
        return agent.type_error("Option constructor requires 'new'");
    }
    let text = match args.first().copied() {
        None | Some(Value::UNDEFINED) => None,
        Some(v) => Some(to_dom_string(agent, v, DomStringConversion::Default)?),
    };
    let value = match args.get(1).copied() {
        None | Some(Value::UNDEFINED) => None,
        Some(v) => Some(to_dom_string(agent, v, DomStringConversion::Default)?),
    };
    let default_selected = args.get(2).is_some_and(|&v| agent.to_boolean(v));
    let selected = args.get(3).map(|&v| agent.to_boolean(v));
    let opt = with_page(agent, |agent, page| {
        let Ok(mut wrappers) = page.wrappers.try_borrow_mut() else {
            return agent.type_error("DOM bindings are busy");
        };
        page.write(agent, page.main, |agent, document| {
            let name = QualifiedName::from_parsed(Some(HTML_NAMESPACE), None, "option")
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            let id = document
                .create_element(name)
                .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            if let Some(t) = text {
                let tid = document
                    .create_text(t)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
                document
                    .append_child(id, tid)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            }
            if let Some(v) = value {
                let q = QualifiedName::from_parsed(None, None, "value").unwrap();
                document
                    .set_attribute(id, q, v)
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            }
            if default_selected {
                let q = QualifiedName::from_parsed(None, None, "selected").unwrap();
                document
                    .set_attribute(id, q, DomString::from(""))
                    .map_err(|e| dom_exception::from_dom_error(agent, e))?;
            }
            wrap(&mut wrappers, agent, document, id)
        })
    })?;
    if let Some(sel) = selected {
        let sk = agent.heap.key("selected")?;
        let _ = agent.set(opt.as_object().unwrap(), sk, Value::boolean(sel), true);
    }
    Ok(opt)
}

fn construct_xml_serializer(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("XMLSerializer requires 'new'");
    };
    let proto = agent.host_prototype_from_new_target("XMLSerializer", target)?;
    Ok(Value::object(agent.new_object_with(Some(proto))?))
}

fn serialize_to_string(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let node_val = required_arg(agent, args, 0)?;
    let _ = node_of(agent, node_val)?;
    let res = read_node(agent, node_val, |agent, _, document, id, node| {
        if matches!(node.kind(), NodeKind::Document) {
            document
                .serialize_children(id, SerializeOptions::default(), MAX_SERIALIZED)
                .map_err(|e| dom_exception::from_dom_error(agent, e))
        } else {
            document
                .serialize_node(id, SerializeOptions::default(), MAX_SERIALIZED)
                .map_err(|e| dom_exception::from_dom_error(agent, e))
        }
    })?;
    from_dom_units(agent, &res)
}

fn construct_media_metadata(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(target) = agent.new_target() else {
        return agent.type_error("MediaMetadata requires 'new'");
    };
    let proto = agent.host_prototype_from_new_target("MediaMetadata", target)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        let init = args.first().and_then(|v| v.as_object());
        for (k, default) in [("title", ""), ("artist", ""), ("album", "")] {
            let s = match init {
                Some(o) => {
                    let kk = agent.heap.key(k)?;
                    let v = agent.get(o, kk)?;
                    if v == Value::UNDEFINED {
                        agent.string(default)?
                    } else {
                        let s = js_to_string(agent, v)?;
                        agent.string(&s)?
                    }
                }
                None => agent.string(default)?,
            };
            let key = agent.heap.key(k)?;
            agent.define_property_or_throw(obj, key, PropertyDescriptor::data(s))?;
        }
        let ak = agent.heap.key("artwork")?;
        let arr = array_from_values(agent, &[])?;
        agent.define_property_or_throw(obj, ak, PropertyDescriptor::data(arr))?;
        Ok(val)
    })
}

// ============================================================================
// 6. Performance.timing & Navigator Extensions
// ============================================================================

fn install_performance_timing(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        "PerformanceTiming",
        None,
        illegal_constructor,
        0,
        &[
            ("navigationStart", "get navigationStart", timing_offset::<0>),
            ("unloadEventStart", "get unloadEventStart", zero_getter),
            ("unloadEventEnd", "get unloadEventEnd", zero_getter),
            ("redirectStart", "get redirectStart", zero_getter),
            ("redirectEnd", "get redirectEnd", zero_getter),
            ("fetchStart", "get fetchStart", timing_offset::<1>),
            (
                "domainLookupStart",
                "get domainLookupStart",
                timing_offset::<1>,
            ),
            ("domainLookupEnd", "get domainLookupEnd", timing_offset::<1>),
            ("connectStart", "get connectStart", timing_offset::<1>),
            ("connectEnd", "get connectEnd", timing_offset::<2>),
            (
                "secureConnectionStart",
                "get secureConnectionStart",
                timing_offset::<1>,
            ),
            ("requestStart", "get requestStart", timing_offset::<2>),
            ("responseStart", "get responseStart", timing_offset::<3>),
            ("responseEnd", "get responseEnd", timing_offset::<4>),
            ("domLoading", "get domLoading", timing_offset::<5>),
            ("domInteractive", "get domInteractive", timing_offset::<8>),
            (
                "domContentLoadedEventStart",
                "get domContentLoadedEventStart",
                timing_offset::<9>,
            ),
            (
                "domContentLoadedEventEnd",
                "get domContentLoadedEventEnd",
                timing_offset::<10>,
            ),
            ("domComplete", "get domComplete", timing_offset::<11>),
            ("loadEventStart", "get loadEventStart", timing_offset::<11>),
            ("loadEventEnd", "get loadEventEnd", timing_offset::<12>),
        ],
        |_, _| Ok(()),
    )?;
    let perf = prototype(agent, "Performance")?;
    define_accessor(agent, perf, "timing", performance_timing_getter, None)
}

fn timing_offset<const DELTA: u32>(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let base = with_page(agent, |_, page| Ok(page.compat.page_origin_ms.floor()))?;
    Ok(Value::number(base + f64::from(DELTA)))
}

fn performance_timing_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_TIMING)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let proto = prototype(agent, "PerformanceTiming")?;
    let obj = Value::object(agent.new_object_with(Some(proto))?);
    with_page(agent, |agent, page| {
        page.compat.objects.set(agent, OBJ_TIMING, obj)
    })?;
    Ok(obj)
}

fn install_navigator_extensions(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        "PermissionStatus",
        Some("EventTarget"),
        illegal_constructor,
        0,
        &[],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        "NetworkInformation",
        Some("EventTarget"),
        illegal_constructor,
        0,
        &[],
        |_, _| Ok(()),
    )?;
    install_interface(
        agent,
        "NavigatorUAData",
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(
                agent,
                proto,
                "getHighEntropyValues",
                ua_data_high_entropy,
                1,
            )?;
            define_method(agent, proto, "toJSON", ua_data_to_json, 0)
        },
    )?;

    let nav = prototype(agent, "Navigator")?;
    define_accessor(agent, nav, "permissions", nav_permissions, None)?;
    define_accessor(agent, nav, "mediaSession", nav_media_session, None)?;
    define_accessor(agent, nav, "connection", nav_connection, None)?;
    define_accessor(agent, nav, "userAgentData", nav_ua_data, None)?;
    define_accessor(agent, nav, "maxTouchPoints", zero_getter, None)?;
    Ok(())
}

fn require_navigator(agent: &mut Agent, this: Value) -> JsResult<()> {
    with_page(agent, |agent, page| {
        if this == page.navigator.0 {
            Ok(())
        } else {
            agent.type_error("expected a Navigator receiver")
        }
    })
}

fn nav_permissions(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_PERMISSIONS)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let obj = agent.new_object()?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        define_method(agent, obj, "query", permissions_query, 1)?;
        with_page(agent, |agent, page| {
            page.compat.objects.set(agent, OBJ_PERMISSIONS, val)
        })?;
        Ok(val)
    })
}

fn permissions_query(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    let name_str = if let Some(desc) = args.first().and_then(|v| v.as_object()) {
        let k = agent.heap.key("name")?;
        let v = agent.get(desc, k)?;
        if v == Value::UNDEFINED {
            String::new()
        } else {
            js_to_string(agent, v)?
        }
    } else {
        String::new()
    };
    let proto = prototype(agent, "PermissionStatus")?;
    let status = agent.new_object_with(Some(proto))?;
    let val = Value::object(status);
    with_root(agent, val, |agent| {
        events::register_target(agent, val)?;
        let st_k = agent.heap.key("state")?;
        let st_v = agent.string("prompt")?;
        agent.define_property_or_throw(status, st_k, PropertyDescriptor::data(st_v))?;
        let nm_k = agent.heap.key("name")?;
        let nm_v = agent.string(&name_str)?;
        agent.define_property_or_throw(status, nm_k, PropertyDescriptor::data(nm_v))?;
        let oc_k = agent.heap.key("onchange")?;
        agent.define_property_or_throw(status, oc_k, PropertyDescriptor::data(Value::NULL))?;
        agent.resolve_host_promise(promise, val)?;
        Ok(Value::object(promise))
    })
}

fn nav_media_session(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_MEDIA_SESSION)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let obj = agent.new_object()?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        let mk = agent.heap.key("metadata")?;
        agent.define_property_or_throw(obj, mk, PropertyDescriptor::data(Value::NULL))?;
        let pk = agent.heap.key("playbackState")?;
        let pv = agent.string("none")?;
        agent.define_property_or_throw(obj, pk, PropertyDescriptor::data(pv))?;
        define_method(agent, obj, "setActionHandler", noop, 2)?;
        define_method(agent, obj, "setPositionState", noop, 0)?;
        define_method(agent, obj, "setMicrophoneActive", noop, 1)?;
        define_method(agent, obj, "setCameraActive", noop, 1)?;
        with_page(agent, |agent, page| {
            page.compat.objects.set(agent, OBJ_MEDIA_SESSION, val)
        })?;
        Ok(val)
    })
}

fn nav_connection(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_CONNECTION)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let proto = prototype(agent, "NetworkInformation")?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        events::register_target(agent, val)?;
        for (k, v) in [
            ("effectiveType", agent.string("4g")?),
            ("downlink", Value::number(10.0)),
            ("rtt", Value::number(50.0)),
            ("saveData", Value::FALSE),
            ("type", agent.string("wifi")?),
        ] {
            let key = agent.heap.key(k)?;
            agent.define_property_or_throw(obj, key, PropertyDescriptor::data(v))?;
        }
        with_page(agent, |agent, page| {
            page.compat.objects.set(agent, OBJ_CONNECTION, val)
        })?;
        Ok(val)
    })
}

fn ua_platform_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    }
}

fn nav_ua_data(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    if let Some(cached) = with_page(agent, |agent, page| {
        let v = page.compat.objects.get(agent, OBJ_UA_DATA)?;
        Ok((v != Value::NULL).then_some(v))
    })? {
        return Ok(cached);
    }
    let proto = prototype(agent, "NavigatorUAData")?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    with_root(agent, val, |agent| {
        let mut brand_vals = Vec::new();
        for (brand, ver) in [("Chromium", "130"), ("Not?A_Brand", "99")] {
            let b = agent.new_object()?;
            let bk = agent.heap.key("brand")?;
            let bv = agent.string(brand)?;
            agent.define_property_or_throw(b, bk, PropertyDescriptor::data(bv))?;
            let vk = agent.heap.key("version")?;
            let vv = agent.string(ver)?;
            agent.define_property_or_throw(b, vk, PropertyDescriptor::data(vv))?;
            brand_vals.push(Value::object(b));
        }
        let brands = array_from_values(agent, &brand_vals)?;
        let bk = agent.heap.key("brands")?;
        agent.define_property_or_throw(obj, bk, PropertyDescriptor::data(brands))?;
        let mk = agent.heap.key("mobile")?;
        agent.define_property_or_throw(obj, mk, PropertyDescriptor::data(Value::FALSE))?;
        let pk = agent.heap.key("platform")?;
        let pv = agent.string(ua_platform_name())?;
        agent.define_property_or_throw(obj, pk, PropertyDescriptor::data(pv))?;
        with_page(agent, |agent, page| {
            page.compat.objects.set(agent, OBJ_UA_DATA, val)
        })?;
        Ok(val)
    })
}

fn ua_data_high_entropy(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    let out = agent.new_object()?;
    let val = Value::object(out);
    with_root(agent, val, |agent| {
        if let Some(this_obj) = this.as_object() {
            for k in ["brands", "mobile", "platform"] {
                let key = agent.heap.key(k)?;
                let v = agent.get(this_obj, key)?;
                agent.define_property_or_throw(out, key, PropertyDescriptor::data(v))?;
            }
        }
        for (k, s) in [
            ("architecture", "x86"),
            ("bitness", "64"),
            ("platformVersion", "6.8.0"),
            ("uaFullVersion", "130.0.0.0"),
        ] {
            let key = agent.heap.key(k)?;
            let sv = agent.string(s)?;
            agent.define_property_or_throw(out, key, PropertyDescriptor::data(sv))?;
        }
        agent.resolve_host_promise(promise, val)?;
        Ok(Value::object(promise))
    })
}

fn ua_data_to_json(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let out = agent.new_object()?;
    if let Some(this_obj) = this.as_object() {
        for k in ["brands", "mobile", "platform"] {
            let key = agent.heap.key(k)?;
            let v = agent.get(this_obj, key)?;
            agent.define_property_or_throw(out, key, PropertyDescriptor::data(v))?;
        }
    }
    Ok(Value::object(out))
}

fn noop(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::UNDEFINED)
}

fn js_to_string(agent: &mut Agent, value: Value) -> JsResult<String> {
    let id = agent.to_string(value)?;
    let units: Vec<u16> = agent.heap.string(id).units().collect();
    Ok(String::from_utf16_lossy(&units))
}

fn define_accessor(
    agent: &mut Agent,
    proto: ObjectId,
    name: &str,
    get: NativeFn,
    set: Option<NativeFn>,
) -> JsResult<()> {
    let getter = Value::object(agent.new_native_function(get, &format!("get {name}"), 0)?);
    let setter = match set {
        Some(set_fn) => {
            Value::object(agent.new_native_function(set_fn, &format!("set {name}"), 1)?)
        }
        None => Value::UNDEFINED,
    };
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        proto,
        key,
        PropertyDescriptor::accessor(getter, setter, true, true),
    )
}

// ============================================================================
// 7. Dynamic Script-Inserted <script> and <link rel="stylesheet"> Activation
// ============================================================================

/// Record a dynamically created HTML `<script>` element (`createElement`).
pub(super) fn register_created_script(agent: &mut Agent, value: Value) -> JsResult<()> {
    let Ok(id) = node_of(agent, value) else {
        return Ok(());
    };
    with_page(agent, |agent, page| {
        if page.compat.is_worker || id.document() != page.main {
            return Ok(());
        }
        let is_script = page.read(agent, id.document(), |_, d| {
            Ok(matches!(
                d.node(id).map(|n| n.kind()),
                Ok(NodeKind::Element(e))
                    if e.name().namespace() == Some(HTML_NAMESPACE)
                        && e.name().local() == "script"
            ))
        })?;
        if is_script {
            page.compat.created_scripts.borrow_mut().insert(id);
        }
        Ok(())
    })
}

fn element_attr(el: &Element, name: &str) -> Option<String> {
    el.attributes()
        .iter()
        .find(|a| a.name().namespace().is_none() && a.name().local() == name)
        .map(|a| String::from_utf16_lossy(a.value().as_units()))
}

fn is_executable_script_type(ty: Option<&str>) -> Option<bool> {
    let Some(t) = ty else {
        return Some(false);
    };
    let trimmed = t.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Some(false);
    }
    if trimmed == "module" {
        return Some(true);
    }
    let mime = trimmed.split(';').next().unwrap_or("").trim();
    if matches!(
        mime,
        "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "application/x-javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    ) {
        Some(false)
    } else {
        None
    }
}

/// Inspect `ids` after DOM insertion/attribute/text change and schedule any
/// ready script-inserted `<script>` or `<link rel="stylesheet">` elements.
pub(super) fn maybe_activate_nodes(agent: &mut Agent, ids: &[NodeId]) -> JsResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let (to_schedule, scheduler, task_fn) = with_page(agent, |agent, page| {
        if page.compat.is_worker || page.fetch.borrow().is_none() {
            return Ok((Vec::new(), None, Value::UNDEFINED));
        }
        let Some(scheduler) = page.scheduler.clone() else {
            return Ok((Vec::new(), None, Value::UNDEFINED));
        };
        let task_fn = page.compat.objects.get(agent, OBJ_DYNAMIC_TASK)?;
        let Some(doc) = page.tree.read() else {
            return Ok((Vec::new(), None, Value::UNDEFINED));
        };
        let mut created = page.compat.created_scripts.borrow_mut();
        let mut started = page.compat.started_scripts.borrow_mut();
        let mut links = page.compat.notified_links.borrow_mut();
        let mut ready: Vec<NodeId> = Vec::new();
        for &root_id in ids {
            if root_id.document() != page.main {
                continue;
            }
            let mut scan_root = root_id;
            if matches!(doc.node(root_id).map(|n| n.kind()), Ok(NodeKind::Text(_))) {
                if let Some(parent) = doc.node(root_id).ok().and_then(|n| n.parent()) {
                    scan_root = parent;
                }
            }
            if !events::connected(&doc, scan_root) {
                continue;
            }
            let Ok(walk) = doc.walk(scan_root) else {
                continue;
            };
            for (id, _) in walk {
                let Ok(NodeKind::Element(el)) = doc.node(id).map(|n| n.kind()) else {
                    continue;
                };
                if el.name().namespace() != Some(HTML_NAMESPACE) {
                    continue;
                }
                if el.name().local() == "script" && created.contains(&id) && !started.contains(&id)
                {
                    if is_executable_script_type(element_attr(el, "type").as_deref()).is_none() {
                        continue;
                    }
                    let has_src = element_attr(el, "src").is_some_and(|s| !s.trim().is_empty());
                    let has_text = doc.children(id).is_ok_and(|mut c| {
                        c.any(|cid| {
                            matches!(
                                doc.node(cid).map(|n| n.kind()),
                                Ok(NodeKind::Text(t)) if !t.as_units().is_empty()
                            )
                        })
                    });
                    if has_src || has_text {
                        created.remove(&id);
                        started.insert(id);
                        ready.push(id);
                    }
                } else if el.name().local() == "link" && !links.contains(&id) {
                    let rel_sheet = element_attr(el, "rel").is_some_and(|r| {
                        r.split_ascii_whitespace()
                            .any(|tok| tok.eq_ignore_ascii_case("stylesheet"))
                    });
                    let has_href = element_attr(el, "href").is_some_and(|h| !h.trim().is_empty());
                    if rel_sheet && has_href {
                        links.insert(id);
                        ready.push(id);
                    }
                }
            }
        }
        Ok((ready, Some(scheduler), task_fn))
    })?;
    let Some(scheduler) = scheduler else {
        return Ok(());
    };
    for id in to_schedule {
        let wrapper = wrap_node(agent, id)?;
        with_root(agent, wrapper, |agent| {
            scheduler.set_timer(
                agent,
                TimerHandler::Function(task_fn, &[wrapper]),
                Duration::ZERO,
                false,
            )?;
            Ok(())
        })?;
    }
    Ok(())
}

fn run_dynamic_element_task(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(el_val) = args.first().copied() else {
        return Ok(Value::UNDEFINED);
    };
    let Ok(id) = node_of(agent, el_val) else {
        return Ok(Value::UNDEFINED);
    };
    enum Action {
        None,
        Link {
            href: String,
        },
        ScriptSrc {
            src: String,
            is_module: bool,
            nonce: Option<String>,
        },
        ScriptInline {
            text: String,
            is_module: bool,
        },
    }
    let (action, base_url, fetch_host) = with_page(agent, |_, page| {
        let base_url = page.modern_web.current_url();
        let fetch_host = page.fetch.borrow().clone();
        let Some(doc) = page.tree.read() else {
            return Ok((Action::None, base_url, fetch_host));
        };
        if !events::connected(&doc, id) {
            return Ok((Action::None, base_url, fetch_host));
        }
        let Ok(NodeKind::Element(el)) = doc.node(id).map(|n| n.kind()) else {
            return Ok((Action::None, base_url, fetch_host));
        };
        if el.name().namespace() != Some(HTML_NAMESPACE) {
            return Ok((Action::None, base_url, fetch_host));
        }
        if el.name().local() == "link" {
            let href = element_attr(el, "href").unwrap_or_default();
            return Ok((Action::Link { href }, base_url, fetch_host));
        }
        if el.name().local() != "script" {
            return Ok((Action::None, base_url, fetch_host));
        }
        let Some(is_module) = is_executable_script_type(element_attr(el, "type").as_deref()) else {
            return Ok((Action::None, base_url, fetch_host));
        };
        if let Some(src) = element_attr(el, "src").filter(|s| !s.trim().is_empty()) {
            let nonce = element_attr(el, "nonce").filter(|s| !s.is_empty());
            return Ok((
                Action::ScriptSrc {
                    src: src.trim().to_owned(),
                    is_module,
                    nonce,
                },
                base_url,
                fetch_host,
            ));
        }
        let mut units = Vec::new();
        if let Ok(children) = doc.children(id) {
            for cid in children {
                if let Ok(NodeKind::Text(t)) = doc.node(cid).map(|n| n.kind()) {
                    units.extend_from_slice(t.as_units());
                }
            }
        }
        Ok((
            Action::ScriptInline {
                text: String::from_utf16_lossy(&units),
                is_module,
            },
            base_url,
            fetch_host,
        ))
    })?;

    match action {
        Action::None => {}
        Action::Link { href } => {
            if let (Some(fetch), Ok(url)) = (fetch_host, Url::parse(&href, Some(&base_url))) {
                let req = ScriptRequest {
                    method: "GET".to_owned(),
                    url,
                    headers: Vec::new(),
                    body: None,
                    mode: "no-cors".to_owned(),
                    credentials: "same-origin".to_owned(),
                    redirect: "follow".to_owned(),
                    referrer_policy: String::new(),
                };
                match fetch.fetch(req) {
                    Ok(resp) => {
                        if let Some(reader) = resp.reader {
                            let _ = read_script_body(&*reader);
                        }
                        if resp.status == 0 || (200..300).contains(&resp.status) {
                            let _ = fire_plain(agent, el_val, "load", false);
                        } else {
                            let _ = fire_plain(agent, el_val, "error", false);
                        }
                    }
                    Err(_) => {
                        let _ = fire_plain(agent, el_val, "error", false);
                    }
                }
            } else {
                let _ = fire_plain(agent, el_val, "load", false);
            }
        }
        Action::ScriptInline { text, is_module } => {
            if is_module {
                let base_key = base_url.serialize();
                if eval_dynamic_module(agent, &base_key, &text, fetch_host.as_deref()).is_ok() {
                    let _ = fire_plain(agent, el_val, "load", false);
                } else {
                    let _ = fire_plain(agent, el_val, "error", false);
                }
            } else if let Ok(src) = Source::from_str_limited(&text, rustic_js::MAX_SOURCE_UNITS) {
                match agent.evaluate_source(&src) {
                    Ok(_) => {}
                    Err(rustic_js::EvalError::Throw(err)) => {
                        let _ = report_callback_error(agent, err);
                    }
                    Err(rustic_js::EvalError::OutOfMemory) => return Err(Abrupt::OutOfMemory),
                    Err(rustic_js::EvalError::Cancelled) => return Err(Abrupt::Cancelled),
                    Err(_) => {}
                }
                let _ = fire_plain(agent, el_val, "load", false);
            } else {
                let _ = fire_plain(agent, el_val, "error", false);
            }
        }
        Action::ScriptSrc {
            src,
            is_module,
            nonce,
        } => {
            let Some(fetch) = fetch_host else {
                let _ = fire_plain(agent, el_val, "error", false);
                return Ok(Value::UNDEFINED);
            };
            let Ok(url) = Url::parse(&src, Some(&base_url)) else {
                let _ = fire_plain(agent, el_val, "error", false);
                return Ok(Value::UNDEFINED);
            };
            let Ok(bytes) = fetch.fetch_script(&url, is_module, nonce.as_deref()) else {
                let _ = fire_plain(agent, el_val, "error", false);
                return Ok(Value::UNDEFINED);
            };
            if bytes.len() > MAX_DYNAMIC_SCRIPT_BYTES {
                let _ = fire_plain(agent, el_val, "error", false);
                return Ok(Value::UNDEFINED);
            }
            let text = String::from_utf8_lossy(&bytes);
            let text = text.strip_prefix('\u{FEFF}').unwrap_or(text.as_ref());
            if is_module {
                let entry_key = url.serialize();
                if eval_dynamic_module(agent, &entry_key, text, Some(&*fetch)).is_ok() {
                    let _ = fire_plain(agent, el_val, "load", false);
                } else {
                    let _ = fire_plain(agent, el_val, "error", false);
                }
            } else if let Ok(source) = Source::from_str_limited(text, rustic_js::MAX_SOURCE_UNITS) {
                match agent.evaluate_source(&source) {
                    Ok(_) => {}
                    Err(rustic_js::EvalError::Throw(err)) => {
                        let _ = report_callback_error(agent, err);
                    }
                    Err(rustic_js::EvalError::OutOfMemory) => return Err(Abrupt::OutOfMemory),
                    Err(rustic_js::EvalError::Cancelled) => return Err(Abrupt::Cancelled),
                    Err(_) => {}
                }
                let _ = fire_plain(agent, el_val, "load", false);
            } else {
                let _ = fire_plain(agent, el_val, "error", false);
            }
        }
    }
    Ok(Value::UNDEFINED)
}

fn eval_dynamic_module(
    agent: &mut Agent,
    entry_key: &str,
    entry_src: &str,
    fetch: Option<&dyn super::fetch::FetchHost>,
) -> Result<(), ()> {
    let limits = GraphLimits {
        max_modules: 256,
        max_source_units: 32 * 1024 * 1024,
        ..GraphLimits::default()
    };
    let graph = ModuleGraph::load(
        entry_key.to_owned(),
        &limits,
        |referrer: &String, req| -> Result<String, ()> {
            let base = Url::parse(referrer, None).ok();
            let spec = String::from_utf16_lossy(req.specifier());
            Url::parse(&spec, base.as_ref())
                .map(|u| u.serialize())
                .map_err(|_| ())
        },
        |key: &String| -> Result<Source, ()> {
            if key == entry_key {
                return Source::from_str_limited(entry_src, rustic_js::MAX_SOURCE_UNITS)
                    .map_err(|_| ());
            }
            let fetch = fetch.ok_or(())?;
            let url = Url::parse(key, None).map_err(|_| ())?;
            let bytes = fetch.fetch_script(&url, true, None).map_err(|_| ())?;
            if bytes.len() > MAX_DYNAMIC_SCRIPT_BYTES {
                return Err(());
            }
            let text = String::from_utf8_lossy(&bytes);
            let text = text.strip_prefix('\u{FEFF}').unwrap_or(text.as_ref());
            Source::from_str_limited(text, rustic_js::MAX_SOURCE_UNITS).map_err(|_| ())
        },
    )
    .map_err(|_| ())?;
    agent
        .evaluate_module_graph_with_metadata(&graph, &limits, |key: &String| {
            let k: Vec<u16> = "url".encode_utf16().collect();
            let v: Vec<u16> = key.encode_utf16().collect();
            std::iter::once((JsStr::from_units(&k), JsStr::from_units(&v)))
        })
        .map(|_| ())
        .map_err(|_| ())
}

// ============================================================================
// 8. Standard DOM Event Constructors & Mouse/Keyboard Compat Getters
// ============================================================================

const WHEEL_DELTA_X: u32 = 9;
const WHEEL_DELTA_Y: u32 = 10;
const WHEEL_DELTA_Z: u32 = 11;
const WHEEL_DELTA_MODE: u32 = 12;

fn event_opt(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<Value> {
    match obj {
        Some(o) => {
            let k = agent.heap.key(name)?;
            agent.get(o, k)
        }
        None => Ok(Value::UNDEFINED),
    }
}

fn event_opt_bool(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<bool> {
    let v = event_opt(agent, obj, name)?;
    Ok(agent.to_boolean(v))
}

fn event_opt_i32(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<i32> {
    let v = event_opt(agent, obj, name)?;
    let n = agent.to_number(v)?;
    if !n.is_finite() {
        return Ok(0);
    }
    Ok(n.trunc() as i64 as i32)
}

fn event_opt_f64(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<f64> {
    let v = event_opt(agent, obj, name)?;
    if v == Value::UNDEFINED {
        return Ok(0.0);
    }
    let n = agent.to_number(v)?;
    Ok(if n.is_finite() { n } else { 0.0 })
}

fn event_opt_u32(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<u32> {
    let v = event_opt(agent, obj, name)?;
    if v == Value::UNDEFINED {
        return Ok(0);
    }
    let n = agent.to_number(v)?;
    if !n.is_finite() || n <= 0.0 {
        return Ok(0);
    }
    Ok(n.trunc() as i64 as u32)
}

fn event_opt_string(agent: &mut Agent, obj: Option<ObjectId>, name: &str) -> JsResult<Value> {
    let v = event_opt(agent, obj, name)?;
    if v == Value::UNDEFINED {
        agent.string("")
    } else {
        Ok(Value::string(agent.to_string(v)?))
    }
}

fn event_opt_nullable_string(
    agent: &mut Agent,
    obj: Option<ObjectId>,
    name: &str,
) -> JsResult<Value> {
    let v = event_opt(agent, obj, name)?;
    if v.is_nullish() {
        Ok(Value::NULL)
    } else {
        Ok(Value::string(agent.to_string(v)?))
    }
}

fn define_const_u32(agent: &mut Agent, obj: ObjectId, name: &str, value: u32) -> JsResult<()> {
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        obj,
        key,
        PropertyDescriptor::data_with(Value::number(f64::from(value)), false, true, false),
    )
}

fn wheel_slot<const SLOT: u32>(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return agent.type_error("expected a WheelEvent");
    };
    arr.get(agent, SLOT)
}

fn construct_wheel_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("WheelEvent constructor requires new");
    };
    let event_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(agent.to_string(event_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let options = input.as_object();
        let detail = f64::from(event_opt_i32(agent, options, "detail")?);
        let view_v = event_opt(agent, options, "view")?;
        let view = if view_v.is_nullish() {
            Value::NULL
        } else {
            with_page(agent, |agent, page| {
                if view_v == page.window {
                    Ok(view_v)
                } else {
                    agent.type_error("view must be a Window")
                }
            })?
        };
        let ctrl = Value::boolean(event_opt_bool(agent, options, "ctrlKey")?);
        let alt = Value::boolean(event_opt_bool(agent, options, "altKey")?);
        let shift = Value::boolean(event_opt_bool(agent, options, "shiftKey")?);
        let meta = Value::boolean(event_opt_bool(agent, options, "metaKey")?);
        let client_x = Value::number(f64::from(event_opt_i32(agent, options, "clientX")?));
        let client_y = Value::number(f64::from(event_opt_i32(agent, options, "clientY")?));
        let button = Value::number(f64::from(
            (event_opt_u32(agent, options, "button")? & 0xffff) as i16,
        ));
        let buttons = Value::number(f64::from(
            (event_opt_u32(agent, options, "buttons")? & 0xffff) as u16,
        ));
        let delta_x = Value::number(event_opt_f64(agent, options, "deltaX")?);
        let delta_y = Value::number(event_opt_f64(agent, options, "deltaY")?);
        let delta_z = Value::number(event_opt_f64(agent, options, "deltaZ")?);
        let delta_mode = Value::number(f64::from(event_opt_u32(agent, options, "deltaMode")?));
        let extra = PrivateArray::new(
            agent,
            &[
                view, ctrl, alt, shift, meta, client_x, client_y, button, buttons, delta_x,
                delta_y, delta_z, delta_mode,
            ],
        )?;
        with_root(agent, extra.value(), |agent| {
            let proto = agent.host_prototype_from_new_target("WheelEvent", new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags | events::UI_FLAG | events::MOUSE_FLAG,
                Value::number(detail),
                extra.value(),
            )
        })
    })
}

fn event_extra_slot<const SLOT: u32>(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return agent.type_error("invalid event receiver");
    };
    arr.get(agent, SLOT)
}

fn before_unload_set_return_value(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return agent.type_error("expected a BeforeUnloadEvent");
    };
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let s = Value::string(agent.to_string(val)?);
    arr.set(agent, 0, s)?;
    Ok(Value::UNDEFINED)
}

fn construct_clipboard_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("ClipboardEvent constructor requires new");
    };
    let raw_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(agent.to_string(raw_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let data = event_opt(agent, input.as_object(), "clipboardData")?;
        let data = if data.is_nullish() { Value::NULL } else { data };
        let extra = PrivateArray::new(agent, &[data])?;
        with_root(agent, extra.value(), |agent| {
            let proto = agent.host_prototype_from_new_target("ClipboardEvent", new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::UNDEFINED,
                extra.value(),
            )
        })
    })
}

fn construct_storage_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("StorageEvent constructor requires new");
    };
    let raw_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(agent.to_string(raw_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let opts = input.as_object();
        let key = event_opt_nullable_string(agent, opts, "key")?;
        let old_value = event_opt_nullable_string(agent, opts, "oldValue")?;
        let new_value = event_opt_nullable_string(agent, opts, "newValue")?;
        let url = event_opt_string(agent, opts, "url")?;
        let area = event_opt(agent, opts, "storageArea")?;
        let area = if area.is_nullish() { Value::NULL } else { area };
        let extra = PrivateArray::new(agent, &[key, old_value, new_value, url, area])?;
        with_root(agent, extra.value(), |agent| {
            let proto = agent.host_prototype_from_new_target("StorageEvent", new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::UNDEFINED,
                extra.value(),
            )
        })
    })
}

fn construct_before_unload_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("BeforeUnloadEvent constructor requires new");
    };
    let raw_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(agent.to_string(raw_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let ret = agent.string("")?;
        let extra = PrivateArray::new(agent, &[ret])?;
        with_root(agent, extra.value(), |agent| {
            let proto = agent.host_prototype_from_new_target("BeforeUnloadEvent", new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::UNDEFINED,
                extra.value(),
            )
        })
    })
}

fn construct_csp_violation_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("SecurityPolicyViolationEvent constructor requires new");
    };
    let raw_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(agent.to_string(raw_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let opts = input.as_object();
        let blocked_uri = event_opt_string(agent, opts, "blockedURI")?;
        let violated = event_opt_string(agent, opts, "violatedDirective")?;
        let effective = event_opt_string(agent, opts, "effectiveDirective")?;
        let original = event_opt_string(agent, opts, "originalPolicy")?;
        let disp_v = event_opt(agent, opts, "disposition")?;
        let disposition = if disp_v == Value::UNDEFINED {
            agent.string("enforce")?
        } else {
            Value::string(agent.to_string(disp_v)?)
        };
        let document_uri = event_opt_string(agent, opts, "documentURI")?;
        let status_code = Value::number(f64::from(event_opt_u32(agent, opts, "statusCode")?));
        let extra = PrivateArray::new(
            agent,
            &[
                blocked_uri,
                violated,
                effective,
                original,
                disposition,
                document_uri,
                status_code,
            ],
        )?;
        with_root(agent, extra.value(), |agent| {
            let proto =
                agent.host_prototype_from_new_target("SecurityPolicyViolationEvent", new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::UNDEFINED,
                extra.value(),
            )
        })
    })
}

fn construct_form_data_event(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("FormDataEvent constructor requires new");
    };
    let raw_type = required_arg(agent, args, 0)?;
    let event_type = Value::string(agent.to_string(raw_type)?);
    let input = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    with_root(agent, event_type, |agent| {
        let flags = events::init_options(agent, input)?;
        let fd = event_opt(agent, input.as_object(), "formData")?;
        let fd = if fd.is_nullish() { Value::NULL } else { fd };
        let extra = PrivateArray::new(agent, &[fd])?;
        with_root(agent, extra.value(), |agent| {
            let proto = agent.host_prototype_from_new_target("FormDataEvent", new_target)?;
            events::create_event_with_extra(
                agent,
                proto,
                event_type,
                flags,
                Value::UNDEFINED,
                extra.value(),
            )
        })
    })
}

fn mouse_coord_fallback<const NAME_CLIENT: bool>(
    agent: &mut Agent,
    this: Value,
    _: &[Value],
) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return Ok(Value::number(0.0));
    };
    arr.get(agent, if NAME_CLIENT { 5 } else { 6 })
}

fn event_zero(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::number(0.0))
}

fn event_null(_: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::NULL)
}

fn mouse_which(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return Ok(Value::number(0.0));
    };
    let btn = arr.get(agent, 7)?;
    let n = agent.to_number(btn)?;
    Ok(Value::number(if n.is_finite() && n >= 0.0 {
        n + 1.0
    } else {
        0.0
    }))
}

fn modifier_state(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(key_val) = args.first().copied() else {
        return Ok(Value::boolean(false));
    };
    let key = js_to_string(agent, key_val)?;
    let slot = match key.as_str() {
        "Control" => 1u32,
        "Alt" => 2,
        "Shift" => 3,
        "Meta" => 4,
        _ => return Ok(Value::boolean(false)),
    };
    let extra = events::event_extra_value(agent, this)?;
    let Some(arr) = PrivateArray::from_value(extra) else {
        return Ok(Value::boolean(false));
    };
    let v = arr.get(agent, slot)?;
    Ok(Value::boolean(agent.to_boolean(v)))
}

fn install_compat_events(agent: &mut Agent) -> JsResult<()> {
    // Note: DragEvent/DataTransfer (drag_drop.rs), TouchEvent (pointer_touch.rs),
    // and PopStateEvent/HashChangeEvent (modern_web.rs) are already installed.
    install_interface(
        agent,
        "WheelEvent",
        Some("MouseEvent"),
        construct_wheel_event,
        1,
        &[
            ("deltaX", "get deltaX", wheel_slot::<WHEEL_DELTA_X>),
            ("deltaY", "get deltaY", wheel_slot::<WHEEL_DELTA_Y>),
            ("deltaZ", "get deltaZ", wheel_slot::<WHEEL_DELTA_Z>),
            ("deltaMode", "get deltaMode", wheel_slot::<WHEEL_DELTA_MODE>),
        ],
        |agent, proto| {
            define_const_u32(agent, proto, "DOM_DELTA_PIXEL", 0)?;
            define_const_u32(agent, proto, "DOM_DELTA_LINE", 1)?;
            define_const_u32(agent, proto, "DOM_DELTA_PAGE", 2)
        },
    )?;
    let wheel_key = agent.heap.key("WheelEvent")?;
    if let Some(wheel_ctor) = agent.get(agent.intrinsics.global, wheel_key)?.as_object() {
        define_const_u32(agent, wheel_ctor, "DOM_DELTA_PIXEL", 0)?;
        define_const_u32(agent, wheel_ctor, "DOM_DELTA_LINE", 1)?;
        define_const_u32(agent, wheel_ctor, "DOM_DELTA_PAGE", 2)?;
    }

    install_interface(
        agent,
        "ClipboardEvent",
        Some("Event"),
        construct_clipboard_event,
        1,
        &[("clipboardData", "get clipboardData", event_extra_slot::<0>)],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        "StorageEvent",
        Some("Event"),
        construct_storage_event,
        1,
        &[
            ("key", "get key", event_extra_slot::<0>),
            ("oldValue", "get oldValue", event_extra_slot::<1>),
            ("newValue", "get newValue", event_extra_slot::<2>),
            ("url", "get url", event_extra_slot::<3>),
            ("storageArea", "get storageArea", event_extra_slot::<4>),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        "BeforeUnloadEvent",
        Some("Event"),
        construct_before_unload_event,
        1,
        &[],
        |agent, proto| {
            define_accessor(
                agent,
                proto,
                "returnValue",
                event_extra_slot::<0>,
                Some(before_unload_set_return_value),
            )
        },
    )?;

    install_interface(
        agent,
        "SecurityPolicyViolationEvent",
        Some("Event"),
        construct_csp_violation_event,
        1,
        &[
            ("blockedURI", "get blockedURI", event_extra_slot::<0>),
            (
                "violatedDirective",
                "get violatedDirective",
                event_extra_slot::<1>,
            ),
            (
                "effectiveDirective",
                "get effectiveDirective",
                event_extra_slot::<2>,
            ),
            (
                "originalPolicy",
                "get originalPolicy",
                event_extra_slot::<3>,
            ),
            ("disposition", "get disposition", event_extra_slot::<4>),
            ("documentURI", "get documentURI", event_extra_slot::<5>),
            ("statusCode", "get statusCode", event_extra_slot::<6>),
        ],
        |_, _| Ok(()),
    )?;

    install_interface(
        agent,
        "FormDataEvent",
        Some("Event"),
        construct_form_data_event,
        1,
        &[("formData", "get formData", event_extra_slot::<0>)],
        |_, _| Ok(()),
    )?;

    let mouse_proto = prototype(agent, "MouseEvent")?;
    for (name, getter) in [
        ("pageX", mouse_coord_fallback::<true> as NativeFn),
        ("pageY", mouse_coord_fallback::<false>),
        ("screenX", mouse_coord_fallback::<true>),
        ("screenY", mouse_coord_fallback::<false>),
        ("offsetX", mouse_coord_fallback::<true>),
        ("offsetY", mouse_coord_fallback::<false>),
        ("movementX", event_zero),
        ("movementY", event_zero),
        ("which", mouse_which),
        ("relatedTarget", event_null),
    ] {
        define_accessor(agent, mouse_proto, name, getter, None)?;
    }
    define_method(agent, mouse_proto, "getModifierState", modifier_state, 1)?;

    let key_proto = prototype(agent, "KeyboardEvent")?;
    for (name, getter) in [
        ("keyCode", event_zero as NativeFn),
        ("charCode", event_zero),
        ("which", event_zero),
    ] {
        define_accessor(agent, key_proto, name, getter, None)?;
    }
    define_method(agent, key_proto, "getModifierState", modifier_state, 1)?;

    Ok(())
}
