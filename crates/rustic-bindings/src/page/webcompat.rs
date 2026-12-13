//! Real-world web compatibility Web APIs (Wave W3):
//!
//! - Standard `Navigator` identity getters (`userAgent`, `appName`, `appVersion`,
//!   `product`, `vendor`, `platform`, `language`, `languages`, `onLine`,
//!   `cookieEnabled`) and `navigator.sendBeacon(url, data?)` (Beacon Spec §3.1).
//! - `EventSource` (WHATWG HTML §9.2 Server-Sent Events) backed by [`super::FetchHost`].
//! - `URLPattern` (WHATWG URLPattern API) with `:name` capture groups and `*` wildcards.

use std::cell::RefCell;
use std::rc::Rc;

use rustic_js::runtime::{
    Agent, JsResult, NativeFn, ObjectId, PropertyDescriptor, PropertyKey, Value,
};
use rustic_url::Url;

use super::events::{self, define_method, with_root};
use super::fetch::ScriptRequest;
use super::{install_interface, prototype, with_page};

const EVENT_SOURCE: &str = "EventSource";
const URL_PATTERN: &str = "URLPattern";

/// Maximum payload size accepted by `navigator.sendBeacon` (64 KiB).
const MAX_BEACON_BYTES: usize = 64 * 1024;
/// Maximum SSE payload decoded in a single `EventSource` response (4 MiB).
const MAX_SSE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum SSE events dispatched from a single response.
const MAX_SSE_EVENTS: usize = 4096;

/// Convert a JS value to a Rust `String` via ECMAScript `ToString`.
fn js_to_string(agent: &mut Agent, value: Value) -> JsResult<String> {
    let id = agent.to_string(value)?;
    let units: Vec<u16> = agent.heap.string(id).units().collect();
    Ok(String::from_utf16_lossy(&units))
}

fn url_path_string(url: &Url) -> String {
    match url.path() {
        rustic_url::UrlPath::Opaque(s) => s.clone(),
        rustic_url::UrlPath::Segments(segs) => format!("/{}", segs.join("/")),
    }
}

fn current_base_url(agent: &mut Agent) -> JsResult<Option<Url>> {
    with_page(agent, |_, page| {
        let u = page.modern_web.current_url();
        if u.scheme() == "about" {
            Ok(None)
        } else {
            Ok(Some(u))
        }
    })
}

/// Install `Navigator` compatibility getters + `sendBeacon`, `EventSource`,
/// `URLPattern`, and `SubtleCrypto` (`crypto.subtle`) on a window realm.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_navigator_compat(agent)?;
    install_event_source(agent)?;
    install_url_pattern(agent)?;
    install_subtle_crypto(agent)?;
    Ok(())
}

/// Install worker-safe `URLPattern` and `EventSource` on a worker realm.
pub(super) fn install_worker(agent: &mut Agent) -> JsResult<()> {
    install_event_source(agent)?;
    install_url_pattern(agent)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 1. Navigator identity getters & navigator.sendBeacon
// ---------------------------------------------------------------------------

fn navigator_platform_str() -> &'static str {
    if cfg!(target_os = "windows") {
        "Win32"
    } else if cfg!(target_os = "macos") {
        "MacIntel"
    } else {
        "Linux x86_64"
    }
}

