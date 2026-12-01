//! W3C Service Workers §4 & WHATWG Storage Standard §4 bindings:
//! - `navigator.serviceWorker` (`ServiceWorkerContainer`)
//! - `ServiceWorkerRegistration`, `ServiceWorker`
//! - `ServiceWorkerGlobalScope`, `ExtendableEvent`, `FetchEvent`, `Clients`, `Client`
//! - `navigator.storage` (`StorageManager`: `estimate()`, `persist()`, `persisted()`)
//! - [`intercept_service_worker_fetch`] for dispatching `FetchEvent` to the
//!   controlling active Service Worker.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rustic_js::runtime::{
    Abrupt, Agent, ErrorKind, HostRoot, JsResult, ObjectId, PropertyDescriptor, PropertyKey, Value,
};
use rustic_storage::sw::{
    RegistrationOptions, ServiceWorkerRegistration, ServiceWorkerState, SwError,
    UpdateViaCacheMode, WorkerType,
};
use rustic_url::Url;

use super::events::{self, define_method, fire_at_object, message_event};
use super::fetch::{ScriptRequest, ScriptResponse};
use super::structured_clone;
use super::workers::{
    WorkerKind, WorkerLimits, WorkerScheduler, WorkerScriptType, evaluate_worker_script,
    fetch_script_text, gather_parent_context, spawn_worker_agent,
};
use super::{illegal_constructor, install_interface, page_profile, prototype, with_page};
use crate::dom_exception;
use crate::webidl::{DomStringConversion, to_dom_string};

const SW_CONTAINER: &str = "ServiceWorkerContainer";
const SW_REGISTRATION: &str = "ServiceWorkerRegistration";
const SERVICE_WORKER: &str = "ServiceWorker";
const SW_GLOBAL_SCOPE: &str = "ServiceWorkerGlobalScope";
const EXTENDABLE_EVENT: &str = "ExtendableEvent";
const FETCH_EVENT: &str = "FetchEvent";
const CLIENTS: &str = "Clients";
const CLIENT: &str = "Client";
const STORAGE_MANAGER: &str = "StorageManager";

/// Live Service Worker runtime hosted by a page (keyed by normalized scope URL).
struct ActiveServiceWorker {
    agent: Agent,
    scheduler: Rc<WorkerScheduler>,
    sw_context: Rc<SwGlobalContext>,
}

/// Shared state inside a `ServiceWorkerGlobalScope` agent.
struct SwGlobalContext {
    skip_waiting: Cell<bool>,
    clients_claimed: Cell<bool>,
    /// Promises passed to `ExtendableEvent.waitUntil(p)` during the current event.
    wait_until_promises: RefCell<Vec<ObjectId>>,
    /// Response or Promise passed to `FetchEvent.respondWith(r)` during the current fetch event.
    fetch_response: RefCell<Option<Value>>,
    /// The `Request` object for the currently dispatched `FetchEvent`.
    current_fetch_request: Cell<Value>,
    /// Client URL reported by `clients.matchAll()`.
    client_url: RefCell<String>,
    /// Event handler properties on `ServiceWorkerGlobalScope`.
    handlers: RefCell<HashMap<&'static str, Value>>,
}

impl Default for SwGlobalContext {
    fn default() -> Self {
        Self {
            skip_waiting: Cell::new(false),
            clients_claimed: Cell::new(false),
            wait_until_promises: RefCell::new(Vec::new()),
            fetch_response: RefCell::new(None),
            current_fetch_request: Cell::new(Value::NULL),
            client_url: RefCell::new(String::new()),
            handlers: RefCell::new(HashMap::new()),
        }
    }
}

impl std::fmt::Debug for SwGlobalContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwGlobalContext")
            .field("skip_waiting", &self.skip_waiting.get())
            .field("clients_claimed", &self.clients_claimed.get())
            .finish()
    }
}

/// Per-page Service Worker and StorageManager binding state.
#[derive(Default)]
pub(super) struct ServiceWorkerStateMap {
    container: RefCell<Option<(Value, HostRoot)>>,
    storage_manager: RefCell<Option<(Value, HostRoot)>>,
    ready_promise: RefCell<Option<(ObjectId, HostRoot, bool)>>,
    /// Normalized scope URL of the controlling active Service Worker (if any).
    controller_scope: RefCell<Option<String>>,
    /// Active SW agents keyed by normalized scope URL.
    runtimes: RefCell<HashMap<String, ActiveServiceWorker>>,
    /// JS `ServiceWorkerRegistration` object -> normalized scope URL.
    registrations: RefCell<HashMap<ObjectId, String>>,
    /// JS `ServiceWorker` object -> `(normalized scope URL, script URL, state)`.
    workers: RefCell<HashMap<ObjectId, (String, String, ServiceWorkerState)>>,
    /// Event handler properties on container / registration / worker objects.
    handlers: RefCell<HashMap<(ObjectId, &'static str), Value>>,
    /// Populated ONLY inside a `ServiceWorkerGlobalScope` agent.
    sw_global: RefCell<Option<Rc<SwGlobalContext>>>,
}

impl std::fmt::Debug for ServiceWorkerStateMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceWorkerStateMap")
            .field("runtimes", &self.runtimes.borrow().len())
            .field("controller", &self.controller_scope.borrow())
            .finish()
    }
}

