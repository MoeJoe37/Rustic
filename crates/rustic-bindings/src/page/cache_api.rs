//! W3C Service Workers §5.3–§5.5 Cache API bindings: `window.caches` /
//! `self.caches` (`CacheStorage`) and `Cache`, backed by
//! [`rustic_storage::cache::CacheEngine`] partitioned by
//! [`rustic_storage::StorageKey`].

use std::cell::RefCell;
use std::collections::HashMap;

use rustic_js::runtime::{
    Abrupt, Agent, ErrorKind, HostRoot, JsResult, ObjectId, PropertyDescriptor, PropertyKey, Value,
};
use rustic_storage::cache::{
    CacheError, CacheQueryOptions, CacheRequest, CacheResponse, CacheResponseType,
};

use super::events::define_method;
use super::{illegal_constructor, install_interface, page_profile, prototype, with_page};
use crate::dom_exception;
use crate::webidl::{DomStringConversion, from_dom_units, to_dom_string};

const CACHE_STORAGE: &str = "CacheStorage";
const CACHE: &str = "Cache";
/// Maximum headers copied from a JS `Headers` object.
const MAX_CACHE_HEADERS: usize = 512;
/// Maximum requests passed to `Cache.addAll`.
const MAX_ADD_ALL_REQUESTS: usize = 1024;

/// Per-page / per-worker Cache API binding state.
#[derive(Debug, Default)]
pub(super) struct CacheApiState {
    storage: RefCell<Option<(Value, HostRoot)>>,
    caches: RefCell<HashMap<ObjectId, Vec<u16>>>,
}

/// Install `CacheStorage`, `Cache`, and the global `caches` accessor.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_interface(
        agent,
        CACHE_STORAGE,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "open", cs_open, 1)?;
            define_method(agent, proto, "has", cs_has, 1)?;
            define_method(agent, proto, "delete", cs_delete, 1)?;
            define_method(agent, proto, "keys", cs_keys, 0)?;
            define_method(agent, proto, "match", cs_match, 1)
        },
    )?;

    install_interface(
        agent,
        CACHE,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "match", cache_match, 1)?;
            define_method(agent, proto, "matchAll", cache_match_all, 0)?;
            define_method(agent, proto, "add", cache_add, 1)?;
            define_method(agent, proto, "addAll", cache_add_all, 1)?;
            define_method(agent, proto, "put", cache_put, 2)?;
            define_method(agent, proto, "delete", cache_delete, 1)?;
            define_method(agent, proto, "keys", cache_keys, 0)
        },
    )?;

    let global = agent.intrinsics.global;
    let get = Value::object(agent.new_native_function(caches_getter, "get caches", 0)?);
    let key = agent.heap.key("caches")?;
    agent.define_property_or_throw(
        global,
        key,
        PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
    )
}

fn caches_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let _ = page_profile(agent)?;
    with_page(agent, |agent, page| {
        if let Some((storage, _)) = page.cache_api.storage.borrow().as_ref() {
            return Ok(*storage);
        }
        let proto = prototype(agent, CACHE_STORAGE)?;
        let obj = Value::object(agent.new_object_with(Some(proto))?);
        let root = agent.root(obj)?;
        *page.cache_api.storage.borrow_mut() = Some((obj, root));
        Ok(obj)
    })
}

fn resolved_promise(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    agent.resolve_host_promise(promise, value)?;
    Ok(Value::object(promise))
}

fn rejected_promise(agent: &mut Agent, reason: Value) -> JsResult<Value> {
    let promise = agent.new_host_promise()?;
    agent.reject_host_promise(promise, reason);
    Ok(Value::object(promise))
}

fn cache_error_to_value(agent: &mut Agent, err: &CacheError) -> JsResult<Value> {
    match err {
        CacheError::QuotaExceeded => {
            dom_exception::new(agent, "QuotaExceededError", "cache storage quota exceeded")
        }
        CacheError::TypeError(msg) => {
            let err = agent.throw(ErrorKind::TypeError, msg);
            match err {
                Abrupt::Throw(v) => Ok(v),
                other => Err(other),
            }
        }
        CacheError::NotFound(msg) => dom_exception::new(agent, "NotFoundError", msg),
        CacheError::Io(msg) => dom_exception::new(agent, "UnknownError", msg),
    }
}

fn value_to_bool(agent: &Agent, value: Value) -> bool {
    if value.is_nullish() || value == Value::FALSE {
        return false;
    }
    if value == Value::TRUE {
        return true;
    }
    if let Some(n) = value.as_number() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(s) = value.as_string() {
        return !agent.heap.string(s).is_empty();
    }
    true
}