fn install_navigator_compat(agent: &mut Agent) -> JsResult<()> {
    let nav_proto = prototype(agent, "Navigator")?;
    for (name, getter) in [
        ("userAgent", navigator_user_agent as NativeFn),
        ("appName", navigator_app_name),
        ("appVersion", navigator_app_version),
        ("product", navigator_product),
        ("vendor", navigator_vendor),
        ("platform", navigator_platform),
        ("language", navigator_language),
        ("languages", navigator_languages),
        ("onLine", navigator_on_line),
        ("cookieEnabled", navigator_cookie_enabled),
    ] {
        let get = Value::object(agent.new_native_function(getter, &format!("get {name}"), 0)?);
        let key = agent.heap.key(name)?;
        agent.define_property_or_throw(
            nav_proto,
            key,
            PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
        )?;
    }
    define_method(agent, nav_proto, "sendBeacon", navigator_send_beacon, 1)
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

fn navigator_user_agent(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    agent.string(rustic_net::fetch::default_user_agent())
}

fn navigator_app_name(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    agent.string("Netscape")
}

fn navigator_app_version(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let ua = rustic_net::fetch::default_user_agent();
    let ver = ua.strip_prefix("Mozilla/").unwrap_or("5.0");
    agent.string(ver)
}

fn navigator_product(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    agent.string("Gecko")
}

fn navigator_vendor(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    agent.string("Rustic")
}

fn navigator_platform(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    agent.string(navigator_platform_str())
}

fn navigator_language(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    agent.string("en-US")
}

fn navigator_languages(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let a = agent.string("en-US")?;
    let b = agent.string("en")?;
    let arr = agent.new_array()?;
    agent.create_data_property_or_throw(arr, PropertyKey::Index(0), a)?;
    agent.create_data_property_or_throw(arr, PropertyKey::Index(1), b)?;
    Ok(Value::object(arr))
}

fn navigator_on_line(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    Ok(Value::TRUE)
}

fn navigator_cookie_enabled(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    Ok(Value::TRUE)
}

/// `navigator.sendBeacon(url, data?)` (W3C Beacon §3.1).
fn navigator_send_beacon(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    require_navigator(agent, this)?;
    let url_arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let url_str = js_to_string(agent, url_arg)?;
    let base = current_base_url(agent)?;
    let Ok(parsed) = Url::parse(&url_str, base.as_ref()) else {
        return agent.type_error("invalid URL in navigator.sendBeacon()");
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return agent.type_error("navigator.sendBeacon() requires an http or https URL");
    }

    let data_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let (body, content_type) = if data_arg.is_nullish() {
        (None, None)
    } else {
        let text = js_to_string(agent, data_arg)?;
        let bytes = text.into_bytes();
        if bytes.len() > MAX_BEACON_BYTES {
            return Ok(Value::FALSE);
        }
        (Some(bytes), Some(b"text/plain;charset=UTF-8".to_vec()))
    };

    let mut headers = Vec::new();
    if let Some(ct) = content_type {
        headers.push(("Content-Type".to_owned(), ct));
    }
    let request = ScriptRequest {
        method: "POST".to_owned(),
        url: parsed,
        headers,
        body,
        mode: "cors".to_owned(),
        credentials: "include".to_owned(),
        redirect: "follow".to_owned(),
        referrer_policy: String::new(),
    };
    let host = with_page(agent, |_, page| Ok(page.fetch.borrow().clone()))?;
    let Some(host) = host else {
        return Ok(Value::FALSE);
    };
    Ok(Value::boolean(host.fetch(request).is_ok()))
}

// ---------------------------------------------------------------------------
// 2. EventSource (WHATWG HTML §9.2 Server-Sent Events)
// ---------------------------------------------------------------------------

const ES_CONNECTING: u16 = 0;
const ES_OPEN: u16 = 1;
const ES_CLOSED: u16 = 2;

struct EventSourceState {
    url: String,
    origin: String,
    with_credentials: bool,
    ready_state: u16,
    last_event_id: String,
    retry_ms: u64,
}

fn es_state(agent: &Agent, this: Value) -> Option<Rc<RefCell<EventSourceState>>> {
    let obj = this.as_object()?;
    agent.host_state::<RefCell<EventSourceState>>(obj, EVENT_SOURCE)
}

fn install_event_source(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        EVENT_SOURCE,
        Some("EventTarget"),
        event_source_ctor,
        1,
        &[
            ("url", "get url", es_get_url),
            (
                "withCredentials",
                "get withCredentials",
                es_get_with_credentials,
            ),
            ("readyState", "get readyState", es_get_ready_state),
        ],
        |agent, proto| {
            define_method(agent, proto, "close", es_close, 0)?;
            for (name, val) in [
                ("CONNECTING", f64::from(ES_CONNECTING)),
                ("OPEN", f64::from(ES_OPEN)),
                ("CLOSED", f64::from(ES_CLOSED)),
            ] {
                let k = agent.heap.key(name)?;
                agent.define_property_or_throw(
                    proto,
                    k,
                    PropertyDescriptor::data_with(Value::number(val), false, true, false),
                )?;
            }
            events::install_named_handlers(agent, proto, &["open", "message", "error"])
        },
    )?;
    let proto = prototype(agent, EVENT_SOURCE)?;
    let ctor_key = PropertyKey::String(agent.names.constructor);
    if let Some(ctor) = agent.get(proto, ctor_key)?.as_object() {
        for (name, val) in [
            ("CONNECTING", f64::from(ES_CONNECTING)),
            ("OPEN", f64::from(ES_OPEN)),
            ("CLOSED", f64::from(ES_CLOSED)),
        ] {
            let k = agent.heap.key(name)?;
            agent.define_property_or_throw(
                ctor,
                k,
                PropertyDescriptor::data_with(Value::number(val), false, true, false),
            )?;
        }
    }
    Ok(())
}