/// Install `ServiceWorkerContainer`, `ServiceWorkerRegistration`, `ServiceWorker`,
/// `StorageManager`, and wire `navigator.serviceWorker` and `navigator.storage`.
pub(super) fn install(agent: &mut Agent) -> JsResult<()> {
    install_storage_manager_interface(agent)?;

    install_interface(
        agent,
        SERVICE_WORKER,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("scriptURL", "get scriptURL", sw_script_url),
            ("state", "get state", sw_state),
        ],
        |agent, proto| {
            define_method(agent, proto, "postMessage", sw_post_message, 1)?;
            define_handler_prop(
                agent,
                proto,
                "onstatechange",
                get_onstatechange,
                set_onstatechange,
            )?;
            define_handler_prop(agent, proto, "onerror", get_onerror, set_onerror)
        },
    )?;

    install_interface(
        agent,
        SW_REGISTRATION,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("installing", "get installing", reg_installing),
            ("waiting", "get waiting", reg_waiting),
            ("active", "get active", reg_active),
            ("scope", "get scope", reg_scope),
            ("updateViaCache", "get updateViaCache", reg_update_via_cache),
        ],
        |agent, proto| {
            define_method(agent, proto, "update", reg_update, 0)?;
            define_method(agent, proto, "unregister", reg_unregister, 0)?;
            define_handler_prop(
                agent,
                proto,
                "onupdatefound",
                get_onupdatefound,
                set_onupdatefound,
            )
        },
    )?;

    install_interface(
        agent,
        SW_CONTAINER,
        Some(events::TARGET),
        illegal_constructor,
        0,
        &[
            ("controller", "get controller", container_controller),
            ("ready", "get ready", container_ready),
        ],
        |agent, proto| {
            define_method(agent, proto, "register", container_register, 1)?;
            define_method(
                agent,
                proto,
                "getRegistration",
                container_get_registration,
                0,
            )?;
            define_method(
                agent,
                proto,
                "getRegistrations",
                container_get_registrations,
                0,
            )?;
            define_handler_prop(
                agent,
                proto,
                "oncontrollerchange",
                get_oncontrollerchange,
                set_oncontrollerchange,
            )?;
            define_handler_prop(agent, proto, "onmessage", get_onmessage, set_onmessage)
        },
    )?;

    // Define `navigator.serviceWorker` and `navigator.storage` on Navigator.prototype.
    let nav_proto = prototype(agent, "Navigator")?;
    let sw_get = Value::object(agent.new_native_function(
        navigator_service_worker_getter,
        "get serviceWorker",
        0,
    )?);
    let sw_key = agent.heap.key("serviceWorker")?;
    agent.define_property_or_throw(
        nav_proto,
        sw_key,
        PropertyDescriptor::accessor(sw_get, Value::UNDEFINED, true, true),
    )?;

    let st_get =
        Value::object(agent.new_native_function(navigator_storage_getter, "get storage", 0)?);
    let st_key = agent.heap.key("storage")?;
    agent.define_property_or_throw(
        nav_proto,
        st_key,
        PropertyDescriptor::accessor(st_get, Value::UNDEFINED, true, true),
    )
}

/// Install `StorageManager` interface (used in both Window and Worker realms).
pub(super) fn install_storage_manager_interface(agent: &mut Agent) -> JsResult<()> {
    if agent.host_interface_prototype(STORAGE_MANAGER).is_some() {
        return Ok(());
    }
    install_interface(
        agent,
        STORAGE_MANAGER,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "estimate", storage_estimate, 0)?;
            define_method(agent, proto, "persist", storage_persist, 0)?;
            define_method(agent, proto, "persisted", storage_persisted, 0)
        },
    )
}

/// Attach a `storage` (`StorageManager`) getter onto a `WorkerNavigator` object.
pub(super) fn install_storage_manager_on(agent: &mut Agent, nav_obj: ObjectId) -> JsResult<()> {
    install_storage_manager_interface(agent)?;
    let get =
        Value::object(agent.new_native_function(navigator_storage_getter, "get storage", 0)?);
    let key = agent.heap.key("storage")?;
    agent.define_property_or_throw(
        nav_obj,
        key,
        PropertyDescriptor::accessor(get, Value::UNDEFINED, true, true),
    )
}

// ---------------------------------------------------------------------------
// navigator.storage (StorageManager)
// ---------------------------------------------------------------------------

fn navigator_storage_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        if super::privacy::should_gate_secure_context_member(page) {
            return Ok(Value::UNDEFINED);
        }
        if let Some((obj, _)) = page.service_worker.storage_manager.borrow().as_ref() {
            return Ok(*obj);
        }
        let proto = prototype(agent, STORAGE_MANAGER)?;
        let obj = Value::object(agent.new_object_with(Some(proto))?);
        let root = agent.root(obj)?;
        *page.service_worker.storage_manager.borrow_mut() = Some((obj, root));
        Ok(obj)
    })
}

fn storage_estimate(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let est = profile.borrow().estimate(&key);
    let obj = agent.new_object()?;
    let usage_k = agent.heap.key("usage")?;
    let quota_k = agent.heap.key("quota")?;
    let details_k = agent.heap.key("usageDetails")?;
    agent.create_data_property_or_throw(obj, usage_k, Value::number(est.usage as f64))?;
    agent.create_data_property_or_throw(obj, quota_k, Value::number(est.quota as f64))?;

    let details = agent.new_object()?;
    for (name, val) in [
        ("indexedDB", est.usage_details.indexed_db),
        ("caches", est.usage_details.caches),
        (
            "serviceWorkerRegistrations",
            est.usage_details.service_workers,
        ),
        ("localStorage", est.usage_details.local_storage),
    ] {
        let k = agent.heap.key(name)?;
        agent.create_data_property_or_throw(details, k, Value::number(val as f64))?;
    }
    agent.create_data_property_or_throw(obj, details_k, Value::object(details))?;
    resolved_promise(agent, Value::object(obj))
}

fn storage_persist(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let granted = profile.borrow_mut().persist(&key).unwrap_or(false);
    resolved_promise(agent, Value::boolean(granted))
}

fn storage_persisted(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let is_persisted = profile.borrow().persisted(&key);
    resolved_promise(agent, Value::boolean(is_persisted))
}

// ---------------------------------------------------------------------------
// navigator.serviceWorker (ServiceWorkerContainer)
// ---------------------------------------------------------------------------

fn navigator_service_worker_getter(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |agent, page| {
        if super::privacy::should_gate_secure_context_member(page) {
            return Ok(Value::UNDEFINED);
        }
        if let Some((obj, _)) = page.service_worker.container.borrow().as_ref() {
            return Ok(*obj);
        }
        let proto = prototype(agent, SW_CONTAINER)?;
        let obj = Value::object(agent.new_object_with(Some(proto))?);
        events::register_target(agent, obj)?;
        let root = agent.root(obj)?;
        *page.service_worker.container.borrow_mut() = Some((obj, root));
        Ok(obj)
    })
}

fn container_controller(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let scope_opt = with_page(agent, |_, page| {
        Ok(page.service_worker.controller_scope.borrow().clone())
    })?;
    let Some(scope) = scope_opt else {
        return Ok(Value::NULL);
    };
    let Ok((profile, key)) = page_profile(agent) else {
        return Ok(Value::NULL);
    };
    let active_info = profile
        .borrow()
        .service_workers()
        .get_registration(&key, &scope)
        .and_then(|r| r.active.as_ref())
        .map(|w| (w.script_url.clone(), w.state));
    match active_info {
        Some((script_url, state)) => wrap_service_worker(agent, scope, script_url, state),
        None => Ok(Value::NULL),
    }
}