fn to_units(agent: &mut Agent, value: Value) -> JsResult<Vec<u16>> {
    Ok(to_dom_string(agent, value, DomStringConversion::Default)?
        .as_units()
        .to_vec())
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}

fn wrap_cache(agent: &mut Agent, name: Vec<u16>) -> JsResult<Value> {
    let proto = prototype(agent, CACHE)?;
    let obj = agent.new_object_with(Some(proto))?;
    with_page(agent, |_, page| {
        page.cache_api.caches.borrow_mut().insert(obj, name);
        Ok(Value::object(obj))
    })
}

fn get_cache_name(agent: &mut Agent, this: Value) -> JsResult<Vec<u16>> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a Cache receiver");
    };
    with_page(agent, |agent, page| {
        let caches = page.cache_api.caches.borrow();
        let Some(name) = caches.get(&obj) else {
            return agent.type_error("expected a Cache receiver");
        };
        Ok(name.clone())
    })
}

fn extract_headers_from_js(
    agent: &mut Agent,
    headers_val: Value,
) -> JsResult<Vec<(String, String)>> {
    let Some(headers_obj) = headers_val.as_object() else {
        return Ok(Vec::new());
    };
    let entries_key = agent.heap.key("entries")?;
    let entries_fn = agent.get(headers_obj, entries_key)?;
    if !agent.is_callable(entries_fn) {
        return Ok(Vec::new());
    }
    let iter_val = agent.call(entries_fn, headers_val, &[])?;
    let Some(iter_obj) = iter_val.as_object() else {
        return Ok(Vec::new());
    };
    let next_key = agent.heap.key("next")?;
    let next_fn = agent.get(iter_obj, next_key)?;
    if !agent.is_callable(next_fn) {
        return Ok(Vec::new());
    }
    let done_key = agent.heap.key("done")?;
    let value_key = agent.heap.key("value")?;
    let mut out = Vec::new();
    for _ in 0..MAX_CACHE_HEADERS {
        agent.check_native_work()?;
        let step = agent.call(next_fn, iter_val, &[])?;
        let Some(step_obj) = step.as_object() else {
            break;
        };
        if agent.get(step_obj, done_key)? == Value::TRUE {
            break;
        }
        let pair = agent.get(step_obj, value_key)?;
        let Some(pair_obj) = pair.as_object() else {
            break;
        };
        let k_val = agent.get(pair_obj, PropertyKey::Index(0))?;
        let v_val = agent.get(pair_obj, PropertyKey::Index(1))?;
        let k = to_lossy(agent, k_val)?;
        let v = to_lossy(agent, v_val)?;
        out.push((k, v));
    }
    Ok(out)
}

fn resolve_url_against_page(agent: &mut Agent, raw: &str) -> JsResult<String> {
    if let Ok(u) = rustic_url::Url::parse(raw, None) {
        return Ok(u.serialize());
    }
    let base = with_page(agent, |_, page| {
        Ok(page
            .fetch
            .borrow()
            .as_ref()
            .and_then(|host| host.base_url()))
    })?;
    if let Some(base) = base {
        if let Ok(u) = rustic_url::Url::parse(raw, Some(&base)) {
            return Ok(u.serialize());
        }
    }
    Ok(raw.to_owned())
}

fn js_to_cache_request(agent: &mut Agent, input: Value) -> JsResult<CacheRequest> {
    if let Some(obj) = input.as_object() {
        let req_proto = prototype(agent, "Request")?;
        if is_proto_instance(agent, obj, req_proto)? {
            let url_k = agent.heap.key("url")?;
            let method_k = agent.heap.key("method")?;
            let headers_k = agent.heap.key("headers")?;
            let url_v = agent.get(obj, url_k)?;
            let method_v = agent.get(obj, method_k)?;
            let url = to_lossy(agent, url_v)?;
            let method = to_lossy(agent, method_v)?;
            let headers_val = agent.get(obj, headers_k)?;
            let headers = extract_headers_from_js(agent, headers_val)?;
            return Ok(CacheRequest::new(url, method, headers));
        }
    }
    let raw = to_lossy(agent, input)?;
    let url = resolve_url_against_page(agent, &raw)?;
    Ok(CacheRequest::get(url))
}