fn event_source_ctor(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("EventSource requires new");
    };
    let url_arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let url_str = js_to_string(agent, url_arg)?;
    let base = current_base_url(agent)?;
    let Ok(parsed) = Url::parse(&url_str, base.as_ref()) else {
        return agent.type_error("invalid URL in EventSource");
    };
    let with_credentials = match args.get(1).copied() {
        Some(v) if !v.is_nullish() => {
            if let Some(obj) = v.as_object() {
                let k = agent.heap.key("withCredentials")?;
                let val = agent.get(obj, k)?;
                agent.to_boolean(val)
            } else {
                return agent.type_error("EventSourceInit must be an object");
            }
        }
        _ => false,
    };

    let state = RefCell::new(EventSourceState {
        url: parsed.serialize(),
        origin: parsed.origin().serialize(),
        with_credentials,
        ready_state: ES_CONNECTING,
        last_event_id: String::new(),
        retry_ms: 3000,
    });

    let proto = agent.host_prototype_from_new_target(EVENT_SOURCE, new_target)?;
    let obj = agent.new_traced_host_state(EVENT_SOURCE, proto, state, 0, None)?;
    let val = Value::object(obj);
    events::with_root(agent, val, |agent| events::register_target(agent, val))?;

    let deliver = agent.new_native_function(deliver_event_source_job, "deliverEventSource", 1)?;
    agent.enqueue_microtask(Value::object(deliver), val)?;

    Ok(val)
}

fn deliver_event_source_job(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let target = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(obj) = target.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let Some(state) = es_state(agent, target) else {
        return Ok(Value::UNDEFINED);
    };
    if state.borrow().ready_state == ES_CLOSED {
        return Ok(Value::UNDEFINED);
    }
    let (url_str, with_credentials) = {
        let st = state.borrow();
        (st.url.clone(), st.with_credentials)
    };
    let Ok(url) = Url::parse(&url_str, None) else {
        state.borrow_mut().ready_state = ES_CLOSED;
        let _ = events::fire_plain_at_object(agent, target, "error", 0)?;
        return Ok(Value::UNDEFINED);
    };
    let request = ScriptRequest {
        method: "GET".to_owned(),
        url,
        headers: vec![
            ("Accept".to_owned(), b"text/event-stream".to_vec()),
            ("Cache-Control".to_owned(), b"no-cache".to_vec()),
        ],
        body: None,
        mode: "cors".to_owned(),
        credentials: if with_credentials {
            "include".to_owned()
        } else {
            "same-origin".to_owned()
        },
        redirect: "follow".to_owned(),
        referrer_policy: String::new(),
    };
    let host = with_page(agent, |_, page| Ok(page.fetch.borrow().clone()))?;
    let response = match host {
        Some(host) => host.fetch(request).ok(),
        None => None,
    };
    let Some(resp) = response else {
        state.borrow_mut().ready_state = ES_CLOSED;
        let _ = events::fire_plain_at_object(agent, target, "error", 0)?;
        return Ok(Value::UNDEFINED);
    };
    let is_sse = resp.status == 200
        && resp.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("content-type")
                && v.to_ascii_lowercase().starts_with(b"text/event-stream")
        });
    if !is_sse {
        state.borrow_mut().ready_state = ES_CLOSED;
        let _ = events::fire_plain_at_object(agent, target, "error", 0)?;
        return Ok(Value::UNDEFINED);
    }

    let bytes = if let Some(reader) = resp.reader {
        let mut collected = Vec::new();
        while collected.len() < MAX_SSE_BYTES {
            match reader.next_chunk() {
                Ok(Some(chunk)) => {
                    let take = chunk.len().min(MAX_SSE_BYTES - collected.len());
                    collected.extend_from_slice(&chunk[..take]);
                }
                Ok(None) | Err(_) => break,
            }
        }
        collected
    } else {
        let take = resp.body.len().min(MAX_SSE_BYTES);
        resp.body[..take].to_vec()
    };

    if state.borrow().ready_state == ES_CLOSED {
        return Ok(Value::UNDEFINED);
    }
    state.borrow_mut().ready_state = ES_OPEN;
    let _ = events::fire_plain_at_object(agent, target, "open", 0)?;

    let text = String::from_utf8_lossy(&bytes);
    let parsed_events = parse_sse_stream(&text, &mut state.borrow_mut());
    for sse in parsed_events.into_iter().take(MAX_SSE_EVENTS) {
        if state.borrow().ready_state == ES_CLOSED {
            break;
        }
        let origin = state.borrow().origin.clone();
        dispatch_es_message(
            agent,
            obj,
            &sse.event_type,
            &sse.data,
            &sse.last_event_id,
            &origin,
        )?;
    }
    Ok(Value::UNDEFINED)
}