fn container_ready(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let existing = with_page(agent, |_, page| {
        Ok(page
            .service_worker
            .ready_promise
            .borrow()
            .as_ref()
            .map(|(p, _, _)| *p))
    })?;
    if let Some(p) = existing {
        return Ok(Value::object(p));
    }

    let promise = agent.new_host_promise()?;
    let root = agent.root(Value::object(promise))?;
    let mut resolved = false;

    // If an active registration already matches this page URL, resolve immediately.
    if let Ok((profile, key)) = page_profile(agent) {
        let client_url = page_base_url_string(agent);
        let active_scope = client_url.and_then(|url| {
            profile
                .borrow()
                .service_workers()
                .match_registration(&key, &url)
                .filter(|r| r.active.is_some())
                .map(|r| r.scope_url.clone())
        });
        if let Some(scope) = active_scope {
            let reg_val = wrap_registration(agent, scope)?;
            agent.resolve_host_promise(promise, reg_val)?;
            resolved = true;
        }
    }

    with_page(agent, |_, page| {
        *page.service_worker.ready_promise.borrow_mut() = Some((promise, root, resolved));
        Ok(Value::object(promise))
    })
}

fn container_register(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(&url_arg) = args.first() else {
        let err = match agent.throw(
            ErrorKind::TypeError,
            "ServiceWorkerContainer.register requires scriptURL",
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

    let raw_script_url = to_lossy(agent, url_arg)?;
    let (resolved_script_url, fetch_host, _, blobs_snapshot) =
        match gather_parent_context(agent, &raw_script_url) {
            Ok(ctx) => ctx,
            Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
            Err(other) => return Err(other),
        };

    // Parse RegistrationOptions.
    let mut reg_opts = RegistrationOptions::default();
    let mut script_type = WorkerScriptType::Classic;
    if let Some(opts_obj) = args.get(1).copied().and_then(Value::as_object) {
        let sk = agent.heap.key("scope")?;
        let sv = agent.get(opts_obj, sk)?;
        if sv != Value::UNDEFINED {
            let raw_scope = to_lossy(agent, sv)?;
            let base = fetch_host.as_ref().and_then(|h| h.base_url());
            let resolved_scope = match &base {
                Some(b) => Url::parse(&raw_scope, Some(b))
                    .map(|u| u.serialize())
                    .unwrap_or(raw_scope),
                None => raw_scope,
            };
            reg_opts.scope_url = Some(resolved_scope);
        }
        let tk = agent.heap.key("type")?;
        let tv = agent.get(opts_obj, tk)?;
        if tv != Value::UNDEFINED {
            match to_lossy(agent, tv)?.as_str() {
                "classic" => {
                    reg_opts.script_type = WorkerType::Classic;
                    script_type = WorkerScriptType::Classic;
                }
                "module" => {
                    reg_opts.script_type = WorkerType::Module;
                    script_type = WorkerScriptType::Module;
                }
                other => {
                    let err = match agent.throw(
                        ErrorKind::TypeError,
                        &format!("invalid ServiceWorker type: {other}"),
                    ) {
                        Abrupt::Throw(v) => v,
                        other => return Err(other),
                    };
                    return rejected_promise(agent, err);
                }
            }
        }
        let uvc_k = agent.heap.key("updateViaCache")?;
        let uvc_v = agent.get(opts_obj, uvc_k)?;
        if uvc_v != Value::UNDEFINED {
            reg_opts.update_via_cache = match to_lossy(agent, uvc_v)?.as_str() {
                "imports" => UpdateViaCacheMode::Imports,
                "all" => UpdateViaCacheMode::All,
                "none" => UpdateViaCacheMode::None,
                other => {
                    let err = match agent.throw(
                        ErrorKind::TypeError,
                        &format!("invalid updateViaCache: {other}"),
                    ) {
                        Abrupt::Throw(v) => v,
                        other => return Err(other),
                    };
                    return rejected_promise(agent, err);
                }
            };
        }
    }

    // 1. Register in persistent ServiceWorkerStore.
    let reg = match profile
        .borrow_mut()
        .sw_register(&key, &resolved_script_url, reg_opts)
    {
        Ok(r) => r,
        Err(err) => {
            let reason = sw_error_to_value(agent, &err)?;
            return rejected_promise(agent, reason);
        }
    };
    let scope_url = reg.scope_url.clone();
    // Service Workers §4.3 Update: when the script cannot be fetched and the
    // registration has no older worker, the registration is removed again.
    let brand_new = reg.waiting.is_none() && reg.active.is_none();
    let forget_new = |profile: &Rc<RefCell<rustic_storage::Profile>>| {
        if brand_new {
            let _ = profile
                .borrow_mut()
                .service_workers_mut()
                .unregister(&key, &scope_url);
        }
    };

    // 2. Fetch the Service Worker script.
    let script_source =
        match fetch_script_text(&resolved_script_url, fetch_host.as_deref(), &blobs_snapshot) {
            Ok(src) => src,
            Err(msg) => {
                forget_new(&profile);
                let reason = match agent.throw(ErrorKind::TypeError, &msg) {
                    Abrupt::Throw(v) => v,
                    other => return Err(other),
                };
                return rejected_promise(agent, reason);
            }
        };

    // 3. Begin install (`Parsed -> Installing`).
    if let Err(err) = profile.borrow_mut().sw_begin_install(
        &key,
        &scope_url,
        Some(script_source.as_bytes().to_vec()),
    ) {
        forget_new(&profile);
        let reason = sw_error_to_value(agent, &err)?;
        return rejected_promise(agent, reason);
    }

    // 4. Spawn isolated ServiceWorkerGlobalScope agent and evaluate the script.
    let client_url = page_base_url_string(agent).unwrap_or_else(|| scope_url.clone());
    let (mut sw_agent, scheduler, _bridge) = match spawn_worker_agent(
        WorkerKind::Service,
        &resolved_script_url,
        "",
        script_type,
        WorkerLimits::default(),
        fetch_host.clone(),
        Some((Rc::clone(&profile), key.clone())),
        blobs_snapshot.clone(),
    ) {
        Ok(tuple) => tuple,
        Err(msg) => {
            let reason = match agent.throw(ErrorKind::TypeError, &msg) {
                Abrupt::Throw(v) => v,
                other => return Err(other),
            };
            return rejected_promise(agent, reason);
        }
    };
    let sw_ctx = install_sw_global_scope(&mut sw_agent, &client_url)?;

    if let Err(err_msg) = evaluate_worker_script(
        &mut sw_agent,
        &resolved_script_url,
        &script_source,
        script_type,
        fetch_host.as_deref(),
        &blobs_snapshot,
    ) {
        let _ = profile
            .borrow_mut()
            .service_workers_mut()
            .finish_install(&key, &scope_url, false);
        let reason = match agent.throw(ErrorKind::TypeError, &err_msg) {
            Abrupt::Throw(v) => v,
            other => return Err(other),
        };
        return rejected_promise(agent, reason);
    }
    let _ = sw_agent.run_jobs();

    // 5. Dispatch `install` ExtendableEvent and check `waitUntil` promises.
    let install_ok = dispatch_extendable_event(&mut sw_agent, &sw_ctx, "install")?;
    if let Err(err) = profile
        .borrow_mut()
        .service_workers_mut()
        .finish_install(&key, &scope_url, install_ok)
    {
        let reason = sw_error_to_value(agent, &err)?;
        return rejected_promise(agent, reason);
    }
    if !install_ok {
        let reason = dom_exception::new(
            agent,
            "AbortError",
            "ServiceWorker install event waitUntil promise rejected",
        )?;
        return rejected_promise(agent, reason);
    }

    // 6. Activate (`Installed -> Activating -> Activated`).
    let should_activate = reg.active.is_none() || sw_ctx.skip_waiting.get();
    if should_activate {
        if let Err(err) = profile
            .borrow_mut()
            .service_workers_mut()
            .begin_activate(&key, &scope_url)
        {
            let reason = sw_error_to_value(agent, &err)?;
            return rejected_promise(agent, reason);
        }
        let activate_ok = dispatch_extendable_event(&mut sw_agent, &sw_ctx, "activate")?;
        if let Err(err) = profile.borrow_mut().service_workers_mut().finish_activate(
            &key,
            &scope_url,
            activate_ok,
        ) {
            let reason = sw_error_to_value(agent, &err)?;
            return rejected_promise(agent, reason);
        }
        if activate_ok {
            let claimed = sw_ctx.clients_claimed.get();
            with_page(agent, |_, page| {
                page.service_worker.runtimes.borrow_mut().insert(
                    scope_url.clone(),
                    ActiveServiceWorker {
                        agent: sw_agent,
                        scheduler,
                        sw_context: sw_ctx,
                    },
                );
                if claimed {
                    *page.service_worker.controller_scope.borrow_mut() = Some(scope_url.clone());
                }
                Ok(())
            })?;

            if claimed {
                let container_val = with_page(agent, |_, page| {
                    Ok(page
                        .service_worker
                        .container
                        .borrow()
                        .as_ref()
                        .map(|(v, _)| *v))
                })?;
                if let Some(cv) = container_val {
                    let ev = events::state_event(agent, "controllerchange", false)?;
                    let _ = dispatch_sw_event(agent, cv, "controllerchange", ev);
                }
            }

            // Resolve `navigator.serviceWorker.ready` if pending.
            let pending_ready = with_page(agent, |_, page| {
                let mut slot = page.service_worker.ready_promise.borrow_mut();
                if let Some((p, _, resolved)) = slot.as_mut() {
                    if !*resolved {
                        *resolved = true;
                        return Ok(Some(*p));
                    }
                }
                Ok(None)
            })?;
            if let Some(p) = pending_ready {
                let reg_val = wrap_registration(agent, scope_url.clone())?;
                agent.resolve_host_promise(p, reg_val)?;
            }
        }
    }

    let reg_val = wrap_registration(agent, scope_url)?;
    resolved_promise(agent, reg_val)
}

fn container_get_registration(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let client_url = match args.first().copied() {
        Some(v) if v != Value::UNDEFINED => {
            let raw = to_lossy(agent, v)?;
            let base = page_base_url(agent);
            match &base {
                Some(b) => Url::parse(&raw, Some(b))
                    .map(|u| u.serialize())
                    .unwrap_or(raw),
                None => raw,
            }
        }
        _ => page_base_url_string(agent).unwrap_or_default(),
    };
    let matched_scope = profile
        .borrow()
        .service_workers()
        .match_registration(&key, &client_url)
        .map(|r| r.scope_url.clone());
    match matched_scope {
        Some(scope) => {
            let reg_val = wrap_registration(agent, scope)?;
            resolved_promise(agent, reg_val)
        }
        None => resolved_promise(agent, Value::UNDEFINED),
    }
}

fn container_get_registrations(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let scopes: Vec<String> = profile
        .borrow()
        .service_workers()
        .get_registrations(&key)
        .into_iter()
        .map(|r| r.scope_url.clone())
        .collect();
    let arr = agent.new_array()?;
    for (i, scope) in scopes.into_iter().enumerate() {
        let reg_val = wrap_registration(agent, scope)?;
        agent.create_data_property_or_throw(
            arr,
            PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
            reg_val,
        )?;
    }
    resolved_promise(agent, Value::object(arr))
}

// ---------------------------------------------------------------------------
// ServiceWorkerRegistration & ServiceWorker methods
// ---------------------------------------------------------------------------

fn wrap_registration(agent: &mut Agent, scope_url: String) -> JsResult<Value> {
    let proto = prototype(agent, SW_REGISTRATION)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;
    with_page(agent, |_, page| {
        page.service_worker
            .registrations
            .borrow_mut()
            .insert(obj, scope_url);
        Ok(val)
    })
}

fn get_reg_scope(agent: &mut Agent, this: Value) -> JsResult<String> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a ServiceWorkerRegistration receiver");
    };
    with_page(agent, |agent, page| {
        let regs = page.service_worker.registrations.borrow();
        let Some(scope) = regs.get(&obj) else {
            return agent.type_error("expected a ServiceWorkerRegistration receiver");
        };
        Ok(scope.clone())
    })
}