fn js_to_cache_response(agent: &mut Agent, input: Value) -> JsResult<CacheResponse> {
    let Some(obj) = input.as_object() else {
        return agent.type_error("Cache.put requires a Response object");
    };
    let resp_proto = prototype(agent, "Response")?;
    if !is_proto_instance(agent, obj, resp_proto)? {
        return agent.type_error("Cache.put requires a Response object");
    }
    let used_k = agent.heap.key("bodyUsed")?;
    if agent.get(obj, used_k)? == Value::TRUE {
        return agent.type_error("Response body is already used");
    }
    let status_k = agent.heap.key("status")?;
    let status_text_k = agent.heap.key("statusText")?;
    let url_k = agent.heap.key("url")?;
    let type_k = agent.heap.key("type")?;
    let headers_k = agent.heap.key("headers")?;

    let status = agent.get(obj, status_k)?.as_number().unwrap_or(200.0) as u16;
    let st_v = agent.get(obj, status_text_k)?;
    let url_v = agent.get(obj, url_k)?;
    let type_v = agent.get(obj, type_k)?;
    let status_text = to_lossy(agent, st_v)?;
    let url = to_lossy(agent, url_v)?;
    let resp_type_str = to_lossy(agent, type_v)?;
    let response_type = match resp_type_str.as_str() {
        "basic" => CacheResponseType::Basic,
        "cors" => CacheResponseType::Cors,
        "opaque" => CacheResponseType::Opaque,
        "opaqueredirect" => CacheResponseType::OpaqueRedirect,
        "error" => CacheResponseType::Error,
        _ => CacheResponseType::Default,
    };
    let headers_val = agent.get(obj, headers_k)?;
    let headers = extract_headers_from_js(agent, headers_val)?;

    // Consume the body via `response.arrayBuffer()`.
    let ab_k = agent.heap.key("arrayBuffer")?;
    let ab_fn = agent.get(obj, ab_k)?;
    let body = if agent.is_callable(ab_fn) {
        let p_val = agent.call(ab_fn, input, &[])?;
        let Some(p_obj) = p_val.as_object() else {
            return agent.type_error("failed to read response body");
        };
        if agent.promise_rejected(p_obj) == Some(true) {
            return agent.type_error("failed to read response body");
        }
        match agent.promise_result(p_obj).and_then(Value::as_object) {
            Some(buf_obj) => agent
                .array_buffer_bytes(buf_obj)
                .map(|b| b.to_vec())
                .unwrap_or_default(),
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };

    Ok(CacheResponse {
        url,
        status,
        status_text,
        headers,
        body,
        response_type,
    })
}

fn cache_response_to_js(agent: &mut Agent, resp: &CacheResponse) -> JsResult<Value> {
    let global = agent.intrinsics.global;
    let resp_k = agent.heap.key("Response")?;
    let resp_ctor = agent.get(global, resp_k)?;

    let body_val = if resp.body.is_empty() || matches!(resp.status, 101 | 204 | 205 | 304) {
        Value::NULL
    } else {
        agent.new_web_uint8_array(global, &resp.body)?
    };

    let init = agent.new_object()?;
    let sk = agent.heap.key("status")?;
    let stk = agent.heap.key("statusText")?;
    let hk = agent.heap.key("headers")?;
    agent.create_data_property_or_throw(init, sk, Value::number(f64::from(resp.status)))?;
    let st_val = agent.string(&resp.status_text)?;
    agent.create_data_property_or_throw(init, stk, st_val)?;

    let headers_arr = agent.new_array()?;
    for (idx, (k, v)) in resp.headers.iter().enumerate() {
        let pair = agent.new_array()?;
        let kv = agent.string(k)?;
        let vv = agent.string(v)?;
        agent.create_data_property_or_throw(pair, PropertyKey::Index(0), kv)?;
        agent.create_data_property_or_throw(pair, PropertyKey::Index(1), vv)?;
        agent.create_data_property_or_throw(
            headers_arr,
            PropertyKey::Index(u32::try_from(idx).unwrap_or(u32::MAX)),
            Value::object(pair),
        )?;
    }
    agent.create_data_property_or_throw(init, hk, Value::object(headers_arr))?;

    agent.construct(resp_ctor, &[body_val, Value::object(init)])
}

fn cache_request_to_js(agent: &mut Agent, req: &CacheRequest) -> JsResult<Value> {
    let global = agent.intrinsics.global;
    let req_k = agent.heap.key("Request")?;
    let req_ctor = agent.get(global, req_k)?;
    let url_val = agent.string(&req.url)?;

    let init = agent.new_object()?;
    let mk = agent.heap.key("method")?;
    let mv = agent.string(&req.method)?;
    agent.create_data_property_or_throw(init, mk, mv)?;
    if !req.headers.is_empty() {
        let hk = agent.heap.key("headers")?;
        let headers_arr = agent.new_array()?;
        for (idx, (k, v)) in req.headers.iter().enumerate() {
            let pair = agent.new_array()?;
            let kv = agent.string(k)?;
            let vv = agent.string(v)?;
            agent.create_data_property_or_throw(pair, PropertyKey::Index(0), kv)?;
            agent.create_data_property_or_throw(pair, PropertyKey::Index(1), vv)?;
            agent.create_data_property_or_throw(
                headers_arr,
                PropertyKey::Index(u32::try_from(idx).unwrap_or(u32::MAX)),
                Value::object(pair),
            )?;
        }
        agent.create_data_property_or_throw(init, hk, Value::object(headers_arr))?;
    }
    agent.construct(req_ctor, &[url_val, Value::object(init)])
}

fn parse_query_options(
    agent: &mut Agent,
    value: Value,
    with_cache_name: bool,
) -> JsResult<CacheQueryOptions> {
    let mut opts = CacheQueryOptions::default();
    let Some(obj) = value.as_object() else {
        return Ok(opts);
    };
    let is_k = agent.heap.key("ignoreSearch")?;
    let im_k = agent.heap.key("ignoreMethod")?;
    let iv_k = agent.heap.key("ignoreVary")?;
    let is_v = agent.get(obj, is_k)?;
    let im_v = agent.get(obj, im_k)?;
    let iv_v = agent.get(obj, iv_k)?;
    opts.ignore_search = value_to_bool(agent, is_v);
    opts.ignore_method = value_to_bool(agent, im_v);
    opts.ignore_vary = value_to_bool(agent, iv_v);
    if with_cache_name {
        let cn_k = agent.heap.key("cacheName")?;
        let cn_v = agent.get(obj, cn_k)?;
        if cn_v != Value::UNDEFINED {
            opts.cache_name = Some(to_units(agent, cn_v)?);
        }
    }
    Ok(opts)
}

fn is_proto_instance(agent: &mut Agent, obj: ObjectId, target_proto: ObjectId) -> JsResult<bool> {
    let mut cur = Some(obj);
    for _ in 0..32 {
        let Some(o) = cur else {
            break;
        };
        let proto = agent.get_prototype_of(o)?;
        if proto == Some(target_proto) {
            return Ok(true);
        }
        cur = proto;
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// CacheStorage methods
// ---------------------------------------------------------------------------

fn cs_open(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(&name_arg) = args.first() else {
        let err = match agent.throw(ErrorKind::TypeError, "CacheStorage.open requires cacheName") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = to_units(agent, name_arg)?;
    match profile.borrow_mut().open_cache(&key, name.clone()) {
        Ok(()) => {
            let cache_obj = wrap_cache(agent, name)?;
            resolved_promise(agent, cache_obj)
        }
        Err(err) => {
            let reason = cache_error_to_value(agent, &err)?;
            rejected_promise(agent, reason)
        }
    }
}

fn cs_has(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(&name_arg) = args.first() else {
        let err = match agent.throw(ErrorKind::TypeError, "CacheStorage.has requires cacheName") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = to_units(agent, name_arg)?;
    let exists = profile.borrow().caches().has_cache(&key, &name);
    resolved_promise(agent, Value::boolean(exists))
}

fn cs_delete(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(&name_arg) = args.first() else {
        let err = match agent.throw(
            ErrorKind::TypeError,
            "CacheStorage.delete requires cacheName",
        ) {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let name = to_units(agent, name_arg)?;
    match profile.borrow_mut().caches_mut().delete_cache(&key, &name) {
        Ok(deleted) => resolved_promise(agent, Value::boolean(deleted)),
        Err(err) => {
            let reason = cache_error_to_value(agent, &err)?;
            rejected_promise(agent, reason)
        }
    }
}

fn cs_keys(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let names = profile.borrow().caches().list_caches(&key);
    let arr = agent.new_array()?;
    for (i, name) in names.iter().enumerate() {
        let s = from_dom_units(agent, name)?;
        agent.create_data_property_or_throw(
            arr,
            PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
            s,
        )?;
    }
    resolved_promise(agent, Value::object(arr))
}

fn cs_match(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(&req_arg) = args.first() else {
        let err = match agent.throw(ErrorKind::TypeError, "CacheStorage.match requires request") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let req = match js_to_cache_request(agent, req_arg) {
        Ok(r) => r,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let opts = parse_query_options(
        agent,
        args.get(1).copied().unwrap_or(Value::UNDEFINED),
        true,
    )?;
    let matched = profile.borrow().caches().match_storage(&key, &req, &opts);
    match matched {
        Some(resp) => {
            let js_resp = cache_response_to_js(agent, &resp)?;
            resolved_promise(agent, js_resp)
        }
        None => resolved_promise(agent, Value::UNDEFINED),
    }
}

// ---------------------------------------------------------------------------
// Cache methods
// ---------------------------------------------------------------------------

fn cache_match(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let cache_name = get_cache_name(agent, this)?;
    let Some(&req_arg) = args.first() else {
        let err = match agent.throw(ErrorKind::TypeError, "Cache.match requires request") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let req = match js_to_cache_request(agent, req_arg) {
        Ok(r) => r,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let opts = parse_query_options(
        agent,
        args.get(1).copied().unwrap_or(Value::UNDEFINED),
        false,
    )?;
    let matched = profile
        .borrow()
        .caches()
        .cache_match(&key, &cache_name, &req, &opts);
    match matched {
        Ok(Some(resp)) => {
            let js_resp = cache_response_to_js(agent, &resp)?;
            resolved_promise(agent, js_resp)
        }
        Ok(None) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            let reason = cache_error_to_value(agent, &err)?;
            rejected_promise(agent, reason)
        }
    }
}

fn cache_match_all(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let cache_name = get_cache_name(agent, this)?;
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let req = match args.first().copied() {
        None | Some(Value::UNDEFINED) => None,
        Some(v) => match js_to_cache_request(agent, v) {
            Ok(r) => Some(r),
            Err(Abrupt::Throw(e)) => return rejected_promise(agent, e),
            Err(other) => return Err(other),
        },
    };
    let opts = parse_query_options(
        agent,
        args.get(1).copied().unwrap_or(Value::UNDEFINED),
        false,
    )?;
    let responses =
        match profile
            .borrow()
            .caches()
            .cache_match_all(&key, &cache_name, req.as_ref(), &opts)
        {
            Ok(list) => list,
            Err(err) => {
                let reason = cache_error_to_value(agent, &err)?;
                return rejected_promise(agent, reason);
            }
        };
    let arr = agent.new_array()?;
    for (i, resp) in responses.iter().enumerate() {
        let js_resp = cache_response_to_js(agent, resp)?;
        agent.create_data_property_or_throw(
            arr,
            PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
            js_resp,
        )?;
    }
    resolved_promise(agent, Value::object(arr))
}

fn cache_put(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let cache_name = get_cache_name(agent, this)?;
    if args.len() < 2 {
        let err = match agent.throw(
            ErrorKind::TypeError,
            "Cache.put requires request and response",
        ) {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    }
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let req = match js_to_cache_request(agent, args[0]) {
        Ok(r) => r,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let resp = match js_to_cache_response(agent, args[1]) {
        Ok(r) => r,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    match profile.borrow_mut().cache_put(&key, &cache_name, req, resp) {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            let reason = cache_error_to_value(agent, &err)?;
            rejected_promise(agent, reason)
        }
    }
}

fn fetch_for_cache(
    agent: &mut Agent,
    req_arg: Value,
) -> JsResult<Result<(CacheRequest, CacheResponse), Value>> {
    let req = match js_to_cache_request(agent, req_arg) {
        Ok(r) => r,
        Err(Abrupt::Throw(v)) => return Ok(Err(v)),
        Err(other) => return Err(other),
    };
    let global = agent.intrinsics.global;
    let fetch_k = agent.heap.key("fetch")?;
    let fetch_fn = agent.get(global, fetch_k)?;
    if !agent.is_callable(fetch_fn) {
        let err = match agent.throw(ErrorKind::TypeError, "fetch is unavailable") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return Ok(Err(err));
    }
    let p_val = agent.call(fetch_fn, Value::UNDEFINED, &[req_arg])?;
    let Some(p_obj) = p_val.as_object() else {
        let err = match agent.throw(ErrorKind::TypeError, "fetch did not return a Promise") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return Ok(Err(err));
    };
    if agent.promise_rejected(p_obj) == Some(true) {
        let reason = agent.promise_result(p_obj).unwrap_or(Value::UNDEFINED);
        return Ok(Err(reason));
    }
    let Some(resp_val) = agent.promise_result(p_obj) else {
        let err = match agent.throw(ErrorKind::TypeError, "fetch response pending") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return Ok(Err(err));
    };
    let resp = match js_to_cache_response(agent, resp_val) {
        Ok(r) => r,
        Err(Abrupt::Throw(v)) => return Ok(Err(v)),
        Err(other) => return Err(other),
    };
    if !(200..300).contains(&resp.status) {
        let err = match agent.throw(
            ErrorKind::TypeError,
            "Cache.add/addAll requires a 2xx response",
        ) {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return Ok(Err(err));
    }
    Ok(Ok((req, resp)))
}

fn cache_add(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let cache_name = get_cache_name(agent, this)?;
    let Some(&req_arg) = args.first() else {
        let err = match agent.throw(ErrorKind::TypeError, "Cache.add requires request") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let (req, resp) = match fetch_for_cache(agent, req_arg)? {
        Ok(pair) => pair,
        Err(reason) => return rejected_promise(agent, reason),
    };
    match profile.borrow_mut().cache_put(&key, &cache_name, req, resp) {
        Ok(()) => resolved_promise(agent, Value::UNDEFINED),
        Err(err) => {
            let reason = cache_error_to_value(agent, &err)?;
            rejected_promise(agent, reason)
        }
    }
}

fn cache_add_all(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let cache_name = get_cache_name(agent, this)?;
    let Some(list_obj) = args.first().copied().and_then(Value::as_object) else {
        let err = match agent.throw(ErrorKind::TypeError, "Cache.addAll requires an array") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let len_k = agent.heap.key("length")?;
    let len =
        (agent.get(list_obj, len_k)?.as_number().unwrap_or(0.0) as usize).min(MAX_ADD_ALL_REQUESTS);
    let mut fetched = Vec::with_capacity(len.min(64));
    for i in 0..len {
        agent.check_native_work()?;
        let item = agent.get(list_obj, PropertyKey::Index(i as u32))?;
        match fetch_for_cache(agent, item)? {
            Ok(pair) => fetched.push(pair),
            Err(reason) => return rejected_promise(agent, reason),
        }
    }
    for (req, resp) in fetched {
        if let Err(err) = profile.borrow_mut().cache_put(&key, &cache_name, req, resp) {
            let reason = cache_error_to_value(agent, &err)?;
            return rejected_promise(agent, reason);
        }
    }
    resolved_promise(agent, Value::UNDEFINED)
}

fn cache_delete(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let cache_name = get_cache_name(agent, this)?;
    let Some(&req_arg) = args.first() else {
        let err = match agent.throw(ErrorKind::TypeError, "Cache.delete requires request") {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, err);
    };
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let req = match js_to_cache_request(agent, req_arg) {
        Ok(r) => r,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let opts = parse_query_options(
        agent,
        args.get(1).copied().unwrap_or(Value::UNDEFINED),
        false,
    )?;
    match profile
        .borrow_mut()
        .caches_mut()
        .cache_delete(&key, &cache_name, &req, &opts)
    {
        Ok(deleted) => resolved_promise(agent, Value::boolean(deleted)),
        Err(err) => {
            let reason = cache_error_to_value(agent, &err)?;
            rejected_promise(agent, reason)
        }
    }
}

fn cache_keys(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let cache_name = get_cache_name(agent, this)?;
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let req = match args.first().copied() {
        None | Some(Value::UNDEFINED) => None,
        Some(v) => match js_to_cache_request(agent, v) {
            Ok(r) => Some(r),
            Err(Abrupt::Throw(e)) => return rejected_promise(agent, e),
            Err(other) => return Err(other),
        },
    };
    let opts = parse_query_options(
        agent,
        args.get(1).copied().unwrap_or(Value::UNDEFINED),
        false,
    )?;
    let requests =
        match profile
            .borrow()
            .caches()
            .cache_keys(&key, &cache_name, req.as_ref(), &opts)
        {
            Ok(list) => list,
            Err(err) => {
                let reason = cache_error_to_value(agent, &err)?;
                return rejected_promise(agent, reason);
            }
        };
    let arr = agent.new_array()?;
    for (i, r) in requests.iter().enumerate() {
        let js_req = cache_request_to_js(agent, r)?;
        agent.create_data_property_or_throw(
            arr,
            PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
            js_req,
        )?;
    }
    resolved_promise(agent, Value::object(arr))
}