struct SseMessage {
    event_type: String,
    data: String,
    last_event_id: String,
}

/// WHATWG HTML §9.2.6 Event stream interpretation.
fn parse_sse_stream(input: &str, state: &mut EventSourceState) -> Vec<SseMessage> {
    let mut out = Vec::new();
    let trimmed = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut data_buf = String::new();
    let mut event_type = String::new();

    for raw_line in trimmed.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            if !data_buf.is_empty() {
                if data_buf.ends_with('\n') {
                    data_buf.pop();
                }
                let ty = if event_type.is_empty() {
                    "message".to_owned()
                } else {
                    std::mem::take(&mut event_type)
                };
                out.push(SseMessage {
                    event_type: ty,
                    data: std::mem::take(&mut data_buf),
                    last_event_id: state.last_event_id.clone(),
                });
            } else {
                event_type.clear();
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => event_type = value.to_owned(),
            "data" => {
                data_buf.push_str(value);
                data_buf.push('\n');
            }
            "id" => {
                if !value.contains('\0') {
                    state.last_event_id = value.to_owned();
                }
            }
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                if let Ok(ms) = value.parse::<u64>() {
                    state.retry_ms = ms;
                }
            }
            _ => {}
        }
    }
    out
}

fn dispatch_es_message(
    agent: &mut Agent,
    obj: ObjectId,
    event_type: &str,
    data: &str,
    last_event_id: &str,
    origin: &str,
) -> JsResult<()> {
    let proto = prototype(agent, "MessageEvent")?;
    let ev = agent.new_object_with(Some(proto))?;
    let ev_val = Value::object(ev);
    with_root(agent, ev_val, |agent| {
        for (name, text) in [
            ("type", event_type),
            ("data", data),
            ("lastEventId", last_event_id),
            ("origin", origin),
        ] {
            let k = agent.heap.key(name)?;
            let v = agent.string(text)?;
            agent.create_data_property_or_throw(ev, k, v)?;
        }
        // Invoke `onmessage` handler property when event_type is `"message"`.
        if event_type == "message" {
            let on_k = agent.heap.key("onmessage")?;
            let handler = agent.get(obj, on_k)?;
            if agent.is_callable(handler) {
                let _ = agent.call(handler, Value::object(obj), &[ev_val])?;
            }
        }
        Ok(())
    })
}

fn es_get_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = es_state(agent, this) else {
        return agent.type_error("expected an EventSource");
    };
    let s = st.borrow().url.clone();
    agent.string(&s)
}

fn es_get_with_credentials(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = es_state(agent, this) else {
        return agent.type_error("expected an EventSource");
    };
    Ok(Value::boolean(st.borrow().with_credentials))
}

fn es_get_ready_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = es_state(agent, this) else {
        return agent.type_error("expected an EventSource");
    };
    Ok(Value::number(f64::from(st.borrow().ready_state)))
}