fn lookup_registration(agent: &mut Agent, scope: &str) -> Option<ServiceWorkerRegistration> {
    let Ok((profile, key)) = page_profile(agent) else {
        return None;
    };
    profile
        .borrow()
        .service_workers()
        .get_registration(&key, scope)
        .cloned()
}

fn wrap_service_worker(
    agent: &mut Agent,
    scope_url: String,
    script_url: String,
    state: ServiceWorkerState,
) -> JsResult<Value> {
    let proto = prototype(agent, SERVICE_WORKER)?;
    let obj = agent.new_object_with(Some(proto))?;
    let val = Value::object(obj);
    events::register_target(agent, val)?;
    with_page(agent, |_, page| {
        page.service_worker
            .workers
            .borrow_mut()
            .insert(obj, (scope_url, script_url, state));
        Ok(val)
    })
}

fn reg_scope(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let scope = get_reg_scope(agent, this)?;
    agent.string(&scope)
}

fn reg_update_via_cache(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let scope = get_reg_scope(agent, this)?;
    let mode = lookup_registration(agent, &scope)
        .map(|r| r.update_via_cache)
        .unwrap_or(UpdateViaCacheMode::Imports);
    agent.string(match mode {
        UpdateViaCacheMode::Imports => "imports",
        UpdateViaCacheMode::All => "all",
        UpdateViaCacheMode::None => "none",
    })
}