fn es_close(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = es_state(agent, this) else {
        return agent.type_error("expected an EventSource");
    };
    st.borrow_mut().ready_state = ES_CLOSED;
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// 3. URLPattern (WHATWG URLPattern API)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct UrlPatternState {
    protocol: String,
    hostname: String,
    port: String,
    pathname: String,
    search: String,
    hash: String,
}

fn up_state(agent: &Agent, this: Value) -> Option<Rc<UrlPatternState>> {
    let obj = this.as_object()?;
    agent.host_state::<UrlPatternState>(obj, URL_PATTERN)
}

fn install_url_pattern(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        URL_PATTERN,
        None,
        url_pattern_ctor,
        0,
        &[
            ("protocol", "get protocol", up_get_protocol),
            ("hostname", "get hostname", up_get_hostname),
            ("port", "get port", up_get_port),
            ("pathname", "get pathname", up_get_pathname),
            ("search", "get search", up_get_search),
            ("hash", "get hash", up_get_hash),
        ],
        |agent, proto| {
            define_method(agent, proto, "test", url_pattern_test, 0)?;
            define_method(agent, proto, "exec", url_pattern_exec, 0)
        },
    )?;
    Ok(())
}

fn url_pattern_ctor(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(new_target) = agent.new_target() else {
        return agent.type_error("URLPattern requires new");
    };
    let mut state = UrlPatternState {
        protocol: "*".to_owned(),
        hostname: "*".to_owned(),
        port: "*".to_owned(),
        pathname: "*".to_owned(),
        search: "*".to_owned(),
        hash: "*".to_owned(),
    };
    let input = args.first().copied().unwrap_or(Value::UNDEFINED);
    let base_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let base_url = if !base_arg.is_nullish() {
        let base_str = js_to_string(agent, base_arg)?;
        match Url::parse(&base_str, None) {
            Ok(u) => Some(u),
            Err(_) => return agent.type_error("invalid baseURL in URLPattern"),
        }
    } else {
        None
    };

    if let Some(obj) = input.as_object() {
        for (field, target) in [
            ("protocol", &mut state.protocol),
            ("hostname", &mut state.hostname),
            ("port", &mut state.port),
            ("pathname", &mut state.pathname),
            ("search", &mut state.search),
            ("hash", &mut state.hash),
        ] {
            let k = agent.heap.key(field)?;
            let v = agent.get(obj, k)?;
            if v != Value::UNDEFINED {
                *target = js_to_string(agent, v)?;
            }
        }
        let base_k = agent.heap.key("baseURL")?;
        let base_v = agent.get(obj, base_k)?;
        if base_v != Value::UNDEFINED {
            let s = js_to_string(agent, base_v)?;
            if let Ok(u) = Url::parse(&s, None) {
                apply_base_defaults(&mut state, &u);
            }
        }
    } else if input != Value::UNDEFINED {
        let pattern_str = js_to_string(agent, input)?;
        parse_pattern_string(&pattern_str, base_url.as_ref(), &mut state);
    }
    if let Some(base) = &base_url {
        apply_base_defaults(&mut state, base);
    }

    let proto = agent.host_prototype_from_new_target(URL_PATTERN, new_target)?;
    let obj = agent.new_traced_host_state(URL_PATTERN, proto, state, 0, None)?;
    Ok(Value::object(obj))
}

fn apply_base_defaults(state: &mut UrlPatternState, base: &Url) {
    if state.protocol == "*" {
        state.protocol = base.scheme().to_owned();
    }
    if state.hostname == "*" {
        if let Some(h) = base.host() {
            state.hostname = h.serialize();
        }
    }
    if state.port == "*" {
        state.port = base.port().map_or_else(String::new, |p| p.to_string());
    }
}

fn parse_pattern_string(raw: &str, base: Option<&Url>, state: &mut UrlPatternState) {
    let rest = if let Some((scheme, after)) = raw.split_once("://") {
        state.protocol = scheme.to_owned();
        if let Some(slash) = after.find('/') {
            let authority = &after[..slash];
            if let Some((h, p)) = authority.split_once(':') {
                state.hostname = h.to_owned();
                state.port = p.to_owned();
            } else {
                state.hostname = authority.to_owned();
                state.port = String::new();
            }
            &after[slash..]
        } else {
            state.hostname = after.to_owned();
            state.port = String::new();
            "/"
        }
    } else {
        if let Some(b) = base {
            apply_base_defaults(state, b);
        }
        raw
    };
    let (before_hash, hash) = match rest.split_once('#') {
        Some((b, h)) => (b, Some(h)),
        None => (rest, None),
    };
    let (pathname, search) = match before_hash.split_once('?') {
        Some((p, s)) => (p, Some(s)),
        None => (before_hash, None),
    };
    state.pathname = pathname.to_owned();
    if let Some(s) = search {
        state.search = s.to_owned();
    }
    if let Some(h) = hash {
        state.hash = h.to_owned();
    }
}

/// Match a URLPattern component string (supporting `:name` segments and `*`
/// wildcards) against `input`, returning captured named/wildcard groups.
fn match_component(pattern: &str, input: &str, delimiter: char) -> Option<Vec<(String, String)>> {
    if pattern == "*" {
        return Some(vec![("0".to_owned(), input.to_owned())]);
    }
    if !pattern.contains(':') && !pattern.contains('*') {
        return (pattern == input).then(Vec::new);
    }
    let pat_parts: Vec<&str> = pattern.split(delimiter).collect();
    let in_parts: Vec<&str> = input.split(delimiter).collect();
    let mut groups = Vec::new();
    let mut wild_idx = 0usize;
    let mut pi = 0usize;
    let mut ii = 0usize;
    while pi < pat_parts.len() {
        let seg = pat_parts[pi];
        if seg == "*" {
            if pi + 1 == pat_parts.len() {
                let rest = in_parts[ii..].join(&delimiter.to_string());
                groups.push((wild_idx.to_string(), rest));
                return Some(groups);
            }
            if ii >= in_parts.len() {
                return None;
            }
            groups.push((wild_idx.to_string(), in_parts[ii].to_owned()));
            wild_idx += 1;
            pi += 1;
            ii += 1;
        } else if let Some(name) = seg.strip_prefix(':') {
            if ii >= in_parts.len() || in_parts[ii].is_empty() {
                return None;
            }
            let clean_name = name.trim_end_matches(['?', '+', '*']);
            groups.push((clean_name.to_owned(), in_parts[ii].to_owned()));
            pi += 1;
            ii += 1;
        } else {
            if ii >= in_parts.len() || in_parts[ii] != seg {
                return None;
            }
            pi += 1;
            ii += 1;
        }
    }
    if ii == in_parts.len() {
        Some(groups)
    } else {
        None
    }
}

fn resolve_target_url(agent: &mut Agent, args: &[Value]) -> JsResult<Option<Url>> {
    let input = args.first().copied().unwrap_or(Value::UNDEFINED);
    let base_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let base = if !base_arg.is_nullish() {
        let s = js_to_string(agent, base_arg)?;
        Url::parse(&s, None).ok()
    } else {
        current_base_url(agent)?
    };
    let s = js_to_string(agent, input)?;
    Ok(Url::parse(&s, base.as_ref()).ok())
}