fn reg_installing(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let scope = get_reg_scope(agent, this)?;
    match lookup_registration(agent, &scope).and_then(|r| r.installing) {
        Some(w) => wrap_service_worker(agent, scope, w.script_url, w.state),
        None => Ok(Value::NULL),
    }
}

fn reg_waiting(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let scope = get_reg_scope(agent, this)?;
    match lookup_registration(agent, &scope).and_then(|r| r.waiting) {
        Some(w) => wrap_service_worker(agent, scope, w.script_url, w.state),
        None => Ok(Value::NULL),
    }
}

fn reg_active(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let scope = get_reg_scope(agent, this)?;
    match lookup_registration(agent, &scope).and_then(|r| r.active) {
        Some(w) => wrap_service_worker(agent, scope, w.script_url, w.state),
        None => Ok(Value::NULL),
    }
}

fn reg_update(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let scope = get_reg_scope(agent, this)?;
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let script_url = lookup_registration(agent, &scope).and_then(|r| {
        r.active
            .or(r.waiting)
            .or(r.installing)
            .map(|w| w.script_url)
    });
    if let Some(url) = script_url {
        let fetch_host = with_page(agent, |_, page| Ok(page.fetch.borrow().clone()))?;
        let empty_blobs = HashMap::new();
        if let Ok(source) = fetch_script_text(&url, fetch_host.as_deref(), &empty_blobs) {
            let _ = profile
                .borrow_mut()
                .sw_update(&key, &scope, Some(source.into_bytes()), 0);
        }
    }
    resolved_promise(agent, this)
}

fn reg_unregister(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let scope = get_reg_scope(agent, this)?;
    let (profile, key) = match page_profile(agent) {
        Ok(pair) => pair,
        Err(Abrupt::Throw(v)) => return rejected_promise(agent, v),
        Err(other) => return Err(other),
    };
    let removed = match profile
        .borrow_mut()
        .service_workers_mut()
        .unregister(&key, &scope)
    {
        Ok(b) => b,
        Err(err) => {
            let reason = sw_error_to_value(agent, &err)?;
            return rejected_promise(agent, reason);
        }
    };
    with_page(agent, |_, page| {
        page.service_worker.runtimes.borrow_mut().remove(&scope);
        let mut ctrl = page.service_worker.controller_scope.borrow_mut();
        if ctrl.as_deref() == Some(scope.as_str()) {
            *ctrl = None;
        }
        Ok(())
    })?;
    resolved_promise(agent, Value::boolean(removed))
}

fn sw_script_url(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a ServiceWorker receiver");
    };
    let url = with_page(agent, |agent, page| {
        let workers = page.service_worker.workers.borrow();
        let Some((_, url, _)) = workers.get(&obj) else {
            return agent.type_error("expected a ServiceWorker receiver");
        };
        Ok(url.clone())
    })?;
    agent.string(&url)
}

fn sw_state(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a ServiceWorker receiver");
    };
    let state = with_page(agent, |agent, page| {
        let workers = page.service_worker.workers.borrow();
        let Some((_, _, state)) = workers.get(&obj) else {
            return agent.type_error("expected a ServiceWorker receiver");
        };
        Ok(*state)
    })?;
    agent.string(match state {
        ServiceWorkerState::Parsed => "parsed",
        ServiceWorkerState::Installing => "installing",
        ServiceWorkerState::Installed => "installed",
        ServiceWorkerState::Activating => "activating",
        ServiceWorkerState::Activated => "activated",
        ServiceWorkerState::Redundant => "redundant",
    })
}

fn sw_post_message(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return agent.type_error("expected a ServiceWorker receiver");
    };
    let scope = with_page(agent, |agent, page| {
        let workers = page.service_worker.workers.borrow();
        let Some((scope, _, _)) = workers.get(&obj) else {
            return agent.type_error("expected a ServiceWorker receiver");
        };
        Ok(scope.clone())
    })?;
    let msg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let serialized = structured_clone::serialize_with_transfer(agent, msg, &[])?;

    with_page(agent, |_, page| {
        let mut runtimes = page.service_worker.runtimes.borrow_mut();
        if let Some(rt) = runtimes.get_mut(&scope) {
            if let Ok((data, ports)) = structured_clone::deserialize_with_transfer(
                &mut rt.agent,
                &serialized.value,
                serialized.transferred,
            ) {
                let global = rt.agent.intrinsics.global;
                let ev = message_event(&mut rt.agent, "message", data, "", &ports, Value::NULL)?;
                let _ = dispatch_sw_global_event(&mut rt.agent, &rt.sw_context, "message", ev);
                let _ = fire_at_object(&mut rt.agent, Value::object(global), ev);
                let _ = rt.agent.run_jobs();
            }
        }
        Ok(Value::UNDEFINED)
    })
}

// ---------------------------------------------------------------------------
// ServiceWorkerGlobalScope (inside the isolated SW Agent)
// ---------------------------------------------------------------------------