type ComponentMatch = (&'static str, String, Vec<(String, String)>);

fn url_pattern_exec_inner(state: &UrlPatternState, url: &Url) -> Option<[ComponentMatch; 6]> {
    let proto_in = url.scheme().to_owned();
    let host_in = url.host().map_or_else(String::new, |h| h.serialize());
    let port_in = url.port().map_or_else(String::new, |p| p.to_string());
    let path_in = url_path_string(url);
    let search_in = url.query().unwrap_or("").to_owned();
    let hash_in = url.fragment().unwrap_or("").to_owned();

    let g_proto = match_component(&state.protocol, &proto_in, '.')?;
    let g_host = match_component(&state.hostname, &host_in, '.')?;
    let g_port = match_component(&state.port, &port_in, '.')?;
    let g_path = match_component(&state.pathname, &path_in, '/')?;
    let g_search = match_component(&state.search, &search_in, '&')?;
    let g_hash = match_component(&state.hash, &hash_in, '/')?;

    Some([
        ("protocol", proto_in, g_proto),
        ("hostname", host_in, g_host),
        ("port", port_in, g_port),
        ("pathname", path_in, g_path),
        ("search", search_in, g_search),
        ("hash", hash_in, g_hash),
    ])
}

fn url_pattern_test(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    let Some(url) = resolve_target_url(agent, args)? else {
        return Ok(Value::FALSE);
    };
    Ok(Value::boolean(
        url_pattern_exec_inner(&state, &url).is_some(),
    ))
}

fn url_pattern_exec(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(state) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    let Some(url) = resolve_target_url(agent, args)? else {
        return Ok(Value::NULL);
    };
    let Some(matched) = url_pattern_exec_inner(&state, &url) else {
        return Ok(Value::NULL);
    };
    let result = agent.new_object()?;
    for (comp_name, input_str, groups) in matched {
        let comp = agent.new_object()?;
        let in_k = agent.heap.key("input")?;
        let in_v = agent.string(&input_str)?;
        agent.create_data_property_or_throw(comp, in_k, in_v)?;
        let g_obj = agent.new_object()?;
        for (gk, gv) in groups {
            let k = agent.heap.key(&gk)?;
            let v = agent.string(&gv)?;
            agent.create_data_property_or_throw(g_obj, k, v)?;
        }
        let g_k = agent.heap.key("groups")?;
        agent.create_data_property_or_throw(comp, g_k, Value::object(g_obj))?;
        let c_k = agent.heap.key(comp_name)?;
        agent.create_data_property_or_throw(result, c_k, Value::object(comp))?;
    }
    Ok(Value::object(result))
}

fn up_get_protocol(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    agent.string(&st.protocol)
}

fn up_get_hostname(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    agent.string(&st.hostname)
}

fn up_get_port(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    agent.string(&st.port)
}

fn up_get_pathname(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    agent.string(&st.pathname)
}

fn up_get_search(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    agent.string(&st.search)
}

fn up_get_hash(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(st) = up_state(agent, this) else {
        return agent.type_error("expected a URLPattern");
    };
    agent.string(&st.hash)
}

// ---------------------------------------------------------------------------
// 4. SubtleCrypto (`crypto.subtle.digest`)
// ---------------------------------------------------------------------------

const SUBTLE_CRYPTO: &str = "SubtleCrypto";

fn install_subtle_crypto(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        SUBTLE_CRYPTO,
        None,
        super::illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "digest", subtle_digest, 2),
    )?;
    let crypto_proto = prototype(agent, "Crypto")?;
    let get = Value::object(agent.new_native_function(crypto_get_subtle, "get subtle", 0)?);
    let key = agent.heap.key("subtle")?;
    agent.define_property_or_throw(
        crypto_proto,
        key,
        PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
    )
}

fn crypto_get_subtle(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let proto = prototype(agent, SUBTLE_CRYPTO)?;
    let obj = agent.new_object_with(Some(proto))?;
    Ok(Value::object(obj))
}

fn subtle_digest(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let alg_val = args.first().copied().unwrap_or(Value::UNDEFINED);
    let alg_name = if let Some(obj) = alg_val.as_object() {
        let k = agent.heap.key("name")?;
        let name_val = agent.get(obj, k)?;
        js_to_string(agent, name_val)?
    } else {
        js_to_string(agent, alg_val)?
    };
    let data_val = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let bytes = if let Some(obj) = data_val.as_object() {
        if agent.is_array_buffer(data_val) || agent.web_view(data_val).is_some() {
            agent.web_buffer_bytes(obj).to_vec()
        } else {
            return agent.type_error("SubtleCrypto.digest data must be a BufferSource");
        }
    } else {
        return agent.type_error("SubtleCrypto.digest data must be a BufferSource");
    };

    if !alg_name.eq_ignore_ascii_case("SHA-256") {
        let p = agent.new_host_promise()?;
        let err =
            super::dom_exception::new(agent, "NotSupportedError", "unsupported digest algorithm")?;
        agent.reject_host_promise(p, err);
        return Ok(Value::object(p));
    }

    let digest = rustic_net::crypto::sha256(&bytes);
    let owner = agent.intrinsics.global;
    let buf = agent.new_web_array_buffer(owner, &digest)?;
    let p = agent.new_host_promise()?;
    agent.resolve_host_promise(p, buf)?;
    Ok(Value::object(p))
}