fn install_sw_global_scope(agent: &mut Agent, client_url: &str) -> JsResult<Rc<SwGlobalContext>> {
    let ctx = Rc::new(SwGlobalContext {
        client_url: RefCell::new(client_url.to_owned()),
        ..SwGlobalContext::default()
    });
    with_page(agent, |_, page| {
        *page.service_worker.sw_global.borrow_mut() = Some(Rc::clone(&ctx));
        Ok(())
    })?;

    install_interface(
        agent,
        EXTENDABLE_EVENT,
        Some("Event"),
        illegal_constructor,
        0,
        &[],
        |agent, proto| define_method(agent, proto, "waitUntil", extendable_wait_until, 1),
    )?;

    install_interface(
        agent,
        FETCH_EVENT,
        Some(EXTENDABLE_EVENT),
        illegal_constructor,
        0,
        &[
            ("request", "get request", fetch_event_request),
            ("clientId", "get clientId", fetch_event_client_id),
        ],
        |agent, proto| define_method(agent, proto, "respondWith", fetch_event_respond_with, 1),
    )?;

    install_interface(agent, CLIENT, None, illegal_constructor, 0, &[], |_, _| {
        Ok(())
    })?;

    install_interface(
        agent,
        CLIENTS,
        None,
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "claim", clients_claim, 0)?;
            define_method(agent, proto, "matchAll", clients_match_all, 0)
        },
    )?;

    install_interface(
        agent,
        SW_GLOBAL_SCOPE,
        Some("WorkerGlobalScope"),
        illegal_constructor,
        0,
        &[],
        |agent, proto| {
            define_method(agent, proto, "skipWaiting", sw_global_skip_waiting, 0)?;
            define_handler_prop(
                agent,
                proto,
                "oninstall",
                get_sw_oninstall,
                set_sw_oninstall,
            )?;
            define_handler_prop(
                agent,
                proto,
                "onactivate",
                get_sw_onactivate,
                set_sw_onactivate,
            )?;
            define_handler_prop(agent, proto, "onfetch", get_sw_onfetch, set_sw_onfetch)?;
            define_handler_prop(
                agent,
                proto,
                "onmessage",
                get_sw_onmessage,
                set_sw_onmessage,
            )
        },
    )?;

    let global = agent.intrinsics.global;
    let sw_proto = prototype(agent, SW_GLOBAL_SCOPE)?;
    agent.set_prototype_of(global, Some(sw_proto))?;

    let clients_proto = prototype(agent, CLIENTS)?;
    let clients_obj = agent.new_object_with(Some(clients_proto))?;
    let clients_k = agent.heap.key("clients")?;
    agent.define_property_or_throw(
        global,
        clients_k,
        PropertyDescriptor::data_with(Value::object(clients_obj), false, true, true),
    )?;

    Ok(ctx)
}

fn sw_global_skip_waiting(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        if let Some(ctx) = page.service_worker.sw_global.borrow().as_ref() {
            ctx.skip_waiting.set(true);
        }
        Ok(())
    })?;
    resolved_promise(agent, Value::UNDEFINED)
}

fn clients_claim(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        if let Some(ctx) = page.service_worker.sw_global.borrow().as_ref() {
            ctx.clients_claimed.set(true);
        }
        Ok(())
    })?;
    resolved_promise(agent, Value::UNDEFINED)
}

fn clients_match_all(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    let client_url = with_page(agent, |_, page| {
        Ok(page
            .service_worker
            .sw_global
            .borrow()
            .as_ref()
            .map(|c| c.client_url.borrow().clone())
            .unwrap_or_default())
    })?;
    let client_proto = prototype(agent, CLIENT)?;
    let client = agent.new_object_with(Some(client_proto))?;
    for (k, v) in [
        ("id", "client-1"),
        ("url", client_url.as_str()),
        ("type", "window"),
        ("frameType", "top-level"),
    ] {
        let key = agent.heap.key(k)?;
        let val = agent.string(v)?;
        agent.create_data_property_or_throw(client, key, val)?;
    }
    let arr = agent.new_array()?;
    agent.create_data_property_or_throw(arr, PropertyKey::Index(0), Value::object(client))?;
    resolved_promise(agent, Value::object(arr))
}

fn extendable_wait_until(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(p_obj) = args.first().copied().and_then(Value::as_object) {
        with_page(agent, |_, page| {
            if let Some(ctx) = page.service_worker.sw_global.borrow().as_ref() {
                ctx.wait_until_promises.borrow_mut().push(p_obj);
            }
            Ok(())
        })?;
    }
    Ok(Value::UNDEFINED)
}

fn fetch_event_request(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    with_page(agent, |_, page| {
        Ok(page
            .service_worker
            .sw_global
            .borrow()
            .as_ref()
            .map(|c| c.current_fetch_request.get())
            .unwrap_or(Value::NULL))
    })
}

fn fetch_event_client_id(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    agent.string("client-1")
}

fn fetch_event_respond_with(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    let val = args.first().copied().unwrap_or(Value::UNDEFINED);
    with_page(agent, |agent, page| {
        if let Some(ctx) = page.service_worker.sw_global.borrow().as_ref() {
            let _ = agent.root(val);
            *ctx.fetch_response.borrow_mut() = Some(val);
        }
        Ok(Value::UNDEFINED)
    })
}

fn dispatch_extendable_event(
    sw_agent: &mut Agent,
    sw_ctx: &SwGlobalContext,
    event_type: &'static str,
) -> JsResult<bool> {
    sw_ctx.wait_until_promises.borrow_mut().clear();
    let proto = prototype(sw_agent, EXTENDABLE_EVENT)?;
    let ev = events::state_event(sw_agent, event_type, false)?;
    if let Some(obj) = ev.as_object() {
        sw_agent.set_prototype_of(obj, Some(proto))?;
    }
    let global = sw_agent.intrinsics.global;
    dispatch_sw_global_event(sw_agent, sw_ctx, event_type, ev)?;
    let _ = fire_at_object(sw_agent, Value::object(global), ev);
    let _ = sw_agent.run_jobs();

    let promises: Vec<ObjectId> = sw_ctx.wait_until_promises.borrow_mut().drain(..).collect();
    for p in promises {
        if sw_agent.promise_rejected(p) == Some(true) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn dispatch_sw_global_event(
    sw_agent: &mut Agent,
    sw_ctx: &SwGlobalContext,
    event_type: &'static str,
    event: Value,
) -> JsResult<()> {
    let handler = sw_ctx.handlers.borrow().get(event_type).copied();
    if let Some(h) = handler {
        if sw_agent.is_callable(h) {
            let global = sw_agent.intrinsics.global;
            let _ = sw_agent.call(h, Value::object(global), &[event]);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Fetch interception hook
// ---------------------------------------------------------------------------

/// Dispatch a `FetchEvent` to the page's controlling active Service Worker.
///
/// Returns `Ok(Some(ScriptResponse))` if the Service Worker called
/// `event.respondWith(...)` with a valid `Response` (or a `Promise<Response>`
/// that resolved to one). Returns `Ok(None)` if no Service Worker controls the
/// page, `respondWith` was not called, or the handler errored (fall through to
/// network).
pub fn intercept_service_worker_fetch(
    agent: &mut Agent,
    request: &ScriptRequest,
) -> JsResult<Option<ScriptResponse>> {
    let controller_scope = with_page(agent, |_, page| {
        Ok(page.service_worker.controller_scope.borrow().clone())
    })?;
    let Some(scope) = controller_scope else {
        return Ok(None);
    };

    with_page(agent, |_, page| {
        let mut runtimes = page.service_worker.runtimes.borrow_mut();
        let Some(rt) = runtimes.get_mut(&scope) else {
            return Ok(None);
        };
        let sw_agent = &mut rt.agent;
        let sw_ctx = &rt.sw_context;

        // Build JS `Request` inside the SW agent.
        let global = sw_agent.intrinsics.global;
        let req_k = sw_agent.heap.key("Request")?;
        let req_ctor = sw_agent.get(global, req_k)?;
        let url_val = sw_agent.string(&request.url.serialize())?;
        let init = sw_agent.new_object()?;
        let mk = sw_agent.heap.key("method")?;
        let mv = sw_agent.string(&request.method)?;
        sw_agent.create_data_property_or_throw(init, mk, mv)?;
        if !request.headers.is_empty() {
            let hk = sw_agent.heap.key("headers")?;
            let arr = sw_agent.new_array()?;
            for (i, (k, v)) in request.headers.iter().enumerate() {
                let pair = sw_agent.new_array()?;
                let kv = sw_agent.string(k)?;
                let vv = sw_agent.string(&String::from_utf8_lossy(v))?;
                sw_agent.create_data_property_or_throw(pair, PropertyKey::Index(0), kv)?;
                sw_agent.create_data_property_or_throw(pair, PropertyKey::Index(1), vv)?;
                sw_agent.create_data_property_or_throw(
                    arr,
                    PropertyKey::Index(u32::try_from(i).unwrap_or(u32::MAX)),
                    Value::object(pair),
                )?;
            }
            sw_agent.create_data_property_or_throw(init, hk, Value::object(arr))?;
        }
        let js_req = sw_agent.construct(req_ctor, &[url_val, Value::object(init)])?;

        // Prepare FetchEvent state and dispatch.
        sw_ctx.current_fetch_request.set(js_req);
        *sw_ctx.fetch_response.borrow_mut() = None;
        let proto = prototype(sw_agent, FETCH_EVENT)?;
        let ev = events::state_event(sw_agent, "fetch", true)?;
        if let Some(obj) = ev.as_object() {
            sw_agent.set_prototype_of(obj, Some(proto))?;
        }
        dispatch_sw_global_event(sw_agent, sw_ctx, "fetch", ev)?;
        let _ = fire_at_object(sw_agent, Value::object(global), ev);
        let _ = rt.scheduler.pump(sw_agent, 0);
        let _ = sw_agent.run_jobs();

        let resp_val = sw_ctx.fetch_response.borrow_mut().take();
        sw_ctx.current_fetch_request.set(Value::NULL);
        let Some(raw_val) = resp_val else {
            return Ok(None);
        };

        // Unwrap if `respondWith` was given a Promise<Response>.
        let resolved_val = if let Some(obj) = raw_val.as_object() {
            if sw_agent.promise_rejected(obj) == Some(true) {
                return Ok(None);
            }
            sw_agent.promise_result(obj).unwrap_or(raw_val)
        } else {
            raw_val
        };

        extract_script_response(sw_agent, resolved_val, &request.url)
    })
}

fn extract_script_response(
    agent: &mut Agent,
    value: Value,
    fallback_url: &Url,
) -> JsResult<Option<ScriptResponse>> {
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let status_k = agent.heap.key("status")?;
    let status_val = agent.get(obj, status_k)?;
    let Some(status_num) = status_val.as_number() else {
        return Ok(None);
    };
    let status = status_num as u16;
    let st_k = agent.heap.key("statusText")?;
    let st_v = agent.get(obj, st_k)?;
    let status_text = to_lossy(agent, st_v)?.into_bytes();

    // Extract headers via `headers.entries()`.
    let headers_k = agent.heap.key("headers")?;
    let headers_val = agent.get(obj, headers_k)?;
    let mut headers = Vec::new();
    if let Some(h_obj) = headers_val.as_object() {
        let entries_k = agent.heap.key("entries")?;
        let entries_fn = agent.get(h_obj, entries_k)?;
        if agent.is_callable(entries_fn) {
            if let Ok(iter_val) = agent.call(entries_fn, headers_val, &[]) {
                if let Some(iter_obj) = iter_val.as_object() {
                    let next_k = agent.heap.key("next")?;
                    let next_fn = agent.get(iter_obj, next_k)?;
                    let done_k = agent.heap.key("done")?;
                    let val_k = agent.heap.key("value")?;
                    for _ in 0..512 {
                        let step = agent.call(next_fn, iter_val, &[])?;
                        let Some(step_obj) = step.as_object() else {
                            break;
                        };
                        if agent.get(step_obj, done_k)? == Value::TRUE {
                            break;
                        }
                        if let Some(pair_obj) = agent.get(step_obj, val_k)?.as_object() {
                            let kv = agent.get(pair_obj, PropertyKey::Index(0))?;
                            let vv = agent.get(pair_obj, PropertyKey::Index(1))?;
                            let k = to_lossy(agent, kv)?;
                            let v = to_lossy(agent, vv)?;
                            headers.push((k, v.into_bytes()));
                        }
                    }
                }
            }
        }
    }

    // Read body bytes via `response.arrayBuffer()`.
    let ab_k = agent.heap.key("arrayBuffer")?;
    let ab_fn = agent.get(obj, ab_k)?;
    let body = if agent.is_callable(ab_fn) {
        let p_val = agent.call(ab_fn, value, &[])?;
        if let Some(p_obj) = p_val.as_object() {
            agent
                .promise_result(p_obj)
                .and_then(Value::as_object)
                .and_then(|buf| agent.array_buffer_bytes(buf).map(|b| b.to_vec()))
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Ok(Some(ScriptResponse {
        kind: "basic",
        url: Some(fallback_url.clone()),
        redirected: false,
        status,
        status_text,
        headers,
        body,
        reader: None,
    }))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn page_base_url(agent: &mut Agent) -> Option<Url> {
    with_page(agent, |_, page| {
        Ok(page
            .fetch
            .borrow()
            .as_ref()
            .and_then(|host| host.base_url()))
    })
    .ok()
    .flatten()
}

fn page_base_url_string(agent: &mut Agent) -> Option<String> {
    page_base_url(agent).map(|u| u.serialize())
}

fn resolved_promise(agent: &mut Agent, value: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.resolve_host_promise(p, value)?;
    Ok(Value::object(p))
}

fn rejected_promise(agent: &mut Agent, reason: Value) -> JsResult<Value> {
    let p = agent.new_host_promise()?;
    agent.reject_host_promise(p, reason);
    Ok(Value::object(p))
}

fn sw_error_to_value(agent: &mut Agent, err: &SwError) -> JsResult<Value> {
    match err {
        SwError::SecurityError(msg) => dom_exception::new(agent, "SecurityError", msg),
        SwError::TypeError(msg) => match agent.throw(ErrorKind::TypeError, msg) {
            Abrupt::Throw(v) => Ok(v),
            other => Err(other),
        },
        SwError::NotFound(msg) => dom_exception::new(agent, "NotFoundError", msg),
        SwError::QuotaExceeded => {
            dom_exception::new(agent, "QuotaExceededError", "storage quota exceeded")
        }
        SwError::Io(msg) => dom_exception::new(agent, "UnknownError", msg),
    }
}

fn to_lossy(agent: &mut Agent, value: Value) -> JsResult<String> {
    let s = to_dom_string(agent, value, DomStringConversion::Default)?;
    Ok(String::from_utf16_lossy(s.as_units()))
}

fn dispatch_sw_event(
    agent: &mut Agent,
    target: Value,
    event_type: &'static str,
    event: Value,
) -> JsResult<()> {
    if let Some(obj) = target.as_object() {
        let handler = with_page(agent, |_, page| {
            Ok(page
                .service_worker
                .handlers
                .borrow()
                .get(&(obj, event_type))
                .copied())
        })?;
        if let Some(h) = handler {
            if agent.is_callable(h) {
                let _ = agent.call(h, target, &[event]);
            }
        }
    }
    let _ = fire_at_object(agent, target, event);
    Ok(())
}

fn define_handler_prop(
    agent: &mut Agent,
    proto: ObjectId,
    name: &'static str,
    getter: rustic_js::runtime::NativeFn,
    setter: rustic_js::runtime::NativeFn,
) -> JsResult<()> {
    let get = Value::object(agent.new_native_function(getter, &format!("get {name}"), 0)?);
    let set = Value::object(agent.new_native_function(setter, &format!("set {name}"), 1)?);
    let key = agent.heap.key(name)?;
    agent.define_property_or_throw(
        proto,
        key,
        PropertyDescriptor::accessor(get, set, true, true),
    )
}

fn get_page_handler(agent: &mut Agent, this: Value, event_type: &'static str) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return Ok(Value::NULL);
    };
    with_page(agent, |_, page| {
        Ok(page
            .service_worker
            .handlers
            .borrow()
            .get(&(obj, event_type))
            .copied()
            .unwrap_or(Value::NULL))
    })
}

fn set_page_handler(
    agent: &mut Agent,
    this: Value,
    args: &[Value],
    event_type: &'static str,
) -> JsResult<Value> {
    let Some(obj) = this.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let val = args.first().copied().unwrap_or(Value::NULL);
    with_page(agent, |agent, page| {
        if agent.is_callable(val) {
            let _ = agent.root(val);
            page.service_worker
                .handlers
                .borrow_mut()
                .insert((obj, event_type), val);
        } else {
            page.service_worker
                .handlers
                .borrow_mut()
                .remove(&(obj, event_type));
        }
        Ok(Value::UNDEFINED)
    })
}

fn get_sw_global_handler(agent: &mut Agent, event_type: &'static str) -> JsResult<Value> {
    with_page(agent, |_, page| {
        Ok(page
            .service_worker
            .sw_global
            .borrow()
            .as_ref()
            .and_then(|c| c.handlers.borrow().get(event_type).copied())
            .unwrap_or(Value::NULL))
    })
}

fn set_sw_global_handler(
    agent: &mut Agent,
    args: &[Value],
    event_type: &'static str,
) -> JsResult<Value> {
    let val = args.first().copied().unwrap_or(Value::NULL);
    with_page(agent, |agent, page| {
        if let Some(ctx) = page.service_worker.sw_global.borrow().as_ref() {
            if agent.is_callable(val) {
                let _ = agent.root(val);
                ctx.handlers.borrow_mut().insert(event_type, val);
            } else {
                ctx.handlers.borrow_mut().remove(event_type);
            }
        }
        Ok(Value::UNDEFINED)
    })
}

fn get_onstatechange(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_page_handler(agent, this, "statechange")
}
fn set_onstatechange(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_page_handler(agent, this, args, "statechange")
}
fn get_onerror(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_page_handler(agent, this, "error")
}
fn set_onerror(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_page_handler(agent, this, args, "error")
}
fn get_onupdatefound(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_page_handler(agent, this, "updatefound")
}
fn set_onupdatefound(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_page_handler(agent, this, args, "updatefound")
}
fn get_oncontrollerchange(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_page_handler(agent, this, "controllerchange")
}
fn set_oncontrollerchange(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_page_handler(agent, this, args, "controllerchange")
}
fn get_onmessage(agent: &mut Agent, this: Value, _: &[Value]) -> JsResult<Value> {
    get_page_handler(agent, this, "message")
}
fn set_onmessage(agent: &mut Agent, this: Value, args: &[Value]) -> JsResult<Value> {
    set_page_handler(agent, this, args, "message")
}

fn get_sw_oninstall(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    get_sw_global_handler(agent, "install")
}
fn set_sw_oninstall(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    set_sw_global_handler(agent, args, "install")
}
fn get_sw_onactivate(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    get_sw_global_handler(agent, "activate")
}
fn set_sw_onactivate(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    set_sw_global_handler(agent, args, "activate")
}
fn get_sw_onfetch(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    get_sw_global_handler(agent, "fetch")
}
fn set_sw_onfetch(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    set_sw_global_handler(agent, args, "fetch")
}
fn get_sw_onmessage(agent: &mut Agent, _: Value, _: &[Value]) -> JsResult<Value> {
    get_sw_global_handler(agent, "message")
}
fn set_sw_onmessage(agent: &mut Agent, _: Value, args: &[Value]) -> JsResult<Value> {
    set_sw_global_handler(agent, args, "message")
}
